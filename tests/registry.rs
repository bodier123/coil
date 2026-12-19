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
    let report: serde_json::Value =
        serde_json::from_str(&ok(root, &["update", "client", "--dry-run", "--json"])).unwrap();
    let changes = report["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0]["reason"], "requested");
    assert_eq!(changes[1]["before"]["package"]["version"], "1.0.0");
    assert_eq!(changes[1]["after"]["package"]["version"], "2.0.0");
    assert_eq!(changes[1]["reason"], "required by client (^2 from local)");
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
fn disjoint_version_ranges_can_still_coexist_after_a_crate_rename() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "current={package='wire',version='2',registry='local'}\nlegacy={package='wire',version='1',registry='local'}",
    );
    release(root, "local", "wire", "2.1.0", "");
    release(root, "local", "wire", "2.0.0", "crate='wire_v2'");
    release(root, "local", "wire", "1.0.0", "");
    ok(root, &["lock", "--offline"]);
    let tree = ok(root, &["tree"]);
    assert!(
        tree.contains("wire v1.0.0") && tree.contains("wire v2.0.0"),
        "{tree}"
    );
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

fn workspace(root: &Path) {
    write(
        root.join("Coil.toml"),
        "[workspace]\nmembers=['apps/old','apps/new']\n[registries]\nlocal='registry'\n",
    );
    for (version, name, dir, dep) in [
        (1, "legacy", "old", "client"),
        (2, "current", "new", "parser"),
    ] {
        release(root, "registry", "wire", &format!("{version}.0.0"), "");
        write(
            root.join(format!("{dep}/Coil.toml")),
            format!(
                "[package]\nname='{dep}'\nversion='1.0.0'\n[dependencies]\nwire={{version='{version}',registry='local'}}"
            ),
        );
        write(
            root.join(format!("{dep}/src/lib.rt")),
            "pub fn version() -> u8 { wire::version() }",
        );
        let app = root.join("apps").join(dir);
        write(
            app.join("Coil.toml"),
            format!(
                "[package]\nname='{name}'\nversion='1.0.0'\nkind='bin'\ncrate='demo'\n[dependencies]\n{dep}={{path='../../{dep}'}}\n"
            ),
        );
        write(
            app.join("src/main.rt"),
            format!("#[unconfined]\nfn main() {{ println!(\"{{}}\", {dep}::version()); }}\n"),
        );
    }
}

#[test]
fn workspace_uses_a_separate_namespace_for_each_binary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    let missing = err(root, &["build"]);
    assert!(
        missing.contains("-p") && missing.contains("current, legacy"),
        "{missing}"
    );
    assert!(err(root, &["run", "-p", "absent"]).contains("unknown package"));
    assert!(!root.join("Coil.lock").exists() && !root.join(".coil").exists());
    ok(root, &["lock"]);
    let lock = fs::read(root.join("Coil.lock")).unwrap();
    let before = ok(root, &["tree", "-p", "legacy"]);
    let after = ok(root, &["tree", "--package", "current"]);
    assert!(before.contains("wire v1.0.0") && !before.contains("wire v2.0.0"));
    assert!(after.contains("wire v2.0.0") && !after.contains("wire v1.0.0"));
    assert_eq!(ok(root, &["tree"]), after + &before);
    assert!(ok(root, &["why", "wire", "-p", "legacy"]).contains("client -> wire"));
    assert!(ok(root, &["why", "parser"]).contains("parser v1.0.0"));
    assert!(err(root, &["tree", "-p", "absent"]).contains("unknown package"));
    let manifest = root.join("Coil.toml");
    write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("'apps/old','apps/new'", "'apps/new','apps/old'"),
    );
    ok(root, &["lock"]);
    assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), lock);
    let current = root.join("apps/new/Coil.toml");
    write(
        &current,
        fs::read_to_string(&current).unwrap() + "client={path='../../client'}\n",
    );
    let error = err(root, &["lock"]);
    for phrase in [
        "crate 'wire'",
        "current -> client -> wire",
        "current -> parser -> wire",
    ] {
        assert!(error.contains(phrase), "{error}");
    }
    assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), lock);
}

#[test]
fn locked_fetch_only_needs_the_selected_workspace_archives() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    ok(root, &["lock"]);
    fs::remove_dir_all(root.join(".coil")).unwrap();
    fs::remove_file(root.join("registry/crates/wire/2.0.0.tar")).unwrap();
    ok(root, &["fetch", "--locked", "--offline", "-p", "legacy"]);
    assert_eq!(
        fs::read_dir(root.join(".coil/archives")).unwrap().count(),
        1
    );
    assert!(err(root, &["fetch", "--locked", "--offline"]).contains("2.0.0.tar"));
}

#[test]
fn malformed_or_moved_workspace_members_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    ok(root, &["lock"]);
    let manifest = root.join("Coil.toml");
    std::os::unix::fs::symlink(root.join("apps/old"), root.join("link")).unwrap();
    for (paths, phrase) in [
        ("", "no members"),
        ("'apps/new','apps/new'", "duplicate"),
        ("'link'", "symlinks"),
        ("'../outside'", "escapes"),
        ("'.'", "cannot be a member"),
    ] {
        write(&manifest, format!("[workspace]\nmembers=[{paths}]"));
        let message = err(root, &["lock"]);
        assert!(message.contains(phrase), "{message}");
    }
    write(
        manifest,
        "[workspace]\nmembers=['apps/old']\n[registries]\nlocal='registry'",
    );
    assert!(err(root, &["lock", "--locked"]).contains("stale"));
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
fn runs_independent_workspace_binaries_with_the_same_output_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    ok(root, &["lock"]);
    fs::rename(root.join("registry"), root.join("unavailable")).unwrap();
    for (package, expected) in [("legacy", "1\n"), ("current", "2\n"), ("legacy", "1\n")] {
        assert_eq!(
            ok(
                root,
                &["run", "-p", package, "--offline", "--locked", "-j2"]
            ),
            expected
        );
    }
    for (package, expected) in [("current", b"2\n"), ("legacy", b"1\n")] {
        let bin = root.join(".coil/build/dev/verified").join(package);
        assert_eq!(
            std::process::Command::new(bin).output().unwrap().stdout,
            expected
        );
    }
}

#[test]
fn a_workspace_lock_cannot_assign_two_digests_to_one_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    let parser = root.join("parser/Coil.toml");
    write(
        &parser,
        fs::read_to_string(&parser)
            .unwrap()
            .replace("version='2'", "version='1'"),
    );
    ok(root, &["lock"]);
    assert_eq!(
        fs::read_dir(root.join(".coil/archives")).unwrap().count(),
        1
    );
    let lock = root.join("Coil.lock");
    let mut text: toml::Value = toml::from_str(&fs::read_to_string(&lock).unwrap()).unwrap();
    text["program"]["legacy"]["crates"]["wire"]["source"]["registry"]["sha256"] =
        toml::Value::String("a".repeat(64));
    write(&lock, toml::to_string(&text).unwrap());
    let error = err(root, &["fetch", "--locked", "--offline"]);
    assert!(error.contains("inconsistent archive pins"), "{error}");
}

#[test]
fn explains_the_rejected_newest_parent_on_a_no_op_update() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    diamond(root, false);
    app(root, "^1");
    ok(root, &["lock"]);
    let before = fs::read(root.join("Coil.lock")).unwrap();
    let result = coil(root)
        .args(["update", "client", "--dry-run"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let text = String::from_utf8(result.stderr).unwrap();
    let report: serde_json::Value =
        serde_json::from_str(&ok(root, &["update", "client", "--dry-run", "--json"])).unwrap();
    assert_eq!(report["changes"], serde_json::json!([]));
    let reason = report["rejected"]["app"].as_str().unwrap();
    for phrase in ["v1.1.0", "app -> client -> wire", "app -> parser -> wire"] {
        assert!(
            reason.contains(phrase) && text.contains(phrase),
            "{reason} / {text}"
        );
    }
    assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), before);
}

#[test]
fn targeted_update_can_move_an_earlier_siblings_shared_pin() {
    let project_dir = tempfile::tempdir().unwrap();
    let root = project_dir.path();
    project(
        root,
        "alpha={version='1', registry='local'}\nbeta={version='1', registry='local'}",
    );
    release(
        root,
        "local",
        "alpha",
        "1.0.0",
        "[release.dependencies]\nwire={version='*',registry='local'}",
    );
    release(
        root,
        "local",
        "beta",
        "1.0.0",
        "[release.dependencies]\nclient={version='1',registry='local'}",
    );
    release(
        root,
        "local",
        "client",
        "1.0.0",
        "[release.dependencies]\nwire={version='1',registry='local'}",
    );
    release(root, "local", "wire", "1.0.0", "");
    ok(root, &["lock"]);
    release(
        root,
        "local",
        "client",
        "1.1.0",
        "[release.dependencies]\nwire={version='2',registry='local'}",
    );
    release(root, "local", "wire", "2.0.0", "");
    let proposal = ok(root, &["update", "client", "--dry-run"]);
    assert!(
        proposal.contains("client v1.1.0") && proposal.contains("wire v2.0.0"),
        "{proposal}"
    );
    assert_eq!(ok(root, &["update", "client"]), proposal);
    ok(root, &["fetch", "--locked", "--offline"]);
}

#[test]
fn resolving_many_archives_keeps_a_bounded_number_of_files_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut requests = String::new();
    for i in 0..64 {
        let name = format!("dep{i}");
        release(root, "local", &name, "1.0.0", "");
        requests.push_str(&format!("{name}={{registry='local',version='1'}}\n"));
    }
    project(root, &requests);
    let output = std::process::Command::new("prlimit")
        .current_dir(root)
        .args([
            "--nofile=32:32",
            "--",
            env!("CARGO_BIN_EXE_coil"),
            "lock",
            "--offline",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_dir(root.join(".coil/archives")).unwrap().count(),
        64
    );
    ok(root, &["fetch", "--locked", "--offline"]);
}

#[test]
fn patch_changes_the_source_and_preserves_the_requested_range() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "wire={version='1',registry='local'}\n[patch]\nwire={path='checkout'}",
    );
    let manifest = root.join("checkout/Coil.toml");
    let version = |major| format!("[package]\nname='wire'\nversion='{major}.0.0'\n");
    write(&manifest, version(2));
    let conflict = err(root, &["lock"]);
    for item in ["app -> wire", "^1", "checkout", "2.0.0"] {
        assert!(conflict.contains(item), "{conflict}");
    }
    assert!(!root.join("Coil.lock").exists());
    write(&manifest, version(1));
    ok(root, &["lock"]);
    let lock = root.join("Coil.lock");
    let text = fs::read_to_string(&lock).unwrap();
    let edited = text.replace(
        "name = \"wire\", version = \"1.0.0\"",
        "name = \"wire\", version = \"2.0.0\"",
    );
    assert_ne!(text, edited);
    write(&manifest, version(2));
    write(&lock, &edited);
    assert!(err(root, &["fetch", "--locked"]).contains("does not satisfy"));
    assert_eq!(fs::read_to_string(&lock).unwrap(), edited);
}

#[test]
fn patched_registry_must_satisfy_both_version_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(
        root,
        "wire={version='1',registry='local'}\n[patch]\nwire={registry='private',version='>=1.1'}",
    );
    for version in ["1.0.0", "1.1.0", "2.0.0"] {
        release(root, "private", "wire", version, "");
    }
    ok(root, &["lock"]);
    assert!(ok(root, &["tree"]).contains("wire v1.1.0 (registry private)"));
}

#[test]
fn invalid_index_dependency_names_are_not_printed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, "client={registry='local',version='1'}");
    release(
        root,
        "local",
        "client",
        "1.0.0",
        "[release.dependencies]\n'https://user:secret@example.invalid/x'={version='1',registry='local'}",
    );
    let error = err(root, &["lock"]);
    assert!(
        error.contains("client.toml") && !error.contains("secret"),
        "{error}"
    );
}
