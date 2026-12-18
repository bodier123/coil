mod git;
mod graph;
mod lock;
mod manifest;
mod resolve;
mod store;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};

use crate::lock::Lock;
use crate::resolve::Resolver;
use crate::store::Store;

#[derive(Parser)]
#[command(name = "coil", version, about)]
struct Cli {
    /// Directory containing Coil.toml
    #[arg(short = 'C', value_name = "DIR", global = true, default_value = ".")]
    directory: PathBuf,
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
    Fetch(Mode),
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
    /// Show dependencies from Coil.lock
    Tree,
    /// Explain why a package is present
    Why { name: String },
}

fn current(root: &Path, previous: Option<&Lock>) -> Result<()> {
    previous
        .context("Coil.lock is missing; run 'coil lock' first")?
        .check_local(root)
}

fn execute(cli: Cli) -> Result<()> {
    let root = cli
        .directory
        .canonicalize()
        .with_context(|| format!("cannot open {}", cli.directory.display()))?;
    ensure!(root.is_dir(), "{} is not a directory", root.display());

    if matches!(
        cli.command,
        Command::Tree
            | Command::Why { .. }
            | Command::Lock {
                mode: Mode { locked: true, .. },
                ..
            }
    ) {
        let lock = Lock::read(&root)?.context("Coil.lock is missing; run 'coil lock' first")?;
        lock.check_local(&root)?;
        for program in lock.programs.values() {
            match &cli.command {
                Command::Tree => print!("{}", program.tree()),
                Command::Why { name } => print!("{}", program.why(name)?),
                _ => eprintln!("Coil.lock is up to date"),
            }
        }
        return Ok(());
    }

    let (mode, dry_run, update) = match cli.command {
        Command::Lock { mode, dry_run } => (mode, dry_run, None),
        Command::Fetch(mode) => (mode, false, None),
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
        _ => unreachable!(),
    };
    // Lock the stable directory inode. Replacing Coil.lock changes its inode.
    let guard = File::open(&root)?;
    if !dry_run {
        guard.lock().context("cannot lock the project directory")?;
    }
    let previous = Lock::read(&root)?;
    if mode.locked || update.is_some() {
        current(&root, previous.as_ref())?;
    }
    let mut store = Store::new(&root, mode.offline);
    let plan = Resolver::new(
        &mut store,
        previous.as_ref(),
        mode.locked,
        update.as_deref(),
    )?
    .resolve()?;
    let changed = previous.as_ref() != Some(&plan);
    ensure!(
        !mode.locked || !changed,
        "Coil.lock disagrees with the pinned manifests"
    );
    if !dry_run {
        plan.check_local(&root)?;
        store.publish()?;
        if changed {
            plan.write(&root).context("cannot write Coil.lock")?;
        }
    }
    if let Some(name) = update {
        print!("{}", plan.changes(previous.as_ref().unwrap(), &name));
    } else if dry_run {
        for program in plan.programs.values() {
            print!("{}", program.tree());
        }
    } else if changed {
        let count: usize = plan.programs.values().map(|p| p.crates.len()).sum();
        eprintln!("Locked {count} packages");
    } else {
        eprintln!("Coil.lock is up to date");
    }
    Ok(())
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
