#[path = "support/git.rs"]
mod remotes;
mod support;

use remotes::*;
use std::{fs, path::Path};
use support::*;

fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, base: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(base).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((
                    path.strip_prefix(root).unwrap().display().to_string(),
                    fs::read(path).unwrap(),
                ));
            }
        }
    }
    let mut result = Vec::new();
    walk(root, root, &mut result);
    result.sort();
    result
}

#[test]
fn conflicting_update_cannot_change_the_lock_or_cache() {
    let project = diamond();
    let root = project.path();
    let empty = snapshot(root);
    ok(root, &["lock", "--dry-run"]);
    assert_eq!(empty, snapshot(root));
    ok(root, &["lock"]);
    let tree = ok(root, &["tree"]);
    assert!(tree.contains("(*)"));
    let why = ok(root, &["why", "wire"]);
    assert!(why.contains("demo -> client -> wire (tag v1)"));
    assert!(why.contains("demo -> parser -> wire (tag v1)"));
    assert_eq!(fs::read_dir(root.join(".coil/sources")).unwrap().count(), 3);
    ok(root, &["fetch", "--locked"]);
    conflict(root);
    let before = snapshot(root);
    for args in [
        &["update", "client", "--dry-run"][..],
        &["update", "client"],
    ] {
        let message = err(root, args);
        for expected in [
            "demo -> client -> wire",
            "demo -> parser -> wire",
            "crate 'wire'",
        ] {
            assert!(message.contains(expected), "{message}");
        }
        assert_eq!(before, snapshot(root));
    }
    fs::rename(root.join("remotes"), root.join("unavailable")).unwrap();
    ok(root, &["lock"]);
    ok(root, &["fetch", "--locked", "--offline"]);
    assert_eq!(ok(root, &["tree"]), tree);
}

#[test]
fn locked_fetch_uses_the_commit_even_if_an_annotated_tag_moves() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let lock = fs::read_to_string(root.join("Coil.lock")).unwrap();
    let repo = root.join("remotes/wire");
    let pinned = git(&repo, &["rev-parse", "HEAD"]);
    assert!(lock.contains(&pinned) && !lock.contains(root.to_str().unwrap()));
    write(repo.join("src/lib.rt"), "pub fn version() -> u8 { 8 }");
    let moved = commit(&repo);
    git(&repo, &["tag", "-f", "v1"]);
    fs::rename(root.join(".coil"), root.join("original-cache")).unwrap();
    let before = snapshot(root);
    ok(root, &["why", "wire"]);
    ok(root, &["tree"]);
    ok(root, &["lock", "--locked"]);
    let cold = err(root, &["fetch", "--locked", "--offline"]);
    assert!(
        cold.contains(&git(&root.join("remotes/client"), &["rev-parse", "HEAD"]))
            && cold.contains("not cached"),
        "{cold}"
    );
    assert_eq!(before, snapshot(root));
    ok(root, &["fetch", "--locked"]);
    assert_eq!(fs::read_to_string(root.join("Coil.lock")).unwrap(), lock);
    assert_eq!(
        snapshot(&root.join(".coil")),
        snapshot(&root.join("original-cache"))
    );
    let before = snapshot(root);
    let proposal = ok(root, &["update", "wire", "--dry-run"]);
    assert!(proposal.contains(&moved[..12]) && proposal.contains(&pinned[..12]));
    assert_eq!(before, snapshot(root));
    assert_eq!(ok(root, &["update", "wire"]), proposal);
    assert!(
        fs::read_to_string(root.join("Coil.lock"))
            .unwrap()
            .contains(&moved)
    );
    ok(root, &["fetch", "--locked", "--offline"]);
}

#[test]
fn malformed_and_missing_pins_never_follow_a_live_reference() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let path = root.join("Coil.lock");
    let text = fs::read_to_string(&path).unwrap();
    let pin = git(&root.join("remotes/client"), &["rev-parse", "HEAD"]);
    for bad in [&pin[..32], "0123456789012345678901234567890123456789"] {
        let broken = text.replace(&pin, bad);
        write(&path, &broken);
        let before = snapshot(root);
        for command in [&["lock"][..], &["fetch", "--locked"]] {
            let error = err(root, command);
            if bad.len() == 40 {
                assert!(error.contains(bad), "{error}");
            } else {
                assert!(error.contains("40-digit"), "{error}");
            }
            assert_eq!(before, snapshot(root));
        }
    }
}

#[test]
fn cache_edits_are_detected_before_manifest_use() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let path = fs::read_dir(root.join(".coil/sources"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    write(path.join("src/lib.rt"), "corrupt");
    let message = err(root, &["fetch", "--offline", "--locked"]);
    assert!(message.contains("SHA-256 mismatch"), "{message}");
}

fn monorepo(root: &Path) -> std::path::PathBuf {
    let repo = root.join("monorepo");
    fs::create_dir(&repo).unwrap();
    for dir in ["client", "parser", "wire"] {
        fs::rename(root.join(dir), repo.join(dir)).unwrap();
    }
    git(&repo, &["init", "-qb", "main", "--template="]);
    repo
}

#[test]
fn commit_subdirectory_and_sibling_path_share_a_snapshot() {
    let project = fixture();
    let root = project.path();
    let repo = monorepo(root);
    let rev = commit(&repo);
    write(
        root.join("Coil.toml"),
        format!(
            "
[package]
name = 'demo'
kind = 'bin'
version = '1.0.0'
[dependencies]
client = {{ git = 'file:monorepo', rev = '{rev}', subdir = 'client' }}
parser = {{ git = 'file:monorepo', rev = '{rev}', subdir = 'parser' }}
"
        ),
    );
    ok(root, &["lock"]);
    assert_eq!(fs::read_dir(root.join(".coil/sources")).unwrap().count(), 1);
    assert!(ok(root, &["tree"]).contains(":wire) (*)"));
    assert!(err(root, &["update", "client"]).contains("no moving"));
    assert!(err(root, &["update", "wire"]).contains("no moving"));
    fs::rename(&repo, root.join("absent")).unwrap();
    ok(root, &["lock", "--offline"]);
}

#[test]
fn updating_a_sibling_path_refreshes_only_refs_that_supply_it() {
    let project = fixture();
    let root = project.path();
    let repo = monorepo(root);
    write(
        repo.join("other/Coil.toml"),
        "[package]\nname='other'\nversion='1.0.0'",
    );
    let old = commit(&repo);
    git(&repo, &["tag", "stable"]);
    write(
        root.join("Coil.toml"),
        "
[package]
name = 'demo'
version = '1.0.0'
[dependencies]
client = { git = 'file:monorepo', branch = 'main', subdir = 'client' }
parser = { git = 'file:monorepo', branch = 'main', subdir = 'parser' }
other = { git = 'file:monorepo', tag = 'stable', subdir = 'other' }
",
    );
    ok(root, &["lock"]);
    write(repo.join("wire/src/lib.rt"), "pub fn version() -> u8 { 9 }");
    let new = commit(&repo);
    git(&repo, &["tag", "-f", "stable"]);
    let before = snapshot(root);
    let plan = ok(root, &["update", "wire", "--dry-run"]);
    assert_eq!(before, snapshot(root));
    assert_eq!(plan.matches("shares a Git revision with wire").count(), 2);
    assert!(!plan.contains("other"));
    assert_eq!(ok(root, &["update", "wire"]), plan);
    let lock = fs::read_to_string(root.join("Coil.lock")).unwrap();
    assert_eq!(lock.matches(&new).count(), 3);
    assert_eq!(lock.matches(&old).count(), 1);
    ok(root, &["fetch", "--offline", "--locked"]);
}

#[test]
fn two_writers_preserve_each_others_updates() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let releases = ["client", "parser"].map(|name| {
        let repo = root.join("remotes").join(name);
        write(repo.join("src/lib.rt"), format!("// {name} v2"));
        let id = commit(&repo);
        git(&repo, &["tag", "-f", "v1"]);
        id
    });
    let mut children = ["client", "parser"].map(|name| {
        coil(root)
            .args(["update", name])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    });
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let lock = fs::read_to_string(root.join("Coil.lock")).unwrap();
    for rev in releases {
        assert!(lock.contains(&rev), "{rev} is missing");
    }
    ok(root, &["fetch", "--locked", "--offline"]);
}

#[test]
fn refuses_ambiguous_credentials_and_unsafe_refs() {
    let dir = fixture();
    let root = dir.path();
    for request in [
        "git = 'https://user:secret@example.invalid/p'",
        "git = 'https://example.invalid/p?token=secret'",
        "git = 'ext::touch bad'",
        "git = 'file:repos/a', branch = '-upload-pack'",
        "git = 'file:repos/a', branch = 'main', tag = 'v1'",
        "git = 'file:repos/a', rev = 'deadbeef'",
        "git = 'file:repos/a', subdir = '../escape'",
        "path = 'client', branch = 'main'",
        "path = 'client', git = 'file:repo'",
    ] {
        write(
            root.join("Coil.toml"),
            format!(
                "[package]\nname = 'demo'\nversion = '0.1.0'\n[dependencies]\nclient = {{ {request} }}"
            ),
        );
        let before = snapshot(root);
        let message = err(root, &["lock"]);
        assert!(
            !message.contains("secret") && message.contains("Coil.toml"),
            "{message}"
        );
        assert_eq!(before, snapshot(root));
    }
}

#[test]
fn no_mutation_for_invalid_flag_combinations() {
    let project = diamond();
    let root = project.path();
    let before = snapshot(root);
    for args in [
        &["lock", "--locked", "--dry-run"][..],
        &["fetch", "--dry-run"],
        &["tree", "--locked"],
        &["update", "client", "--locked"],
    ] {
        assert!(err(root, args).contains("Usage:"));
        assert_eq!(before, snapshot(root));
    }
}

#[test]
fn immutable_manifest_cannot_be_redirected_by_editing_a_locked_edge() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let lock = root.join("Coil.lock");
    let text = fs::read_to_string(&lock).unwrap();
    let altered = text.replacen("tag = \"v1\"", "tag = \"v2\"", 1);
    assert_ne!(text, altered);
    write(&lock, &altered);
    fs::rename(root.join("remotes"), root.join("absent")).unwrap();
    for args in [&["fetch", "--locked"][..], &["lock"]] {
        let message = err(root, args);
        assert!(message.contains("disagrees"), "{message}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), altered);
    }
}

#[test]
fn remote_symlinks_cannot_escape_the_cache() {
    let project = diamond();
    let root = project.path();
    let repo = root.join("remotes/client");
    std::os::unix::fs::symlink("../../outside", repo.join("src/link")).unwrap();
    commit(&repo);
    assert!(err(root, &["lock"]).contains("symlinks"));
    assert!(!root.join(".coil").exists());
    assert!(!root.join("Coil.lock").exists());
}

#[test]
fn remote_dependencies_cannot_route_git_fetches_to_local_repositories() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    let path = root.join("Coil.lock");
    let lock = fs::read_to_string(&path).unwrap();
    // Change both the incoming request and the pin. Its child still asks
    // for file:remotes/wire, which only a local fixture may do.
    write(
        &path,
        lock.replace("file:remotes/client", "https://example.invalid/client"),
    );
    let message = err(root, &["fetch", "--locked", "--offline"]);
    assert!(
        message.contains("cannot request a local repository"),
        "{message}"
    );
}

#[test]
fn local_git_directory_cannot_redirect_to_an_external_repository() {
    let project = diamond();
    let root = project.path();
    let other = tempfile::tempdir().unwrap();
    let gitdir = root.join("remotes/client/.git");
    let external = other.path().join("git");
    fs::rename(&gitdir, &external).unwrap();
    std::os::unix::fs::symlink(&external, &gitdir).unwrap();
    for is_file in [false, true] {
        if is_file {
            fs::remove_file(&gitdir).unwrap();
            write(&gitdir, format!("gitdir: {}\n", external.display()));
        }
        let message = err(root, &["lock"]);
        assert!(message.contains("local Git"), "{message}");
        assert!(!root.join("Coil.lock").exists());
        assert!(!root.join(".coil").exists());
    }
}

#[test]
fn a_standalone_bare_repository_is_a_valid_local_source() {
    let project = diamond();
    let root = project.path();
    fs::rename(root.join("remotes/client/.git"), root.join("client.git")).unwrap();
    let manifest = root.join("Coil.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    write(
        manifest,
        text.replace("file:remotes/client", "file:client.git"),
    );
    ok(root, &["lock"]);
    assert!(ok(root, &["tree"]).contains("file:client.git"));
    ok(root, &["fetch", "--locked", "--offline"]);
}
