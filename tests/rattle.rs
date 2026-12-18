//! Opt in with a prepared checkout.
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
#[ignore = "requires a pinned Rattle checkout"]
fn analyze_git_program_offline() {
    let project = diamond();
    let root = project.path();
    ok(root, &["lock"]);
    fs::rename(root.join("remotes"), root.join("unavailable")).unwrap();
    let output = build(root, &["build", "--analyze", "--locked", "--offline"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("no compilation or verification"));
    assert!(!root.join(".coil/build/dev/verified/demo").exists());
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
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
    // A cached build still has to repair the published copy.
    let published = root.join(".coil/build/dev/verified/demo");
    let bytes = fs::read(&published).unwrap();
    write(&published, b"truncated");
    let run = ["run", "--locked", "--offline", "-j2"];
    assert_eq!(build(root, &run).stdout, b"7 7\n");
    assert_eq!(fs::read(&published).unwrap(), bytes);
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
#[ignore = "requires the bootstrapped Rattle compiler"]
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
    assert_eq!(output.status.code(), Some(1), "{diagnostic}");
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

#[test]
#[ignore = "requires a pinned Rattle checkout"]
fn explains_analysis_changes_without_a_build_cache() {
    let dir = support::fixture();
    let root = dir.path();
    ok(root, &["lock"]);
    let opts = [
        "build",
        "--analyze",
        "--locked",
        "--offline",
        "--explain",
        "--json",
        "-j2",
    ];
    let cache = tempfile::tempdir().unwrap();
    let record = root.join(".coil/build/traces/demo.analysis.json");
    let first = coil(root)
        .args(opts)
        .env("COIL_HOME", cache.path())
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
    let report: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(report["action"], "analyze");
    assert!(report["verification"].is_null() && report["executable"].is_null());
    assert!(record.exists());
    let planned = report["plan"].as_array().unwrap();
    let steps = |step: &str| planned.iter().filter(|a| a["step"] == step).count();
    assert_eq!(steps("logic"), 1);
    assert_eq!(steps("verdict"), 1);
    assert_eq!(steps("link"), 0);
    assert_eq!(steps("typing"), 10);
    assert_eq!(steps("theorem"), 22);
    let client = planned
        .iter()
        .find(|a| a["step"] == "contracts" && a["crate"] == "client")
        .unwrap();
    let reads = client["inputs"].as_array().unwrap();
    assert!(reads.iter().any(|name| name == "out/wire.contracts"));
    assert!(!reads.iter().any(|name| name == "out/parser.contracts"));
    let bytes = fs::read(&record).unwrap();
    fs::remove_file(root.join("wire/src/lib.rt")).unwrap();
    assert!(err(root, &opts).contains("src/lib.rt"));
    assert_eq!(bytes, fs::read(&record).unwrap());
    write(root.join("wire/src/lib.rt"), "pub fn version() -> u8 { 8 }");
    let changed = build(root, &opts);
    let message = String::from_utf8_lossy(&changed.stderr);
    assert!(
        message.contains("Changed input: wire/src") && !message.contains("Changed input: demo/src"),
        "{message}"
    );
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
fn concurrent_runs_execute_their_own_snapshots() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;
    let dir = support::fixture();
    let root = dir.path();
    ok(root, &["lock"]);
    let run = ["run", "--locked", "--offline", "--explain", "-j2"];
    let mut first = coil(root)
        .args(run)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(first.stderr.take().unwrap());
    let mut diagnostic = String::new();
    // --explain runs after staging and before invoking Rattle.
    while !diagnostic.contains("No previous successful") {
        assert!(log.read_line(&mut diagnostic).unwrap() > 0, "{diagnostic}");
    }
    assert!(matches!(
        fs::File::open(root).unwrap().try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    write(root.join("wire/src/lib.rt"), "pub fn version() -> u8 { 8 }");
    let second = coil(root)
        .args(run)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    log.read_to_string(&mut diagnostic).unwrap();
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    assert!(first.status.success(), "{diagnostic}");
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(first.stdout, b"7 7\n");
    assert_eq!(second.stdout, b"8 8\n");
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
fn library_and_binary_modes_produce_distinct_outputs() {
    let dir = support::fixture();
    let root = dir.path();
    let library = root.join("wire");
    ok(&library, &["lock"]);
    let opts = [
        "build",
        "--locked",
        "--offline",
        "--json",
        "--explain",
        "-j2",
    ];
    let lib = build(&library, &opts);
    let report: serde_json::Value = serde_json::from_slice(&lib.stdout).unwrap();
    assert_eq!(report["action"], "library");
    assert_eq!(report["verification"], "verified");
    assert!(report["executable"].is_null());
    ok(root, &["lock"]);
    let mut flags = opts.to_vec();
    for (profile, mode, extra) in [
        ("dev", "verified", None),
        ("release", "verified", Some("--release")),
        ("release", "unverified", Some("--unproved")),
    ] {
        flags.extend(extra);
        let result = build(root, &flags);
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let artifact = root
            .join(".coil/build")
            .join(profile)
            .join(mode)
            .join("demo");
        assert_eq!(report["profile"], profile);
        assert_eq!(report["verification"], mode);
        assert_eq!(report["executable"], artifact.to_str().unwrap());
        assert!(artifact.is_file());
        if mode == "unverified" {
            assert!(
                diagnostic.contains("Changed input: verification")
                    && diagnostic.contains("no safety guarantees")
            );
        } else if profile == "release" {
            assert!(diagnostic.contains("Changed input: profile"));
        }
    }
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
fn library_tests_route_io_panics_and_ignored_cases() {
    let dir = support::fixture();
    let root = dir.path().join("wire");
    write(
        root.join("src/lib.rt"),
        r#"
#[test]
fn plain() {}

#[test]
#[should_panic]
fn expected_panic() {
    assert!(false);
}

#[test]
#[ignore]
fn skipped() {
    assert!(false);
}

#[test]
fn with_io()
    requires io { [] ≡ io.old }
    always io { ⊤ }
{}
"#,
    );
    ok(&root, &["lock"]);
    let args = ["test", "--offline", "--locked", "--json", "-j2"];
    for replay in [false, true] {
        let output = build(&root, &args);
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["action"], "test");
        if replay {
            assert_eq!(report["reused"], report["steps"]);
        }
        // Only compiler outputs are reusable. Execute the tests on both runs.
        let log = String::from_utf8_lossy(&output.stderr);
        for part in [
            "expected_panic",
            "ignored",
            "skipped",
            "with_io",
            "3 passed, 0 failed",
        ] {
            assert!(log.contains(part), "{log}");
        }
    }
}

#[test]
#[ignore = "requires the bootstrapped Rattle compiler"]
fn rust_dialect_program_gets_arguments_and_controls_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root.join("Coil.toml"),
        "[package]\nname='echo-args'\nversion='0.1.0'\nkind='bin'\n",
    );
    write(
        root.join("src/main.rs"),
        r#"
fn main() -> u8 {
    for arg in std::env::args().skip(1) {
        println!("{}", arg);
    }
    17
}
"#,
    );
    ok(root, &["lock"]);
    let output = coil(root)
        .args([
            "run",
            "--locked",
            "--offline",
            "--unproved",
            "-j2",
            "--",
            "--json",
            "two words",
        ])
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(17), "{diagnostic}");
    assert_eq!(output.stdout, b"--json\ntwo words\n");
    assert!(diagnostic.contains("no safety guarantees"));
}
