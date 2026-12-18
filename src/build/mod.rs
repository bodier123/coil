mod cache;
mod inputs;
mod plan;
mod toolchain;
mod trace;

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
use crate::manifest::{Kind, Project, directory};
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
    /// Limit the number of Rattle compiler threads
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
    if let Err(err) = fs::create_dir(&path)
        && err.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(err.into());
    }
    directory(root, name)
}

fn diagnostics() -> Result<Stdio> {
    Ok(Stdio::from(std::io::stderr().as_fd().try_clone_to_owned()?))
}

fn publish(
    build: &Path,
    profile: &str,
    mode: &str,
    package: &str,
    file: &Path,
    expected: &str,
) -> Result<PathBuf> {
    let bin = subdirectory(&subdirectory(build, profile)?, mode)?;
    // Workspace members can emit identically named Rattle crates.
    let executable = bin.join(package);
    let staged = tempfile::NamedTempFile::new_in(bin)?;
    fs::copy(file, staged.path())?;
    ensure!(
        staged.as_file().metadata()?.len() > 0 && digest(staged.path())? == expected,
        "incomplete executable for {package}"
    );
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staged.as_file().sync_all()?;
    staged.persist(&executable)?;
    Ok(executable)
}

pub fn execute(
    store: &Store<'_>,
    project: &Project,
    program: &Program,
    options: Options,
    guard: File,
    machine: bool,
) -> Result<ExitCode> {
    let toolchain = Toolchain::find(project)?;
    let root = &program.root;
    let package = &program.crates[root].package.name;
    let analyze = matches!(options.task, Task::Analyze);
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
    ]);
    let compiler = if analyze {
        None
    } else {
        Some(toolchain.compiler()?)
    };
    let cache = if analyze {
        None
    } else {
        Some(cache::Cache::open(store.root)?)
    };
    let stage = match &cache {
        None => tempfile::tempdir()?,
        Some(cache) => tempfile::tempdir_in(&cache.root)?,
    };
    let work = stage.path();
    if let Some(compiler) = compiler {
        // A concurrently rebuilt toolchain must not change the compiler
        // between the hash and any of the commands it identifies.
        fs::copy(compiler, work.join("rattle"))?;
        inputs.insert("Rattle compiler".into(), digest(&work.join("rattle"))?);
    }
    let units = inputs::stage(work, &toolchain, program, store, &options, &mut inputs)?;
    let plan = plan::Plan::new(&units, &options);
    let base = owned(store.root, true)?.unwrap();
    let build = subdirectory(&base, "build")?;
    let trace = trace::Trace::new(&build, package, &options)?;
    if options.explain {
        trace.explain(&inputs);
    }
    let completed =
        |action: &str, executable: Option<&Path>, summary: String, reused: usize| -> Result<()> {
            trace.record(&inputs)?;
            if machine {
                let actions =
                    analyze.then(|| {
                        plan.actions.iter().map(|a|json!({
                "step":a.step,"crate":a.name,"inputs":a.inputs,"outputs":a.outputs
            })).collect::<Vec<_>>()
                    });
                crate::report::json(json!({
                    "action":action,"package":package,"crate":root,"profile":profile,
                    "verification":(!analyze).then_some(mode),"executable":executable,
                    "rattle":toolchain.revision,"steps":plan.actions.len(),
                    "reused":reused,"plan":actions
                }))?;
            } else {
                eprintln!("{summary}");
            }
            Ok(())
        };
    let Some(cache) = cache else {
        completed(
            "analyze",
            None,
            format!(
                "Planned {} Rattle steps for {root} (no compilation or verification)",
                plan.actions.len()
            ),
            0,
        )?;
        return Ok(ExitCode::SUCCESS);
    };
    if options.unproved {
        eprintln!("warning: --unproved skips verification; Rattle makes no safety guarantees");
    }
    let jobs = options.jobs.map(|n| n as usize).unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
    });
    let (outputs, reused) = match cache.build(work, &plan, &inputs, jobs, options.explain)? {
        cache::Outcome::Failed(status) => return Ok(exit_code(status)),
        cache::Outcome::Built { outputs, reused } => (outputs, reused),
    };
    if let Some(list) = &plan.test_list {
        let status = Command::new("bash")
            .current_dir(work)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("harness/run_tests.sh")
            .args(&plan.executables)
            .arg(list)
            .stdout(diagnostics()?)
            .status()
            .context("cannot launch the Rattle test runner")?;
        if !status.success() {
            return Ok(exit_code(status));
        }
        completed(
            "test",
            None,
            format!("Passed {mode} tests for {root}"),
            reused,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if plan.executables.is_empty() {
        completed(
            "library",
            None,
            format!("Built library {root} ({mode})"),
            reused,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let path = &plan.executables[0];
    let executable = publish(
        &build,
        profile,
        mode,
        package,
        &work.join(path),
        &outputs[path],
    )?;
    drop(stage);
    completed(
        "binary",
        Some(&executable),
        format!("Built {mode} executable {}", executable.display()),
        reused,
    )?;
    if let Task::Run(args) = options.task {
        // Keep the lock until exec opens this inode. Later invocations can
        // replace the path while the running process keeps its copy.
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
