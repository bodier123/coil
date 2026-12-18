use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};

use super::Pin;
use crate::manifest::{Package, directory};
use crate::store::{MAX_BYTES, MAX_FILES, owned, safe_file};

pub struct Archive {
    pub dir: TempDir,
    pending: Option<NamedTempFile>,
}

impl Archive {
    pub fn open(root: &Path, pin: &Pin, package: &Package) -> Result<Self> {
        pin.validate()?;
        let key = pin.key();
        let mut cached = None;
        if let Some(base) = owned(root, false)?
            && base.join("archives").try_exists()?
        {
            let local = directory(&base, "archives")?.join(&key);
            if local.try_exists()? {
                cached = Some(local);
            }
        }
        let path = if let Some(path) = &cached {
            path.clone()
        } else {
            let registry = directory(root, &pin.path)?;
            let folder = directory(&registry, &format!("crates/{}", package.name))?;
            folder.join(format!("{}.tar", package.version))
        };
        ensure!(
            fs::symlink_metadata(&path)
                .with_context(|| format!("cannot open {}", path.display()))?
                .is_file(),
            "archive must be a regular file: {}",
            path.display()
        );
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "archive exceeds 256 MiB");
        let actual = hex::encode(Sha256::digest(&bytes));
        ensure!(
            pin.sha256 == actual,
            "SHA-256 mismatch for {}: expected {}, got {actual}",
            path.display(),
            pin.sha256
        );

        // Extract the bytes we hashed, never a second read of a mutable path.
        let dir = tempfile::tempdir()?;
        extract(&bytes, dir.path())?;
        let pending = if cached.is_none() {
            let mut temp = NamedTempFile::new()?;
            temp.write_all(&bytes)?;
            Some(temp)
        } else {
            None
        };
        Ok(Self { dir, pending })
    }

    pub fn publish(&self, root: &Path, key: &str) -> Result<()> {
        let Some(data) = &self.pending else {
            return Ok(());
        };
        let base = owned(root, true)?.unwrap();
        if !base.join("archives").try_exists()? {
            fs::create_dir(base.join("archives"))?;
        }
        let cache = directory(&base, "archives")?;
        let mut file = NamedTempFile::new_in(&cache)?;
        io::copy(&mut data.reopen()?, &mut file)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(cache.join(key))?;
        Ok(())
    }
}

fn extract(bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(bytes);
    let mut remaining = MAX_BYTES;
    for (i, entry) in archive.entries()?.enumerate() {
        ensure!(i < MAX_FILES, "too many archive entries");
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_dir() || kind.is_file(),
            "links, devices and special archive entries are not supported"
        );
        let path = entry.path_bytes();
        let name = std::str::from_utf8(&path)?.trim_end_matches('/');
        safe_file(name)?;
        let file = dest.join(name);
        if kind.is_dir() {
            fs::create_dir_all(file)?;
        } else {
            let size = entry.size();
            remaining = remaining
                .checked_sub(size)
                .context("extracted archive exceeds 256 MiB")?;
            fs::create_dir_all(file.parent().unwrap())?;
            let mut output =
                File::create_new(&file).context("duplicate or invalid archive entry")?;
            ensure!(
                io::copy(&mut entry, &mut output)? == size,
                "truncated archive entry"
            );
        }
    }
    Ok(())
}
