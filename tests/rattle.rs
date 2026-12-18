//! Opt in with a prepared checkout and Bazel repository cache.
//! cargo test --test rattle -- --ignored --test-threads=1
#[path = "support/git.rs"]
mod remotes;
mod support;

use std::{fs, path::Path, process::Output};

use remotes::{conflict, diamond};
use support::{coil, err, ok, write};

fn build(dir: &Path, args: &[&str]) -> Output {
    let output = coil(dir).args(args).output().unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "coil {args:?} exited with {}",
        output.status
    );
    output
}

#[test]
#[ignore = "requires a pinned Rattle checkout and Bazel's repository cache"]
fn analyze_git_program_offline() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    fs::rename(root.join("remotes"), root.join("unavailable")).unwrap();
    let output = build(root, &["build", "--analyze", "--locked", "--offline"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("no compilation or verification"));
    assert!(!root.join(".coil/build/bin/demo").exists());
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler and Bazel's repository cache"]
fn git_program_survives_conflicting_release() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    assert!(ok(root, &["tree"]).contains("(*)"));
    let why = ok(root, &["why", "wire"]);
    assert!(why.contains("client -> wire") && why.contains("parser -> wire"));
    let lock = fs::read(root.join("Coil.lock")).unwrap();
    fs::remove_dir_all(root.join(".coil")).unwrap();
    ok(root, &["fetch", "--locked"]);
    fs::rename(root.join("remotes"), root.join("unavailable")).unwrap();
    let output = build(root, &["build", "--locked", "--offline", "-j2"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Built verified executable"));
    let run = ["run", "--locked", "--offline", "-j2"];
    assert_eq!(build(root, &run).stdout, b"7 7\n");
    fs::rename(root.join("unavailable"), root.join("remotes")).unwrap();
    assert_eq!(ok(root, &["update", "client", "--dry-run"]), "No changes\n");
    conflict(root);
    for args in [
        &["update", "client", "--dry-run"][..],
        &["update", "client"],
    ] {
        let conflict = err(root, args);
        assert!(conflict.contains("client -> wire") && conflict.contains("parser -> wire"));
        assert_eq!(fs::read(root.join("Coil.lock")).unwrap(), lock);
    }
    assert_eq!(build(root, &run).stdout, b"7 7\n");
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler and Bazel's repository cache"]
fn proof_failure_and_test_failure_do_not_look_like_success() {
    let dir = support::fixture();
    let root = dir.path();
    ok(root, &["lock"]);
    let test = ["test", "--locked", "--offline", "-j2"];
    build(root, &test);
    let main = root.join("src/main.rt");
    let text = fs::read_to_string(&main).unwrap();
    write(
        &main,
        text.replace(
            "assert_eq!(client::send(), parser::read())",
            "assert_eq!(client::send(), 0)",
        ),
    );
    let output = coil(root).args(test).output().unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{diagnostic}");
    assert!(diagnostic.contains("round_trip"), "{diagnostic}");
    write(main, text);
    write(
        root.join("wire/src/lib.rt"),
        "pub fn version() -> u8 { missing() }",
    );
    let message = err(root, &["run", "--offline", "--locked", "-j2"]);
    assert!(
        message.contains("missing") && message.contains("wire"),
        "{message}"
    );
    write(
        root.join("wire/src/lib.rt"),
        "pub fn version() -> u8 ensures { result ≡ 0 } { 7 }",
    );
    let message = err(root, &["build", "--offline", "--locked", "-j2"]);
    assert!(
        message.contains("wire") && message.contains("goal"),
        "{message}"
    );
}
