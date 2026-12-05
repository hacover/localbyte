use super::*;
use axum::{Router, body::Body, routing::get};
use http_body_util::BodyExt;
use std::io::Write;
use tower::ServiceExt;

fn fixture(extra: Option<&str>, broken_runner: bool) -> (tempfile::TempDir, Arc<Distribution>) {
    fixture_modified(extra, broken_runner, |_| {})
}

fn fixture_modified(
    extra: Option<&str>,
    broken_runner: bool,
    modify: impl FnOnce(&mut BTreeMap<String, Vec<u8>>),
) -> (tempfile::TempDir, Arc<Distribution>) {
    let dir = tempfile::tempdir().unwrap();
    let mut files = BTreeMap::new();
    for name in NAMES {
        if name != "SHA256SUMS" {
            files.insert(name.to_owned(), name.as_bytes().to_vec());
        }
    }
    let mut runner = vec![0u8; 120];
    runner[..6].copy_from_slice(b"\x7fELF\x02\x01");
    runner[18] = if broken_runner { 183 } else { 62 };
    runner[32] = 64;
    runner[54] = 56;
    runner[56] = 1;
    files.insert("localbyte-runner".into(), runner);
    files.insert(
        "config.example.toml".into(),
        include_bytes!("../../../scripts/config.template.toml").to_vec(),
    );
    files.insert(
        "PLATFORM".into(),
        b"localbyte-distribution-v1\nlinux-x86_64-glibc\nrunner=x86_64-unknown-linux-musl\nfixture"
            .to_vec(),
    );
    fs::write(dir.path().join("executable"), &files["localbyte"]).unwrap();
    let sums = files
        .iter()
        .map(|(name, bytes)| format!("{}  {name}\n", hash(bytes)))
        .collect::<String>();
    files.insert("SHA256SUMS".into(), sums.into_bytes());
    if let Some(extra) = extra {
        files.insert(extra.into(), b"PRIVATE-SENTINEL".to_vec());
    }
    modify(&mut files);
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut archive = tar::Builder::new(gzip);
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive
            .append_data(&mut header, name, data.as_slice())
            .unwrap();
    }
    let bytes = archive.into_inner().unwrap().finish().unwrap();
    let path = dir.path().join(FILENAME);
    fs::write(&path, bytes).unwrap();
    let d = Arc::new(Distribution::new(path, dir.path().join("executable"), true));
    (dir, d)
}

#[tokio::test]
async fn verifies_exact_release_metadata_download_and_cached_bytes() {
    let (_dir, d) = fixture(None, false);
    let first = d.verified().await.unwrap();
    let second = d.verified().await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let app = Router::new()
        .route("/metadata", get(metadata))
        .route("/download", get(download))
        .layer(Extension(d));
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/metadata")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(json["available"], true);
    assert_eq!(json["sha256"], first.sha256);
    assert_eq!(json["daemon_sha256"], hash(b"localbyte"));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/download")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/gzip");
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"localbyte.tar.gz\""
    );
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        first.bytes
    );
}

#[tokio::test]
async fn rejects_missing_mismatch_unsupported_private_files_and_invalid_runner() {
    for extra in [
        "config.toml",
        "node-id",
        "operations.json",
        "secrets",
        "daemon.log",
    ] {
        let (_dir, d) = fixture(Some(extra), false);
        assert!(d.verified().await.err().unwrap().contains("unexpected"));
    }
    let (_dir, d) = fixture(None, true);
    assert!(d.verified().await.err().unwrap().contains("static"));
    let (dir, d) = fixture(None, false);
    fs::write(dir.path().join("executable"), "other release").unwrap();
    assert!(d.verified().await.err().unwrap().contains("does not match"));
    let (dir, d) = fixture(None, false);
    fs::remove_file(dir.path().join(FILENAME)).unwrap();
    assert!(d.verified().await.err().unwrap().contains("missing"));
    let (dir, _) = fixture(None, false);
    let d = Arc::new(Distribution::new(
        dir.path().join(FILENAME),
        dir.path().join("executable"),
        false,
    ));
    assert!(d.verified().await.err().unwrap().contains("Unsupported"));
}

#[tokio::test]
async fn archive_changes_fail_closed_even_after_validated_or_restored() {
    let (dir, d) = fixture(None, false);
    let original = d.verified().await.unwrap().bytes.clone();
    let path = dir.path().join(FILENAME);
    let mut stream = fs::OpenOptions::new().write(true).open(&path).unwrap();
    stream.write_all(b"tamper").unwrap();
    assert!(d.verified().await.err().unwrap().contains("changed"));
    fs::write(path, original).unwrap();
    assert!(
        d.verified().await.is_err(),
        "release must remain disabled until restart"
    );
}

#[tokio::test]
async fn archive_member_integrity_and_complete_manifest_are_required() {
    let (_dir, d) = fixture_modified(None, false, |files| {
        files.insert("config.example.toml".into(), b"tampered".to_vec());
    });
    assert!(
        d.verified()
            .await
            .err()
            .unwrap()
            .contains("checksum mismatch")
    );
    let (_dir, d) = fixture_modified(None, false, |files| {
        files.remove("install.py");
    });
    assert!(d.verified().await.err().unwrap().contains("incomplete"));
    let (_dir, d) = fixture_modified(None, false, |files| {
        files.insert("SHA256SUMS".into(), Vec::new());
    });
    assert!(
        d.verified()
            .await
            .err()
            .unwrap()
            .contains("Incomplete checksums")
    );
    let (_dir, d) = fixture_modified(None, false, |files| {
        files.insert("PLATFORM".into(), b"unsupported-platform".to_vec());
        let sums = files
            .iter()
            .filter(|(name, _)| name.as_str() != "SHA256SUMS")
            .map(|(name, bytes)| format!("{}  {name}\n", hash(bytes)))
            .collect::<String>();
        files.insert("SHA256SUMS".into(), sums.into_bytes());
    });
    assert!(
        d.verified()
            .await
            .err()
            .unwrap()
            .contains("Unsupported release platform")
    );
    let (_dir, d) = fixture_modified(None, false, |files| {
        files.insert(
            "config.example.toml".into(),
            b"private active settings".to_vec(),
        );
        let sums = files
            .iter()
            .filter(|(name, _)| name.as_str() != "SHA256SUMS")
            .map(|(name, bytes)| format!("{}  {name}\n", hash(bytes)))
            .collect::<String>();
        files.insert("SHA256SUMS".into(), sums.into_bytes());
    });
    assert!(
        d.verified()
            .await
            .err()
            .unwrap()
            .contains("neutral template")
    );
}

#[tokio::test]
async fn appended_members_duplicates_and_links_are_rejected() {
    for (name, kind) in [
        ("secrets", tar::EntryType::Regular),
        ("localbyte", tar::EntryType::Regular),
        ("install.py", tar::EntryType::Symlink),
    ] {
        let (dir, d) = fixture(None, false);
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut archive = tar::Builder::new(gzip);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(0o600);
        header.set_size(0);
        if kind.is_symlink() {
            header.set_link_name("/private/file").unwrap();
        }
        header.set_cksum();
        archive
            .append_data(&mut header, name, std::io::empty())
            .unwrap();
        let extra = archive.into_inner().unwrap().finish().unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(FILENAME))
            .unwrap()
            .write_all(&extra)
            .unwrap();
        assert!(
            d.verified()
                .await
                .err()
                .unwrap()
                .contains("unexpected, duplicate or non-regular")
        );
    }
}

#[tokio::test]
async fn corrupt_and_symlink_archive_never_served() {
    let (dir, d) = fixture(None, false);
    fs::write(dir.path().join(FILENAME), b"not gzip").unwrap();
    assert!(d.verified().await.is_err());
    let (dir, d) = fixture(None, false);
    let path = dir.path().join(FILENAME);
    fs::rename(&path, dir.path().join("real")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("real"), path).unwrap();
    assert!(d.verified().await.is_err());
}
