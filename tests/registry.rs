#[path = "support/registry.rs"]
mod registry;
mod support;

use registry::*;
use std::{fs, path::Path};
use support::{coil, err, ok, write};

fn diamond(root: &Path, newest_first: bool) {
    let mut versions = ["1.0.0", "2.0.0"];
    if newest_first {
        versions.reverse();
    }
    for version in versions {
        release(root, "local", "wire", version, "");
    }
    for (name, version) in [("client", "1.0.0"), ("parser", "1.0.0")] {
        release(
            root,
            "local",
            name,
            version,
            "[release.dependencies]\nwire={registry='local',version='^1'}",
        );
    }
    release(
        root,
        "local",
        "client",
        "1.1.0",
        "[release.dependencies]\nextra={registry='local',version='*'}\nwire={registry='local',version='^2'}",
    );
    let orphan = release(root, "local", "extra", "1.0.0", "");
    fs::remove_file(orphan).unwrap();
}

fn app(root: &Path, client: &str) {
    project(
        root,
        &format!(
            "client={{version='{client}', registry='local'}}\nparser={{version='^1', registry='local'}}"
        ),
    );
}

#[test]
fn name_conflict_reconsiders_parent_and_prunes_rejected_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    diamond(root, false);
    app(root, "=1.1.0");
    let conflict = err(root, &["lock"]);
    for part in [
        "crate 'wire'",
        "app -> client -> wire",
        "app -> parser -> wire",
        "=1.1.0",
        "^1",
        "^2",
    ] {
        assert!(conflict.contains(part), "{conflict}");
    }
    assert!(!root.join(".coil").exists());
    app(root, "^1");
    let plan = ok(root, &["lock", "--dry-run"]);
    assert!(!root.join(".coil").exists());
    ok(root, &["lock", "--offline"]);
    assert_eq!(plan, ok(root, &["tree"]));
    assert!(plan.contains("client v1.0.0") && plan.contains("(*)") && !plan.contains("extra"));
    assert!(ok(root, &["why", "wire"]).contains("^1 from local"));
    assert_eq!(
        fs::read_dir(root.join(".coil/archives")).unwrap().count(),
        3
    );
    let lock = fs::read(root.join("Coil.lock")).unwrap();
    let other = tempfile::tempdir().unwrap();
    diamond(other.path(), true);
    app(other.path(), "^1");
    ok(other.path(), &["lock"]);
    assert_eq!(fs::read(other.path().join("Coil.lock")).unwrap(), lock);
    fs::rename(root.join("local"), root.join("absent")).unwrap();
    ok(root, &["fetch", "--locked", "--offline"]);
    ok(root, &["lock", "--offline"]);
}

#[test]
fn only_selected_registry_can_supply_a_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='1',registry='private'}");
    release(root, "local", "wire", "1.0.0", "");
    assert!(err(root, &["lock"]).contains("private"));
    release(root, "private", "wire", "1.0.0", "");
    ok(root, &["lock"]);
    let tree = ok(root, &["tree"]);
    assert!(tree.contains("registry private") && !tree.contains("registry local"));
    fs::remove_dir_all(root.join("private")).unwrap();
    fs::remove_dir_all(root.join(".coil")).unwrap();
    assert!(err(root, &["fetch", "--locked"]).contains("private"));
}

#[test]
fn corrupt_archive_is_never_published_and_retry_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='1',registry='local'}");
    let path = release(root, "local", "wire", "1.0.0", "");
    let mut bytes = fs::read(&path).unwrap();
    bytes[100] ^= 1;
    write(&path, &bytes);
    assert!(err(root, &["lock"]).contains("SHA-256 mismatch"));
    assert!(!root.join("Coil.lock").exists() && !root.join(".coil").exists());
    bytes[100] ^= 1;
    write(path, &bytes);
    ok(root, &["lock"]);
    let cache = root.join(".coil/archives");
    let file = fs::read_dir(cache).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read(&file).unwrap(), bytes);
    write(file, "bad");
    assert!(err(root, &["fetch", "--locked"]).contains("SHA-256 mismatch"));
}

#[test]
fn conservative_updates_release_only_what_is_needed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "client={version='1',registry='local'}\nother={version='1',registry='local'}",
    );
    release(root, "local", "wire", "1.0.0", "");
    release(root, "local", "other", "1.0.0", "");
    release(
        root,
        "local",
        "client",
        "1.0.0",
        "[release.dependencies]\nwire={version='1',registry='local'}",
    );
    ok(root, &["lock"]);
    let initial = fs::read(root.join("Coil.lock")).unwrap();
    release(root, "local", "wire", "2.0.0", "");
    release(root, "local", "other", "1.1.0", "");
    release(
        root,
        "local",
        "client",
        "1.1.0",
        "[release.dependencies]\nwire={version='2',registry='local'}",
    );
    ok(root, &["lock"]);
    assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), initial);
    let dry = ok(root, &["update", "client", "--dry-run"]);
    assert!(
        dry.contains("client v1.1.0")
            && dry.contains("wire v2.0.0")
            && dry.contains("required")
            && !dry.contains("other"),
        "{dry}"
    );
    assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), initial);
    assert_eq!(dry, ok(root, &["update", "client"]));
    assert!(ok(root, &["tree"]).contains("other v1.0.0"));
}

#[test]
fn skips_newest_if_it_creates_a_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "a={version='*',registry='local'}");
    release(root, "local", "a", "1.0.0", "");
    release(
        root,
        "local",
        "a",
        "2.0.0",
        "[release.dependencies]\nb={version='*',registry='local'}",
    );
    release(
        root,
        "local",
        "b",
        "1.0.0",
        "[release.dependencies]\na={version='*',registry='local'}",
    );
    ok(root, &["lock"]);
    let tree = ok(root, &["tree"]);
    assert!(tree.contains("a v1.0.0") && !tree.contains("b v"));
}

#[test]
fn yanked_release_requires_an_existing_pin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='1',registry='local'}");
    release(root, "local", "wire", "1.0.0", "");
    ok(root, &["lock"]);
    let index = root.join("local/index/wire.toml");
    write(
        &index,
        fs::read_to_string(&index).unwrap() + "yanked=true\n",
    );
    let result = coil(root).arg("lock").output().unwrap();
    assert!(result.status.success() && String::from_utf8_lossy(&result.stderr).contains("yanked"));
    fs::remove_file(root.join("Coil.lock")).unwrap();
    assert!(err(root, &["lock"]).contains("no matching release"));
}

#[test]
fn root_patch_can_join_path_and_registry_edges() {
    let dir = support::fixture();
    let root = dir.path();
    let manifest = fs::read_to_string(root.join("Coil.toml")).unwrap();
    write(
        root.join("Coil.toml"),
        manifest
            + "\n[registries]\nlocal = 'local'\n[patch]\nwire = {registry='local',version='*'}",
    );
    release(root, "local", "wire", "2.0.0", "");
    ok(root, &["lock"]);
    let tree = ok(root, &["tree"]);
    assert!(tree.contains("wire v2.0.0 (registry local) (*)"), "{tree}");
}

#[test]
fn rejects_metadata_archive_disagreement() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='*',registry='local'}");
    let archive = tar(&[("Coil.toml", "[package]\nname='different'\nversion='1.0.0'")]);
    index(root, "local", "wire", "1.0.0", &archive, "");
    assert!(err(root, &["lock"]).contains("disagrees"));
    assert!(!root.join(".coil").exists());
}

#[test]
fn emitted_name_collides_across_distinct_package_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "a={version='*',registry='local'}\nb={version='*',registry='private'}",
    );
    release(root, "local", "a", "1.0.0", "crate='wire'");
    release(root, "private", "b", "1.0.0", "crate='wire'");
    let error = err(root, &["lock"]);
    assert!(
        error.contains("crate 'wire'") && error.contains("app -> a") && error.contains("app -> b")
    );
    release(root, "local", "a", "0.9.0", "crate='alternate'");
    ok(root, &["lock"]);
    assert!(ok(root, &["tree"]).contains("a v0.9.0"));
}

#[test]
fn rejects_links_traversal_and_duplicates_even_with_valid_digests() {
    let mut link = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(0);
    header.set_mode(0o755);
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_link_name("../outside").unwrap();
    link.append_data(&mut header, "src", std::io::empty())
        .unwrap();
    let mut traversal = tar(&[("innocuous", "x")]);
    let mut header = tar::Header::new_gnu();
    header.as_mut_bytes().copy_from_slice(&traversal[..512]);
    header.as_mut_bytes()[..9].copy_from_slice(b"../escape");
    header.set_cksum();
    traversal[..512].copy_from_slice(header.as_bytes());
    for (archive, expected) in [
        (link.into_inner().unwrap(), "links"),
        (traversal, "escapes"),
        (tar(&[("a", "x"), ("a", "y")]), "duplicate"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        project(root, "wire={version='*',registry='local'}");
        index(root, "local", "wire", "1.0.0", &archive, "");
        let error = err(root, &["lock"]);
        assert!(error.contains(expected), "{error}");
        assert!(!root.join(".coil").exists());
    }
}

#[test]
fn interrupted_extraction_does_not_block_two_clean_fetchers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='*',registry='local'}");
    let archive = tar(&[
        ("Coil.toml", "[package]\nname='wire'\nversion='1.0.0'"),
        ("src/lib.rt", &"x".repeat(32 * 1024)),
    ]);
    index(root, "local", "wire", "1.0.0", &archive, "");
    ok(root, &["lock"]);
    fs::remove_dir_all(root.join(".coil")).unwrap();
    let staging = root.join("tmp");
    fs::create_dir(&staging).unwrap();
    // Linux sends SIGXFSZ halfway through the second file. This avoids a race
    // between the test process and a tiny extraction on a hot filesystem.
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::Command::new("prlimit")
        .current_dir(root)
        .args([
            "--fsize=16384:16384",
            "--",
            env!("CARGO_BIN_EXE_coil"),
            "fetch",
            "--locked",
        ])
        .env("TMPDIR", &staging)
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGXFSZ));
    assert!(fs::read_dir(&staging).unwrap().flatten().any(|entry| {
        fs::metadata(entry.path().join("src/lib.rt")).is_ok_and(|m| m.len() == 16384)
    }));
    assert!(!root.join(".coil").exists());
    let mut fetchers = [0, 1].map(|_| {
        coil(root)
            .args(["fetch", "--locked"])
            .env("TMPDIR", &staging)
            .spawn()
            .unwrap()
    });
    for child in &mut fetchers {
        assert!(child.wait().unwrap().success());
    }
    let cache = root.join(".coil/archives");
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
    let published = fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read(published).unwrap(), archive);
}

#[test]
fn locked_preferences_belong_to_edges_even_when_the_crate_name_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "current={package='wire', version='*',registry='local'}\nlegacy={package='wire',version='1',registry='local'}",
    );
    release(root, "local", "wire", "1.0.0", "crate='old_wire'");
    release(root, "local", "wire", "2.0.0", "crate='wire'");
    ok(root, &["lock"]);
    let lock = fs::read(root.join("Coil.lock")).unwrap();
    let tree = ok(root, &["tree"]);
    for version in ["1.0.0", "2.0.0"] {
        assert!(tree.contains(version));
    }
    ok(root, &["fetch", "--locked", "--offline"]);
    ok(root, &["lock"]);
    assert_eq!(lock, fs::read(root.join("Coil.lock")).unwrap());
}

#[test]
fn a_removed_index_record_does_not_silently_upgrade_a_pin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "wire={version='1',registry='local'}");
    release(root, "local", "wire", "1.0.0", "");
    ok(root, &["lock"]);
    let lock = fs::read(root.join("Coil.lock")).unwrap();
    fs::remove_file(root.join("local/index/wire.toml")).unwrap();
    release(root, "local", "wire", "1.1.0", "");
    ok(root, &["lock"]);
    assert_eq!(lock, fs::read(root.join("Coil.lock")).unwrap());
    assert!(ok(root, &["update", "wire"]).contains("wire v1.1.0"));
}

#[test]
fn an_index_cannot_introduce_local_paths_or_git_fetches() {
    for dep in ["path='src'", "git='https://example.invalid/wire'"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        project(root, "client={version='*', registry='local'}");
        release(
            root,
            "local",
            "client",
            "1.0.0",
            &format!("[release.dependencies]\nwire={{{dep}}}"),
        );
        let message = err(root, &["lock", "--offline"]);
        assert!(message.contains("only request registry"), "{message}");
        assert!(!root.join(".coil").exists());
    }
}
