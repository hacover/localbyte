//! Fixed sidecar contract: localbyte.tar.gz beside the running executable.
//! Validation is lazy, serialized, blocking-pool work. Verified bytes are retained
//! once; any later inode/size/mtime/ctime change permanently disables this bundle.
use axum::{
    Json,
    body::Bytes,
    extract::Extension,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap, fs, io::Read, os::unix::fs::MetadataExt, path::PathBuf, sync::Arc,
};
use tokio::sync::Mutex;

pub const FILENAME: &str = "localbyte.tar.gz";
pub const PLATFORM: &str =
    "Linux x86_64; glibc runtime as listed in PLATFORM; static x86_64 Linux container runner";
const NAMES: [&str; 8] = [
    "localbyte",
    "localbyte-runner",
    "config.example.toml",
    "install.py",
    "localbyte.service.in",
    "INSTALL.md",
    "PLATFORM",
    "SHA256SUMS",
];
const LIMIT: u64 = 192 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
struct Stamp(u64, u64, u64, i64, i64, i64, i64);
fn stamp(path: &PathBuf) -> Result<Stamp, String> {
    let m = fs::symlink_metadata(path)
        .map_err(|_| "Release archive missing; rebuild/package this running release".to_owned())?;
    if !m.is_file() || m.len() > LIMIT {
        return Err("Release archive is not a supported regular file".into());
    }
    Ok(Stamp(
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}
struct Verified {
    bytes: Bytes,
    stamp: Stamp,
    sha256: String,
    daemon_sha256: String,
    platform: String,
}
pub struct Distribution {
    archive: PathBuf,
    executable: PathBuf,
    supported: bool,
    cache: Mutex<Option<Result<Arc<Verified>, String>>>,
}
impl Distribution {
    pub fn current() -> Arc<Self> {
        let exe = std::env::current_exe().unwrap_or_default();
        Arc::new(Self::new(
            exe.with_file_name(FILENAME),
            PathBuf::from("/proc/self/exe"),
            cfg!(all(
                target_os = "linux",
                target_arch = "x86_64",
                target_env = "gnu"
            )),
        ))
    }
    fn new(archive: PathBuf, executable: PathBuf, supported: bool) -> Self {
        Self {
            archive,
            executable,
            supported,
            cache: Mutex::new(None),
        }
    }
    async fn verified(self: &Arc<Self>) -> Result<Arc<Verified>, String> {
        let mut cache = self.cache.lock().await;
        if cache.is_none() {
            let this = self.clone();
            *cache = Some(
                tokio::task::spawn_blocking(move || this.load().map(Arc::new))
                    .await
                    .unwrap_or_else(|_| Err("Release verification failed".into())),
            );
        }
        if let Some(Ok(bundle)) = cache.as_ref() {
            // Metadata only; never hash/decompress again on the async worker.
            if stamp(&self.archive).as_ref() != Ok(&bundle.stamp) {
                *cache = Some(Err(
                    "Release archive changed; restart with an intact matching release".into(),
                ));
            }
        }
        cache.as_ref().unwrap().clone()
    }
    fn load(&self) -> Result<Verified, String> {
        if !self.supported {
            return Err(
                "Unsupported serving platform; only Linux x86_64/glibc releases are packaged"
                    .into(),
            );
        }
        let before = stamp(&self.archive)?;
        let bytes = fs::read(&self.archive).map_err(|_| "Cannot read release archive")?;
        let decoder = flate2::read::MultiGzDecoder::new(bytes.as_slice());
        let mut tar = tar::Archive::new(decoder.take(LIMIT + 1));
        tar.set_ignore_zeros(true);
        let mut files = BTreeMap::new();
        let mut total = 0u64;
        for entry in tar.entries().map_err(|_| "Invalid release archive")? {
            let mut entry = entry.map_err(|_| "Invalid archive entry")?;
            let name = std::str::from_utf8(&entry.path_bytes())
                .map_err(|_| "Invalid archive name")?
                .to_owned();
            if !entry.header().entry_type().is_file()
                || !NAMES.contains(&name.as_str())
                || files.contains_key(&name)
            {
                return Err("Archive contains unexpected, duplicate or non-regular files".into());
            }
            total = total.checked_add(entry.size()).ok_or("Archive too large")?;
            if total > LIMIT {
                return Err("Archive too large".into());
            }
            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|_| "Cannot read archive entry")?;
            files.insert(name, data);
        }
        if files.len() != NAMES.len() {
            return Err("Release archive is incomplete".into());
        }
        let manifest =
            std::str::from_utf8(&files["SHA256SUMS"]).map_err(|_| "Invalid checksums")?;
        let mut checked = BTreeMap::new();
        for line in manifest.lines() {
            let (digest, name) = line.split_once("  ").ok_or("Invalid checksum line")?;
            if name == "SHA256SUMS"
                || checked.insert(name, digest).is_some()
                || !files.contains_key(name)
                || hash(&files[name]) != digest
            {
                return Err("Release checksum mismatch".into());
            }
        }
        if checked.len() != NAMES.len() - 1 {
            return Err("Incomplete checksums".into());
        }
        if files["config.example.toml"] != include_bytes!("../../../scripts/config.template.toml") {
            return Err("Archive config is not this release's neutral template".into());
        }
        let executable =
            fs::read(&self.executable).map_err(|_| "Cannot verify running executable")?;
        let daemon_sha256 = hash(&executable);
        if daemon_sha256 != checked["localbyte"] {
            return Err(
                "Archive daemon does not match the running executable; rebuild this release".into(),
            );
        }
        crate::docker::validate_elf(&files["localbyte-runner"], "amd64")?;
        let platform =
            String::from_utf8(files["PLATFORM"].clone()).map_err(|_| "Invalid platform label")?;
        if !platform.starts_with(
            "localbyte-distribution-v1\nlinux-x86_64-glibc\nrunner=x86_64-unknown-linux-musl\n",
        ) {
            return Err("Unsupported release platform contract".into());
        }
        if stamp(&self.archive)? != before {
            return Err("Archive changed during validation".into());
        }
        Ok(Verified {
            sha256: hash(&bytes),
            bytes: Bytes::from(bytes),
            stamp: before,
            daemon_sha256,
            platform,
        })
    }
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "distribution_tests.rs"]
mod tests;

#[derive(Serialize)]
pub struct Metadata {
    available: bool,
    compatibility: &'static str,
    reason: Option<String>,
    filename: &'static str,
    sha256: Option<String>,
    daemon_sha256: Option<String>,
    platform: Option<String>,
    size: Option<usize>,
}
pub async fn metadata(Extension(d): Extension<Arc<Distribution>>) -> Json<Metadata> {
    let result = d.verified().await;
    let bundle = result.as_ref().ok();
    Json(Metadata {
        available: bundle.is_some(),
        compatibility: PLATFORM,
        reason: result.as_ref().err().cloned(),
        filename: FILENAME,
        sha256: bundle.map(|b| b.sha256.clone()),
        daemon_sha256: bundle.map(|b| b.daemon_sha256.clone()),
        platform: bundle.map(|b| b.platform.clone()),
        size: bundle.map(|b| b.bytes.len()),
    })
}
pub async fn download(Extension(d): Extension<Arc<Distribution>>) -> Response {
    match d.verified().await {
        Ok(bundle) => (
            [
                (header::CONTENT_TYPE, "application/gzip"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"localbyte.tar.gz\"",
                ),
            ],
            bundle.bytes.clone(),
        )
            .into_response(),
        Err(reason) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"code":"release_unavailable", "error":reason})),
        )
            .into_response(),
    }
}
