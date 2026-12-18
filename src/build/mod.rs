mod events;
mod inputs;
mod toolchain;
mod trace;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::fd::AsFd;
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::json;

use crate::graph::Program;
use crate::manifest::{Kind, directory};
use crate::store::{Store, owned};
use inputs::Inputs;
use toolchain::{Toolchain, digest};

#[derive(Default)]
pub enum Task {
    #[default]
    Build,
    Analyze,
    Run(Vec<OsString>),
    Test,
}

#[derive(Args, Default)]
pub struct Options {
    /// Workspace package to build, run or test
    #[arg(short = 'p', long, value_name = "NAME")]
    pub package: Option<String>,
    /// Optimize the executable at O3
    #[arg(long)]
    pub release: bool,
    /// Explicitly skip Rattle proofs. The executable has no safety guarantees
    #[arg(long)]
    pub unproved: bool,
    /// Show which inputs changed since this target last succeeded
    #[arg(long)]
    explain: bool,
    /// Limit concurrent Bazel jobs
    #[arg(short = 'j', long, value_parser = clap::value_parser!(u32).range(1..))]
    jobs: Option<u32>,
    #[arg(skip)]
    pub task: Task,
}

impl Options {
    pub fn validate(&self, kind: Kind) -> Result<()> {
        if kind == Kind::Lib {
            ensure!(
                !matches!(self.task, Task::Run(_)),
                "cannot run a library; select a binary"
            );
            ensure!(
                !self.release || matches!(self.task, Task::Test),
                "--release requires a binary or test"
            );
        }
        Ok(())
    }
}

fn exit_code(status: ExitStatus) -> ExitCode {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    ExitCode::from(code as u8)
}

fn subdirectory(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    if !path.try_exists()? {
        fs::create_dir(&path)?;
    }
    directory(root, name)
}

fn check_output(
    project: &Path,
    out: &Path,
    files: &BTreeMap<String, String>,
    path: &str,
) -> Result<PathBuf> {
    let expected = files
        .get(path)
        .with_context(|| format!("Bazel did not produce {path}"))?;
    let file = project
        .join("bazel-bin")
        .join(path)
        .canonicalize()
        .with_context(|| format!("missing build output {path}"))?;
    ensure!(
        file.starts_with(out) && file.is_file(),
        "unexpected Bazel output path for {path}"
    );
    ensure!(
        digest(&file)? == *expected,
        "Bazel output {path} does not match this build"
    );
    Ok(file)
}

fn invoke(
    toolchain: &Toolchain,
    project: &Path,
    out: &Path,
    events: &Path,
    label: &str,
    options: &Options,
    offline: bool,
) -> Result<ExitStatus> {
    let (mut command, cache) = toolchain.command(project)?;
    command
        .arg(format!("--output_base={}", out.display()))
        .arg(if matches!(options.task, Task::Test) {
            "test"
        } else {
            "build"
        })
        .args([
            "--incompatible_strict_action_env",
            "--sandbox_default_allow_network=false",
            "--lockfile_mode=error",
            "--run_validations",
            // Build the proofs locally instead of importing release proofs.
            "--define=checked=off",
            "--color=no",
            "--noshow_loading_progress",
        ])
        .arg(format!("--build_event_json_file={}", events.display()));
    if let Some(cache) = cache {
        command.arg(format!("--disk_cache={}/coil-actions", cache.display()));
    }
    if let Some(jobs) = options.jobs {
        command.arg(format!("--jobs={jobs}"));
    }
    if offline {
        // Bazel 9.3.1's network profiler throws when it can't open a socket.
        command.args([
            "--repository_disable_download",
            "--noexperimental_collect_system_network_usage",
            // Module registry lookups use a separate downloader. A missing
            // cache entry cannot become available by retrying in offline mode.
            "--http_connector_attempts=1",
            "--experimental_repository_downloader_retries=0",
        ]);
    }
    if matches!(options.task, Task::Test) {
        command.args(["--test_output=errors", "--nocache_test_results"]);
    }
    if matches!(options.task, Task::Analyze) {
        command.arg("--nobuild");
    }
    if options.unproved {
        eprintln!("warning: --unproved skips verification; Rattle makes no safety guarantees");
    }
    // Keep diagnostics, including Bazel's test logs, out of program and JSON output.
    command
        .stdout(Stdio::from(std::io::stderr().as_fd().try_clone_to_owned()?))
        .arg(label)
        .status()
        .context("cannot launch Bazel")
}

pub fn execute(
    store: &Store<'_>,
    program: &Program,
    options: Options,
    guard: File,
    machine: bool,
) -> Result<ExitCode> {
    let toolchain = Toolchain::find(store.root)?;
    let root = &program.root;
    let kind = program.crates[root].package.kind;
    let test = matches!(options.task, Task::Test);
    let analyze = matches!(options.task, Task::Analyze);
    let target = if test {
        format!("{root}_test")
    } else {
        root.to_owned()
    };
    let label = format!("//crates/{root}:{target}");
    let package = &program.crates[root].package.name;
    let mode = if options.unproved {
        "unverified"
    } else {
        "verified"
    };
    let profile = if options.release { "release" } else { "dev" };
    let mut inputs = Inputs::from([
        ("profile".into(), profile.into()),
        ("verification".into(), mode.into()),
        ("Rattle revision".into(), toolchain.revision.clone()),
        ("Bazel".into(), toolchain.bazel_version.clone()),
    ]);
    if !analyze {
        inputs.insert("Rattle compiler".into(), toolchain.compiler()?);
    }
    let base = owned(store.root, true)?.unwrap();
    let build = subdirectory(&base, "build")?;
    let out = subdirectory(&build, "out")?;
    let project = inputs::generate(
        &build,
        &toolchain.module,
        program,
        store,
        &options,
        &mut inputs,
    )?;
    let trace = trace::Trace::new(&build, package, &options)?;
    if options.explain {
        trace.explain(&inputs);
    }
    let events = tempfile::NamedTempFile::new_in(&build)?;
    let status = invoke(
        &toolchain,
        &project,
        &out,
        events.path(),
        &label,
        &options,
        store.offline,
    )?;
    if !status.success() {
        if store.offline && status.code() == Some(32) {
            eprintln!(
                "Offline Bazel needs a populated repository cache. Run 'coil build --analyze' for this package with network access first."
            );
        }
        return Ok(exit_code(status));
    }
    let completed = |action: &str, executable: Option<&Path>, summary: String| -> Result<()> {
        trace.record(&inputs)?;
        if machine {
            crate::report::json(json!({
                "action": action,
                "package": package,
                "crate": root,
                "profile": profile,
                "verification": (!analyze).then_some(mode),
                "executable": executable,
                "target": label,
                "rattle": toolchain.revision,
                "bazel": toolchain.bazel_version,
            }))?;
        } else {
            eprintln!("{summary}");
        }
        Ok(())
    };
    if analyze {
        completed(
            "analyze",
            None,
            format!("Analyzed {label} (no compilation or verification)"),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let files = events::outputs(events.path(), &label, test)?;
    ensure!(
        toolchain.compiler()? == inputs["Rattle compiler"],
        "Rattle compiler changed during the build"
    );
    if test {
        completed("test", None, format!("Passed {mode} tests for {root}"))?;
        return Ok(ExitCode::SUCCESS);
    }
    let path = format!("crates/{root}/{root}");
    if kind == Kind::Lib {
        for ext in ["rti", "rtc", "rtb", "rtg", "rto"] {
            check_output(&project, &out, &files, &format!("{path}.{ext}"))?;
        }
        if !options.unproved {
            for ext in ["typing", "tests.theorem"] {
                check_output(&project, &out, &files, &format!("{path}.{ext}"))?;
            }
        }
        completed("library", None, format!("Built library {root} ({mode})"))?;
        return Ok(ExitCode::SUCCESS);
    }

    let file = check_output(&project, &out, &files, &path)?;
    let profile_dir = subdirectory(&build, profile)?;
    let bin = subdirectory(&profile_dir, mode)?;
    // Workspace members can emit identically named Rattle crates.
    let executable = bin.join(package);
    let staged = tempfile::NamedTempFile::new_in(bin)?;
    fs::copy(&file, staged.path())?;
    ensure!(
        staged.as_file().metadata()?.len() > 0 && digest(staged.path())? == files[&path],
        "incomplete executable for {root}"
    );
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staged.as_file().sync_all()?;
    staged.persist(&executable)?;
    completed(
        "binary",
        Some(&executable),
        format!("Built {mode} executable {}", executable.display()),
    )?;

    if let Task::Run(args) = options.task {
        // Keep the project lock until exec has opened this exact inode. Later
        // builds can replace the path while the running process keeps its copy.
        let mut child = Command::new(executable)
            .args(args)
            .current_dir(store.root)
            .spawn()
            .context("could not launch Rattle executable")?;
        drop(guard);
        return Ok(exit_code(child.wait()?));
    }
    Ok(ExitCode::SUCCESS)
}

#[test]
fn rejects_missing_modified_or_redirected_artifacts() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    symlink(&out, root.path().join("bazel-bin")).unwrap();
    let file = out.join("demo");
    fs::write(&file, b"complete").unwrap();
    let files = BTreeMap::from([("demo".into(), digest(&file).unwrap())]);
    let check = || check_output(root.path(), &out, &files, "demo");
    assert_eq!(check().unwrap(), file);
    fs::write(&file, b"partial").unwrap();
    assert!(check().is_err());
    fs::remove_file(&file).unwrap();
    assert!(check().is_err());
    let outside = root.path().join("elsewhere");
    fs::write(&outside, b"complete").unwrap();
    symlink(outside, file).unwrap();
    assert!(check().is_err());
}
