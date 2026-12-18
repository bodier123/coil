mod support;
use std::{fs, os::unix::fs::symlink};
use support::*;

#[test]
fn shared_package_retains_both_edges() {
    let dir = fixture();
    let root = dir.path();
    assert!(err(root, &["tree"]).contains("coil lock"));
    assert!(err(root, &["why", "wire"]).contains("missing"));
    assert!(err(root, &["lock", "--locked"]).contains("missing"));
    let plan = ok(root, &["lock", "--dry-run"]);
    assert!(!root.join("Coil.lock").exists());
    ok(root, &["lock"]);
    let path = root.join("Coil.lock");
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let bytes = fs::read_to_string(&path).unwrap();
    assert_eq!(bytes, include_str!("../examples/diamond/Coil.lock"));
    assert_eq!(ok(root, &["tree"]), plan);
    assert!(plan.contains("wire v1.0.0 (wire) (*)"));
    let why = ok(root, &["why", "wire"]);
    assert!(why.contains("demo -> client -> wire"));
    assert!(why.contains("demo -> parser -> wire"));
    assert!(err(root, &["why", "missing"]).contains("missing"));
    write(root.join("client/src/lib.rt"), "pub fn send() -> u8 { 0 }");
    ok(root, &["lock", "--locked"]);
    ok(root, &["lock"]);
    assert_eq!(before, fs::metadata(&path).unwrap().modified().unwrap());
    assert_eq!(bytes, fs::read_to_string(path).unwrap());
}

#[test]
fn portable_lock_ignores_declaration_order_but_tracks_edges() {
    let dir = fixture();
    let root = dir.path();
    let path = root.join("Coil.toml");
    let text = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<_> = text.lines().collect();
    let last = lines.len() - 1;
    lines.swap(last, last - 1);
    write(&path, lines.join("\n"));
    ok(root, &["lock"]);
    let expected = include_str!("../examples/diamond/Coil.lock");
    let lock = root.join("Coil.lock");
    assert_eq!(expected, fs::read_to_string(&lock).unwrap());
    write(&path, lines[..last].join("\n"));
    for args in [&["tree"][..], &["why", "wire"], &["lock", "--locked"]] {
        assert!(err(root, args).contains("stale"));
        assert_eq!(expected, fs::read_to_string(&lock).unwrap());
    }
    ok(root, &["lock"]);
    assert!(!ok(root, &["tree"]).contains("client"));
}

#[test]
fn detects_cycle_after_root_patch() {
    let dir = fixture();
    let root = dir.path();
    let path = root.join("Coil.toml");
    let text = fs::read_to_string(&path).unwrap();
    write(path, text + "\n[patch]\nwire = { path = 'replacement' }");
    write(
        root.join("replacement/Coil.toml"),
        "
[package]
name = 'wire'
version = '1.0.0'
[dependencies]
parser = {path = '../parser'}",
    );
    let message = err(root, &["lock"]);
    assert!(
        message.contains("cycle") && message.contains("wire -> parser -> wire"),
        "{message}"
    );
    assert!(!root.join("Coil.lock").exists());
}

#[test]
fn package_alias_does_not_rename_an_emitted_crate() {
    let dir = fixture();
    let root = dir.path();
    ok(root, &["lock"]);
    let manifest = root.join("parser/Coil.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    write(
        manifest,
        text.replace(
            "wire = { path = \"../wire\"",
            "codec = { package = 'protocol', path = '../new'",
        ),
    );
    write(
        root.join("new/Coil.toml"),
        "[package]\nname='protocol'\ncrate='wire'\nversion='2.0.0'",
    );
    let message = err(root, &["lock"]);
    for expected in [
        "crate 'wire'",
        "demo -> client -> wire",
        "demo -> parser -> protocol",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert_eq!(
        fs::read_to_string(root.join("Coil.lock")).unwrap(),
        include_str!("../examples/diamond/Coil.lock")
    );
}

#[test]
fn rejects_malformed_sources_and_paths() {
    let dir = fixture();
    let root = dir.path();
    let original = fs::read_to_string(root.join("client/Coil.toml")).unwrap();
    for (replacement, expected) in [
        ("../../outside", "escapes"),
        ("/etc", "relative"),
        (".git", "reserved"),
        ("../link", "symlinks"),
    ] {
        if replacement.ends_with("link") {
            symlink(root.join("wire"), root.join("link")).unwrap();
        }
        write(
            root.join("client/Coil.toml"),
            original.replace("../wire", replacement),
        );
        let message = err(root, &["lock"]);
        assert!(message.contains(expected), "{message}");
    }
    write(
        root.join("client/Coil.toml"),
        original + "\n[patch]\nwire = {path = '.'}",
    );
    assert!(err(root, &["lock"]).contains("only allowed"));
    write(
        root.join("Coil.toml"),
        "[package]\nname='bad'\nversion='1.0.0'\nkidn='lib'",
    );
    let message = err(root, &["lock"]);
    assert!(
        message.contains("Coil.toml:4:") && message.contains("unknown field"),
        "{message}"
    );
}

#[test]
fn refuses_corrupt_or_unreadable_lock_before_resolution() {
    let dir = fixture();
    let root = dir.path();
    let path = root.join("Coil.lock");
    let good = include_str!("../examples/diamond/Coil.lock");
    for (text, expected) in [
        ("version = 999\n".into(), "unsupported lock version"),
        (
            good.replace("to = \"parser\"", "to = \"ghost\""),
            "missing crate",
        ),
        (
            good.replace("source = { path = \"wire\"", "source = { path = \"alias\""),
            "wrong source",
        ),
        ("version =".into(), "Coil.lock:1:"),
    ] {
        write(&path, &text);
        let message = err(root, &["lock"]);
        assert!(message.contains(expected), "{message}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    fs::set_permissions(
        &path,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o000),
    )
    .unwrap();
    // Root can read mode 000. It should see the malformed document.
    let message = err(root, &["lock"]);
    assert!(
        message.contains("Permission denied") || message.contains("Coil.lock:1:"),
        "{message}"
    );
}

#[test]
fn malformed_values_cannot_leak_credentials_in_diagnostics() {
    let dir = fixture();
    let root = dir.path();
    let url = "https://user:secret@example.invalid/project";
    for invalid in [
        format!("'{url}'"),
        format!("{{ path = '{url}' }}"),
        format!("{{ git = ['{url}'] }}"),
        format!("{{ git = 'file:{url}' }}"),
        format!("{{ '{url}' = true }}"),
    ] {
        write(
            root.join("Coil.toml"),
            format!("[package]\nname='demo'\nversion='0.1.0'\n[dependencies]\nclient={invalid}"),
        );
        let message = err(root, &["lock"]);
        assert!(
            message.contains("Coil.toml") && !message.contains("secret"),
            "{message}"
        );
    }
}

#[test]
fn a_lock_or_manifest_cannot_point_outside_the_project() {
    let dir = fixture();
    let root = dir.path();
    let other = fixture();
    ok(other.path(), &["lock"]);
    symlink(other.path().join("Coil.lock"), root.join("Coil.lock")).unwrap();
    assert!(err(root, &["lock"]).contains("Coil.lock"));
    fs::remove_file(root.join("Coil.lock")).unwrap();
    fs::remove_file(root.join("client/Coil.toml")).unwrap();
    symlink(
        other.path().join("client/Coil.toml"),
        root.join("client/Coil.toml"),
    )
    .unwrap();
    assert!(err(root, &["lock"]).contains("client/Coil.toml"));
    assert!(!root.join("Coil.lock").exists());
}

#[test]
fn machine_readable_queries_preserve_edges_without_writing_the_project() {
    use serde_json::{Value, json};
    let dir = fixture();
    let root = dir.path();
    let command = |args: &[&str]| -> Value { serde_json::from_str(&ok(root, args)).unwrap() };
    let plan = command(&["lock", "--dry-run", "--json"]);
    assert_eq!(plan["version"], 1);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["changed"], true);
    assert!(!root.join("Coil.lock").exists() && !root.join(".coil").exists());
    let lock = command(&["--json", "lock"]);
    let tree = command(&["tree", "--json"]);
    assert_eq!(plan["programs"], lock["programs"]);
    assert_eq!(tree["programs"], lock["programs"]);
    assert_eq!(command(&["--json", "fetch", "--locked"])["changed"], false);
    assert_eq!(command(&["--json", "lock", "--locked"])["changed"], false);
    let why = command(&["why", "wire", "--json"]);
    let paths = &why["matches"][0]["paths"];
    for (index, parent) in ["client", "parser"].iter().enumerate() {
        assert_eq!(paths[index]["path"], json!(["demo", parent, "wire"]));
        assert_eq!(paths[index]["edge"]["request"], json!({"path":"../wire"}));
    }
    assert!(!why.to_string().contains(root.to_str().unwrap()));
    assert_eq!(
        command(&["clean", "--json", "--dry-run"])["paths"],
        json!([])
    );
    assert!(!root.join(".coil").exists());
}

#[test]
fn interrupting_a_lock_write_preserves_the_previous_file() {
    use std::os::unix::process::ExitStatusExt;
    let dir = fixture();
    let root = dir.path();
    ok(root, &["lock"]);
    let path = root.join("Coil.lock");
    let before = fs::read(&path).unwrap();
    let manifest = root.join("wire/Coil.toml");
    let old = fs::read_to_string(&manifest).unwrap();
    write(&manifest, old.replace("1.0.0", "1.1.0"));
    // Only the new lock needs a write. Linux interrupts that write at 256
    // bytes, independent of filesystem speed or how the process is scheduled.
    let status = std::process::Command::new("prlimit")
        .current_dir(root)
        .args(["--fsize=256:256", "--", env!("CARGO_BIN_EXE_coil"), "lock"])
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGXFSZ));
    assert_eq!(fs::read(path).unwrap(), before);
    write(manifest, old);
    ok(root, &["lock", "--locked"]);
}

#[test]
fn invalid_lock_identities_are_not_echoed_in_diagnostics() {
    let dir = fixture();
    let root = dir.path();
    let lock = include_str!("../examples/diamond/Coil.lock");
    let bad = "\"https://user:secret@example.invalid/repo\"";
    for text in [
        lock.replace("to = \"wire\"", &format!("to = {bad}")),
        lock.replace("root = \"demo\"", &format!("root = {bad}")),
        lock.replace("program.demo", &format!("program.{bad}")),
        lock.replace("crates.wire", &format!("crates.{bad}")),
    ] {
        write(root.join("Coil.lock"), &text);
        let message = err(root, &["lock"]);
        assert!(
            message.contains("Coil.lock") && !message.contains("secret"),
            "{message}"
        );
    }
}
