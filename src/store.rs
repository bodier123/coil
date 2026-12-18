use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::graph::{Node, Source};
use crate::lock::Lock;
use crate::manifest::{Manifest, directory, open_file, read_file, relative};
use crate::registry::{Archive, Pin};

const OWNER: &str = "rattle-coil v1\n";
pub const MAX_FILES: usize = 32_768;
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Only create persistent project state after planning succeeds.
pub fn owned(root: &Path, create: bool) -> Result<Option<PathBuf>> {
    let dir = root.join(".coil");
    match fs::symlink_metadata(&dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            let stage = tempfile::tempdir_in(root)?;
            fs::write(stage.path().join("owner"), OWNER)?;
            fs::rename(stage.path(), &dir)?;
        }
        Err(err) => return Err(err.into()),
        Ok(meta) => ensure!(
            meta.is_dir() && read_file(&dir.join("owner")).is_ok_and(|text| text == OWNER),
            "{} is not a Coil-owned directory",
            dir.display()
        ),
    }
    Ok(Some(dir))
}

/// Only build outputs are disposable. Leave locked sources available offline.
pub fn clean(root: &Path, dry_run: bool) -> Result<bool> {
    let Some(base) = owned(root, false)? else {
        return Ok(false);
    };
    let path = base.join("build");
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
        Ok(meta) => ensure!(
            meta.is_dir(),
            "refusing to clean a file or symlink at .coil/build"
        ),
    }
    if !dry_run {
        // Linux remove_dir_all unlinks nested symlinks without following them.
        fs::remove_dir_all(path).context("cannot remove .coil/build")?;
    }
    Ok(true)
}

pub fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn safe_file(name: &str) -> Result<()> {
    ensure!(
        name != "."
            && name.len() <= 4096
            && name.split('/').count() <= 64
            && relative(".", name)? == name,
        "invalid source path {name:?}"
    );
    Ok(())
}

struct Tree {
    dir: TempDir,
    checksum: String,
    pending: bool,
}

pub struct Store<'a> {
    pub root: &'a Path,
    pub offline: bool,
    trees: BTreeMap<String, Tree>,
    archives: BTreeMap<String, Archive>,
}

impl<'a> Store<'a> {
    pub fn new(root: &'a Path, offline: bool) -> Self {
        Self {
            root,
            offline,
            trees: BTreeMap::new(),
            archives: BTreeMap::new(),
        }
    }

    pub fn path(&self, key: &str) -> &Path {
        self.trees[key].dir.path()
    }

    pub fn cached(&mut self, key: &str, checksum: &str) -> Result<bool> {
        ensure!(valid_hex(key, 64), "invalid cache key");
        ensure!(valid_hex(checksum, 64), "invalid source checksum");
        if let Some(tree) = self.trees.get(key) {
            ensure!(
                tree.checksum == checksum,
                "inconsistent checksum for cached source"
            );
            return Ok(true);
        }
        let Some(dir) = owned(self.root, false)? else {
            return Ok(false);
        };
        let relative = format!("sources/{key}");
        if !dir.join(&relative).try_exists()? {
            return Ok(false);
        }
        let path = directory(&dir, &relative)?;
        // The project cache can still be edited after validation. Resolve
        // manifests and compile from the same bytes we checked against the pin.
        let dir = tempfile::tempdir()?;
        ensure!(
            digest_tree(&path, Some(dir.path()))? == checksum,
            "corrupt cached source {}: SHA-256 mismatch",
            path.display()
        );
        self.trees.insert(
            key.into(),
            Tree {
                dir,
                checksum: checksum.into(),
                pending: false,
            },
        );
        Ok(true)
    }

    pub fn stage(&mut self, key: String, dir: TempDir, expected: Option<&str>) -> Result<String> {
        let digest = digest_tree(dir.path(), None)?;
        if let Some(expected) = expected {
            ensure!(
                expected == digest,
                "source checksum mismatch: expected {expected}, got {digest}"
            );
        }
        if !self.cached(&key, &digest)? {
            self.trees.insert(
                key,
                Tree {
                    dir,
                    checksum: digest.clone(),
                    pending: true,
                },
            );
        }
        Ok(digest)
    }

    pub fn archive_dir(&self, pin: &Pin) -> Result<PathBuf> {
        Ok(self
            .archives
            .get(&pin.key())
            .context("archive has not been fetched")?
            .dir
            .path()
            .to_owned())
    }

    pub fn unpack(&mut self, node: &Node, pin: &Pin) -> Result<()> {
        let key = pin.key();
        if !self.archives.contains_key(&key) {
            let archive = Archive::open(self.root, pin, &node.package)
                .with_context(|| format!("fetching {node}"))?;
            self.archives.insert(key, archive);
        }
        let manifest = Manifest::read(&self.archive_dir(pin)?)?;
        ensure!(
            node.matches(&manifest),
            "archive manifest for {node} disagrees with the registry metadata"
        );
        Ok(())
    }

    pub fn publish(&self, plan: &Lock) -> Result<()> {
        for (key, archive) in &self.archives {
            archive.publish(self.root, key)?;
        }
        let active: std::collections::BTreeSet<_> = plan
            .programs
            .values()
            .flat_map(|program| program.crates.values())
            .filter_map(|node| match &node.source {
                Source::Git { pin, .. } => Some(pin.key()),
                _ => None,
            })
            .collect();
        for (key, tree) in &self.trees {
            if !tree.pending || !active.contains(key) {
                continue;
            }
            let base = owned(self.root, true)?.unwrap();
            let cache = base.join("sources");
            if !cache.try_exists()? {
                fs::create_dir(&cache)?;
            }
            let cache = directory(&base, "sources")?;
            // Temporary storage and the project may be on different filesystems.
            let temp = tempfile::tempdir_in(&cache)?;
            ensure!(
                digest_tree(tree.dir.path(), Some(temp.path()))? == tree.checksum,
                "source changed while copying it into the cache"
            );
            fs::rename(temp.path(), cache.join(key))?;
        }
        Ok(())
    }
}

/// A dependency may never follow a link. The pinned standard library uses
/// file symlinks into its third-party sources, all within the toolchain.
pub fn files(root: &Path, trusted: Option<&Path>) -> Result<Vec<(String, PathBuf)>> {
    let mut result = Vec::new();
    let mut count = 0;
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let mut entries = fs::read_dir(root.join(&dir))?
            .take(MAX_FILES + 1)
            .collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            count += 1;
            ensure!(
                count <= MAX_FILES,
                "source contains more than {MAX_FILES} entries"
            );
            let path = dir.join(entry.file_name());
            let name = path.to_str().context("non-UTF-8 source path")?;
            safe_file(name)?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                pending.push(path);
                continue;
            }
            let mut file = entry.path();
            if ty.is_symlink()
                && let Some(checkout) = trusted
            {
                file = file.canonicalize()?;
                ensure!(
                    file.starts_with(checkout) && file.is_file(),
                    "invalid toolchain link: {name}"
                );
            } else {
                ensure!(ty.is_file(), "non-regular file in source: {name}");
            }
            result.push((name.to_owned(), file));
        }
    }
    Ok(result)
}

pub fn digest_tree(root: &Path, copy_to: Option<&Path>) -> Result<String> {
    snapshot(&files(root, None)?, copy_to)
}

/// Hash the names and bytes actually copied, with explicit boundaries.
/// Directory order, mtimes and the umask do not affect the digest.
pub fn snapshot(files: &[(String, PathBuf)], copy_to: Option<&Path>) -> Result<String> {
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buf = [0; 32 * 1024];
    for (name, path) in files {
        let mut file = open_file(path)?;
        let len = file.metadata()?.len();
        ensure!(len <= MAX_BYTES - size, "source exceeds {MAX_BYTES} bytes");
        size += len;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(len.to_le_bytes());
        let mut dest = copy_to
            .map(|base| -> io::Result<_> {
                let path = base.join(name);
                fs::create_dir_all(path.parent().unwrap())?;
                File::create_new(path)
            })
            .transpose()?;
        let mut read = 0;
        loop {
            let n = io::Read::read(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            read += n as u64;
            ensure!(read <= len, "{name} changed while reading");
            hash.update(&buf[..n]);
            if let Some(dest) = &mut dest {
                io::Write::write_all(dest, &buf[..n])?;
            }
        }
        ensure!(read == len, "{name} changed while reading");
    }
    Ok(hex::encode(hash.finalize()))
}

#[test]
fn git_snapshot_is_immutable_after_pin_validation() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let key = "a".repeat(64);
    let cached = owned(root, true)
        .unwrap()
        .unwrap()
        .join("sources")
        .join(&key);
    fs::create_dir_all(cached.join("src")).unwrap();
    let file = cached.join("src/lib.rt");
    fs::write(&file, "locked").unwrap();
    let checksum = digest_tree(&cached, None).unwrap();
    let mut store = Store::new(root, true);
    assert!(store.cached(&key, &checksum).unwrap());
    fs::write(file, "edited after verification").unwrap();
    assert_eq!(
        fs::read_to_string(store.path(&key).join("src/lib.rt")).unwrap(),
        "locked"
    );
    assert!(Store::new(root, true).cached(&key, &checksum).is_err());
}
