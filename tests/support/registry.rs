use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::support::write;
use sha2::{Digest, Sha256};

pub fn tar(files: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, text.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap()
}

pub fn index(
    root: &Path,
    registry: &str,
    name: &str,
    version: &str,
    archive: &[u8],
    fields: &str,
) -> PathBuf {
    let archive_path = root.join(format!("{registry}/crates/{name}/{version}.tar"));
    write(&archive_path, archive);
    let file = root.join(format!("{registry}/index/{name}.toml"));
    let prev = fs::read_to_string(&file).unwrap_or_default();
    let sha = hex::encode(Sha256::digest(archive));
    write(
        file,
        format!("{prev}\n[[release]]\nversion = '{version}'\nsha256 = '{sha}'\n{fields}\n"),
    );
    archive_path
}

pub fn release(root: &Path, registry: &str, name: &str, version: &str, fields: &str) -> PathBuf {
    let manifest = format!("[package]\nname = '{name}'\nversion = '{version}'\n{fields}\n");
    let manifest = manifest.replace("[release.dependencies]", "[dependencies]");
    let major = version.split('.').next().unwrap();
    let code = format!("pub fn version() -> u8 {{ {major} }}");
    let archive = tar(&[("Coil.toml", &manifest), ("src/lib.rt", &code)]);
    index(root, registry, name, version, &archive, fields)
}

pub fn project(root: &Path, deps: &str) {
    write(
        root.join("Coil.toml"),
        format!(
            "
[package]
name = 'app'
version = '1.0.0'
kind = 'bin'
[registries]
local = 'local'
private = 'private'
[dependencies]
{deps}
"
        ),
    );
    write(root.join("src/main.rt"), "fn main() {}");
}
