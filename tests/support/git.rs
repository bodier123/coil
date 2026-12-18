use std::{fs, path::Path, process::Command};

use tempfile::TempDir;

use crate::support::{fixture, write};

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub fn commit(repo: &Path) -> String {
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "release"]);
    git(repo, &["rev-parse", "HEAD"])
}

pub fn diamond() -> TempDir {
    let project = fixture();
    let root = project.path();
    fs::create_dir(root.join("remotes")).unwrap();
    for name in ["wire", "client", "parser"] {
        let repo = root.join("remotes").join(name);
        fs::rename(root.join(name), &repo).unwrap();
        git(&repo, &["init", "-qb", "main", "--template="]);
        if name != "wire" {
            let path = repo.join("Coil.toml");
            let text = fs::read_to_string(&path).unwrap();
            write(
                &path,
                text.replace(
                    "path = \"../wire\"",
                    "git = 'file:remotes/wire', tag = 'v1'",
                ),
            );
        }
        commit(&repo);
        git(&repo, &["tag", "-a", "v1", "-m", "first"]);
    }
    write(
        root.join("Coil.toml"),
        "
[package]
name = 'demo'
version = '0.1.0'
kind = 'bin'
[dependencies]
client = { git = 'file:remotes/client', branch = 'main' }
parser = { git = 'file:remotes/parser', tag = 'v1' }
",
    );
    project
}

pub fn conflict(root: &Path) {
    let wire = root.join("remotes/wire");
    write(wire.join("src/lib.rt"), "pub fn version() -> u8 { 8 }");
    commit(&wire);
    git(&wire, &["tag", "v2"]);
    let client = root.join("remotes/client");
    let text = fs::read_to_string(client.join("Coil.toml")).unwrap();
    write(client.join("Coil.toml"), text.replace("v1", "v2"));
    commit(&client);
}
