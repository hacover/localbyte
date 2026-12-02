//! Conservative filename inventory. IDs are stable hashes, never command-supplied paths.
use crate::config::Environment;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, serde::Deserialize, Serialize)]
pub struct Model {
    pub id: String,
    pub path: String,
    pub size: u64,
    pub files: Vec<String>,
}
pub fn model_id(path: &str) -> String {
    format!("{:x}", Sha256::digest(path.as_bytes()))
}
/// Refuse aliases even within the root: the bind-mounted container must see the same layout.
pub fn checked_file(e: &Environment, relative: &str) -> Result<PathBuf, String> {
    let p = Path::new(relative);
    if relative.is_empty()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || p.extension().and_then(|s| s.to_str()) != Some("gguf")
    {
        return Err("invalid relative GGUF path".into());
    }
    let root = std::fs::canonicalize(&e.models_host_path).map_err(|e| e.to_string())?;
    let file = std::fs::canonicalize(root.join(p)).map_err(|e| e.to_string())?;
    if !file.starts_with(&root)
        || file != root.join(p)
        || !file.is_file()
        || file.metadata().map_err(|e| e.to_string())?.len() == 0
    {
        return Err("model unavailable, empty or symlink alias/escape".into());
    }
    Ok(file)
}
pub fn inventory(e: &Environment) -> Result<Vec<Model>, String> {
    fn walk(
        root: &Path,
        dir: &Path,
        depth: usize,
        count: &mut usize,
        out: &mut BTreeMap<String, u64>,
    ) -> Result<(), String> {
        if depth > 32 {
            return Err("model inventory depth limit exceeded".into());
        }
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            *count += 1;
            if *count > 10000 {
                return Err("model inventory entry limit exceeded".into());
            }
            let ty = entry.file_type().map_err(|e| e.to_string())?;
            if ty.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ty.is_dir() {
                walk(root, &p, depth + 1, count, out)?;
            } else if ty.is_file() && p.extension().and_then(|s| s.to_str()) == Some("gguf") {
                let Some(rel) = p.strip_prefix(root).ok().and_then(|p| p.to_str()) else {
                    continue;
                };
                let size = entry.metadata().map_err(|e| e.to_string())?.len();
                // Keep zero-sized names so an empty shard invalidates its whole group.
                out.insert(rel.into(), size);
            }
        }
        Ok(())
    }
    let root = std::fs::canonicalize(&e.models_host_path).map_err(|e| e.to_string())?;
    let mut files = BTreeMap::new();
    walk(&root, &root, 0, &mut 0, &mut files)?;
    let mut singles = Vec::new();
    let mut groups: BTreeMap<String, Vec<(u32, u32, String)>> = BTreeMap::new();
    let mut malformed = std::collections::BTreeSet::new();
    for (path, size) in &files {
        let stem = path.strip_suffix(".gguf").unwrap();
        if let Some((left, total)) = stem.rsplit_once("-of-") {
            let Some((base, index)) = left.rsplit_once('-') else {
                continue;
            };
            // Exactly five digits, nonzero indices/totals, and no nested split suffixes.
            if index.len() != 5
                || total.len() != 5
                || !index
                    .bytes()
                    .chain(total.bytes())
                    .all(|b| b.is_ascii_digit())
                || base.contains("-of-")
            {
                malformed.insert(base.to_owned());
                continue;
            }
            let i: u32 = index.parse().unwrap();
            let n: u32 = total.parse().unwrap();
            groups
                .entry(base.into())
                .or_default()
                .push((i, n, path.clone()));
        } else if *size > 0 {
            singles.push(Model {
                id: model_id(path),
                path: path.clone(),
                size: *size,
                files: vec![path.clone()],
            });
        }
    }
    for (base, mut shards) in groups {
        if malformed.contains(&base) {
            continue;
        }
        shards.sort();
        let n = shards[0].1;
        if n == 0
            || shards.len() != n as usize
            || shards.iter().enumerate().any(|(i, (index, total, p))| {
                *index != i as u32 + 1 || *total != n || files[p] == 0
            })
        {
            continue;
        }
        let path = shards[0].2.clone();
        singles.push(Model {
            id: model_id(&path),
            path,
            size: shards.iter().map(|(_, _, p)| files[p]).sum(),
            files: shards.into_iter().map(|(_, _, p)| p).collect(),
        });
    }
    singles.sort_by(|a, b| a.path.cmp(&b.path));
    // Revalidate all offered files, including ancestor symlinks/races since directory traversal.
    singles.retain(|m| m.files.iter().all(|p| checked_file(e, p).is_ok()));
    Ok(singles)
}
