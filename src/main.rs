mod build;
mod git;
mod graph;
mod lock;
mod manifest;
mod offline;
mod registry;
mod report;
mod resolve;
mod store;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use serde_json::json;

use crate::build::{Options, Task};
use crate::lock::Lock;
use crate::manifest::Project;
use crate::resolve::Resolver;
use crate::store::Store;

#[derive(Parser)]
#[command(name = "coil", version, about)]
struct Cli {
    /// Directory containing Coil.toml
    #[arg(short = 'C', value_name = "DIR", global = true, default_value = ".")]
    directory: PathBuf,
    /// Emit JSON for tree, why, lock, update, fetch or clean
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Default)]
struct Mode {
    /// Require a current Coil.lock and use only its pins
    #[arg(long)]
    locked: bool,
    /// Use only local sources and previously cached dependencies
    #[arg(long)]
    offline: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Resolve dependencies and write Coil.lock
    Lock {
        #[command(flatten)]
        mode: Mode,
        /// Show the proposed graph without writing anything
        #[arg(long, conflicts_with = "locked")]
        dry_run: bool,
    },
    /// Populate the source cache
    Fetch {
        #[command(flatten)]
        mode: Mode,
        /// Fetch only one locked workspace member and its dependencies
        #[arg(short = 'p', long, value_name = "NAME", requires = "locked")]
        package: Option<String>,
    },
    /// Refresh a dependency while keeping unrelated pins
    Update {
        name: String,
        /// Show changes without writing a lock or cache
        #[arg(long)]
        dry_run: bool,
        /// Use only local sources and previously cached dependencies
        #[arg(long)]
        offline: bool,
    },
    /// Compile a binary or library with upstream Rattle
    Build {
        #[command(flatten)]
        mode: Mode,
        #[command(flatten)]
        options: Options,
        /// Ask Bazel to analyze the target without compiling
        #[arg(long)]
        analyze: bool,
    },
    /// Compile and launch a binary
    Run {
        #[command(flatten)]
        mode: Mode,
        #[command(flatten)]
        options: Options,
        /// Arguments after -- go to the program
        #[arg(last = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Run this crate's #[test] functions through Rattle's harness
    Test {
        #[command(flatten)]
        mode: Mode,
        #[command(flatten)]
        options: Options,
    },
    /// Remove generated build outputs and keep fetched sources
    Clean {
        /// Show what would be removed
        #[arg(long)]
        dry_run: bool,
    },
    /// Show dependencies from Coil.lock
    Tree {
        /// Limit the graph to one workspace member
        #[arg(short = 'p', long, value_name = "NAME")]
        package: Option<String>,
    },
    /// Explain why a package is present
    Why {
        name: String,
        /// Limit the graph to one workspace member
        #[arg(short = 'p', long, value_name = "NAME")]
        package: Option<String>,
    },
}

fn checked_lock(root: &Path) -> Result<(Lock, Project)> {
    let lock = Lock::read(root)?.context("Coil.lock is missing; run 'coil lock' first")?;
    let project = Project::read(root)?;
    lock.check_local(root, &project)?;
    Ok((lock, project))
}

fn query(root: &Path, package: Option<&str>, why: Option<&str>, machine: bool) -> Result<ExitCode> {
    let (lock, project) = checked_lock(root)?;
    if package.is_some() {
        project.select(package)?;
    }
    report::query(&lock, package, why, machine)?;
    Ok(ExitCode::SUCCESS)
}

fn project_guard(root: &Path, dry_run: bool) -> Result<File> {
    // Lock the stable directory inode. Replacing Coil.lock changes its inode.
    let guard = File::open(root)?;
    if !dry_run {
        guard.lock().context("cannot lock the project directory")?;
    }
    Ok(guard)
}

fn execute(cli: Cli) -> Result<ExitCode> {
    let root = cli
        .directory
        .canonicalize()
        .with_context(|| format!("cannot open {}", cli.directory.display()))?;
    ensure!(root.is_dir(), "{} is not a directory", root.display());

    ensure!(
        !cli.json
            || !matches!(
                cli.command,
                Command::Build { .. } | Command::Test { .. } | Command::Run { .. }
            ),
        "--json is supported by tree, why, lock, update, fetch and clean"
    );
    let mut build = None;
    let mut fetch = None;
    let (mode, dry_run, update) = match cli.command {
        Command::Build {
            mode,
            mut options,
            analyze,
        } => {
            if analyze {
                options.task = Task::Analyze;
            }
            build = Some(options);
            (mode, false, None)
        }
        Command::Run {
            mode,
            mut options,
            args,
        } => {
            options.task = Task::Run(args);
            build = Some(options);
            (mode, false, None)
        }
        Command::Test { mode, mut options } => {
            options.task = Task::Test;
            build = Some(options);
            (mode, false, None)
        }
        Command::Lock { mode, .. } if mode.locked => {
            let (lock, _) = checked_lock(&root)?;
            if cli.json {
                report::json(json!({
                    "programs": lock.programs, "changed": false, "dry_run": false, "rejected": {}
                }))?;
            } else {
                eprintln!("Coil.lock is up to date");
            }
            return Ok(ExitCode::SUCCESS);
        }
        Command::Lock { mode, dry_run } => (mode, dry_run, None),
        Command::Fetch { mode, package } => {
            fetch = package;
            (mode, false, None)
        }
        Command::Update {
            name,
            dry_run,
            offline,
        } => (
            Mode {
                offline,
                locked: false,
            },
            dry_run,
            Some(name),
        ),
        Command::Tree { package } => return query(&root, package.as_deref(), None, cli.json),
        Command::Why { name, package } => {
            return query(&root, package.as_deref(), Some(&name), cli.json);
        }
        Command::Clean { dry_run } => {
            let _guard = project_guard(&root, dry_run)?;
            let clean = store::clean(&root, dry_run)?;
            if cli.json {
                let paths: Vec<_> = clean.then_some(".coil/build").into_iter().collect();
                report::json(json!({ "dry_run": dry_run, "paths": paths }))?;
            } else if clean {
                let action = if dry_run { "Would remove" } else { "Removed" };
                println!("{action} .coil/build");
            } else {
                println!("Nothing to clean");
            }
            return Ok(ExitCode::SUCCESS);
        }
    };
    let guard = project_guard(&root, dry_run)?;
    let previous = Lock::read(&root)?;
    let project = Project::read(&root)?;
    if mode.locked || update.is_some() {
        previous
            .as_ref()
            .context("Coil.lock is missing; run 'coil lock' first")?
            .check_local(&root, &project)?;
    }
    let selected = if let Some(options) = &build {
        let package = &project.select(options.package.as_deref())?.manifest.package;
        options.validate(package.kind)?;
        Some(package.name.as_str())
    } else {
        if fetch.is_some() {
            project.select(fetch.as_deref())?;
        }
        fetch.as_deref()
    };
    if mode.offline {
        offline::enforce()?;
    }
    let mut store = Store::new(&root, mode.offline);
    let resolve::Resolution {
        lock: plan,
        rejected,
    } = Resolver::new(
        &mut store,
        previous.as_ref(),
        mode.locked,
        update.as_deref(),
    )?
    .resolve(&project, selected)?;
    let changed = previous.as_ref() != Some(&plan);
    ensure!(
        !mode.locked || !changed,
        "Coil.lock disagrees with the pinned manifests"
    );
    if !dry_run {
        plan.check_local(&root, &Project::read(&root)?)?;
        let contents = changed.then(|| plan.encode()).transpose()?;
        store.publish(&plan)?;
        if let Some(contents) = contents {
            Lock::write(&root, &contents).context("cannot write Coil.lock")?;
        }
    }
    if !cli.json {
        for (member, reason) in &rejected {
            eprintln!("Skipped a candidate for {member} because {reason}");
        }
    }
    if let Some(options) = build {
        let program = &plan.programs[selected.unwrap()];
        return build::execute(&store, program, options, guard);
    }
    if let Some(name) = update {
        report::update(
            previous.as_ref().unwrap(),
            &plan,
            &name,
            &rejected,
            dry_run,
            cli.json,
        )?;
    } else if cli.json {
        let programs = plan
            .programs
            .iter()
            .filter(|(name, _)| selected.is_none_or(|member| member == *name))
            .collect::<std::collections::BTreeMap<_, _>>();
        report::json(json!({
            "programs": programs, "dry_run": dry_run, "changed": changed, "rejected": rejected
        }))?;
    } else if dry_run {
        report::query(&plan, None, None, false)?;
    } else if changed {
        let count: usize = plan.programs.values().map(|p| p.crates.len()).sum();
        eprintln!("Locked {count} packages");
    } else {
        eprintln!("Coil.lock is up to date");
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
