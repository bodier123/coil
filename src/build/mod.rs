mod events;
mod inputs;
mod toolchain;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

use anyhow::{Context, Result, ensure};
use clap::Args;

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

pub fn execute(
    store: &Store<'_>,
    program: &Program,
    options: Options,
    guard: File,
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
    let mut inputs = Inputs::from([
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
    let (mut command, cache) = toolchain.command(&project)?;
    let events = tempfile::NamedTempFile::new_in(&build)?;
    command
        .arg(format!("--output_base={}", out.display()))
        .arg(if test { "test" } else { "build" })
        .args([
            "--incompatible_strict_action_env",
            "--sandbox_default_allow_network=false",
            "--lockfile_mode=error",
            "--run_validations",
            "--define=checked=off",
            "--color=no",
            "--noshow_loading_progress",
        ])
        .arg(format!(
            "--build_event_json_file={}",
            events.path().display()
        ));
    if let Some(cache) = cache {
        command.arg(format!("--disk_cache={}/coil-actions", cache.display()));
    }
    if let Some(jobs) = options.jobs {
        command.arg(format!("--jobs={jobs}"));
    }
    if store.offline {
        // Bazel 9.3.1's network profiler throws when it can't open a socket.
        command.args([
            "--repository_disable_download",
            "--noexperimental_collect_system_network_usage",
        ]);
    }
    if test {
        command.args(["--test_output=errors", "--nocache_test_results"]);
    }
    if analyze {
        command.arg("--nobuild");
    }
    if options.unproved {
        eprintln!("warning: --unproved skips verification; Rattle makes no safety guarantees");
    }
    let status = command
        .arg(&label)
        .status()
        .context("cannot launch Bazel")?;
    if !status.success() {
        return Ok(exit_code(status));
    }
    if analyze {
        eprintln!("Analyzed {label} (no compilation or verification)");
        return Ok(ExitCode::SUCCESS);
    }
    let files = events::outputs(events.path(), &label, test)?;
    ensure!(
        toolchain.compiler()? == inputs["Rattle compiler"],
        "Rattle compiler changed during the build"
    );
    let mode = if options.unproved {
        "unverified"
    } else {
        "verified"
    };
    if test {
        eprintln!("Passed {mode} tests for {root}");
        return Ok(ExitCode::SUCCESS);
    }
    let path = format!("crates/{root}/{root}");
    if kind == Kind::Lib {
        for ext in ["rti", "rtc"] {
            check_output(&project, &out, &files, &format!("{path}.{ext}"))?;
        }
        if !options.unproved {
            check_output(&project, &out, &files, &format!("{path}.typing"))?;
        }
        eprintln!("Built library {root} ({mode})");
        return Ok(ExitCode::SUCCESS);
    }

    let file = check_output(&project, &out, &files, &path)?;
    let bin = subdirectory(&build, "bin")?;
    // Workspace members can emit identically named Rattle crates.
    let executable = bin.join(&program.crates[root].package.name);
    let staged = tempfile::NamedTempFile::new_in(bin)?;
    fs::copy(&file, staged.path())?;
    ensure!(
        staged.as_file().metadata()?.len() > 0 && digest(staged.path())? == files[&path],
        "incomplete executable for {root}"
    );
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staged.persist(&executable)?;
    eprintln!("Built {mode} executable {}", executable.display());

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
