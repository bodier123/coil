mod support;
use std::{fs, os::unix::fs::symlink};
use support::*;

const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n";

#[test]
fn cleaning_ignores_manifests_and_preserves_foreign_files_and_offline_sources() {
    let project = fixture();
    let root = project.path();
    let other = tempfile::tempdir().unwrap();
    let outside = other.path().join("keep");
    write(&outside, "external");
    write(root.join("target/CACHEDIR.TAG"), TAG);
    write(root.join("target/debug/demo"), "cargo");
    write(root.join(".coil/owner"), "rattle-coil v1\n");
    write(root.join(".coil/sources/keep"), "source");
    write(root.join(".coil/archives/keep"), "archive");
    write(root.join(".coil/build/bin/demo"), "output");
    symlink(other.path(), root.join(".coil/build/toolchain")).unwrap();
    symlink(&outside, root.join(".coil/build/bin/link")).unwrap();
    fs::remove_dir_all(root.join("wire")).unwrap();
    write(root.join("Coil.lock"), "broken");
    assert_eq!(
        ok(root, &["clean", "--dry-run"]),
        "Would remove .coil/build\n"
    );
    assert!(root.join(".coil/build/toolchain").is_symlink());
    assert_eq!(
        fs::read(root.join(".coil/build/bin/demo")).unwrap(),
        b"output"
    );
    write(root.join("Coil.toml"), "invalid TOML");
    assert_eq!(ok(root, &["clean"]), "Removed .coil/build\n");
    assert_eq!(ok(root, &["clean"]), "Nothing to clean\n");
    assert!(!root.join(".coil/build").exists());
    assert_eq!(fs::read(outside).unwrap(), b"external");
    for (path, text) in [
        ("target/debug/demo", "cargo"),
        ("target/CACHEDIR.TAG", TAG),
        (".coil/sources/keep", "source"),
        (".coil/archives/keep", "archive"),
        ("Coil.lock", "broken"),
        ("Coil.toml", "invalid TOML"),
    ] {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), text);
    }
}

#[test]
fn missing_or_unowned_outputs_are_never_claimed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root.join("target/CACHEDIR.TAG"), TAG);
    assert_eq!(ok(root, &["clean"]), "Nothing to clean\n");
    assert!(!root.join(".coil").exists());
    write(root.join(".coil/CACHEDIR.TAG"), TAG);
    write(root.join(".coil/build/keep"), "unrelated");
    for args in [&["clean"][..], &["clean", "--dry-run"]] {
        assert!(err(root, args).contains("not a Coil-owned directory"));
        assert!(root.join(".coil/build/keep").exists());
    }
    assert!(root.join("target/CACHEDIR.TAG").exists());
    assert!(!root.join(".coil/owner").exists());
}

#[test]
fn refuses_redirected_ownership_and_output_directories() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = root.join(".coil");
    let other = tempfile::tempdir().unwrap();
    let outside = other.path();
    write(outside.join("owner"), "rattle-coil v1\n");
    write(outside.join("build/keep"), "external");
    symlink(outside, &store).unwrap();
    assert!(err(root, &["clean"]).contains("not a Coil-owned directory"));
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    symlink(outside.join("owner"), store.join("owner")).unwrap();
    assert!(err(root, &["clean"]).contains("not a Coil-owned directory"));
    fs::remove_file(store.join("owner")).unwrap();
    write(store.join("owner"), "rattle-coil v1\n");
    symlink(outside.join("build"), store.join("build")).unwrap();
    assert!(err(root, &["clean", "--dry-run"]).contains("symlink"));
    assert!(err(root, &["clean"]).contains("symlink"));
    assert!(store.join("build").is_symlink());
    assert_eq!(fs::read(outside.join("build/keep")).unwrap(), b"external");
}
