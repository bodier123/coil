mod graph;
mod lock;
mod manifest;
mod resolve;

use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};

use crate::lock::Lock;

#[derive(Parser)]
#[command(name = "coil", version, about)]
struct Cli {
    /// Directory containing Coil.toml
    #[arg(short = 'C', value_name = "DIR", global = true, default_value = ".")]
    directory: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Resolve dependencies and write Coil.lock
    Lock {
        /// Check that Coil.lock exists and is current
        #[arg(long, conflicts_with = "dry_run")]
        locked: bool,
        /// Show the proposed graph without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Show dependencies from Coil.lock
    Tree,
    /// Explain why a package is present
    Why { name: String },
}

fn execute(cli: Cli) -> Result<()> {
    let root = cli
        .directory
        .canonicalize()
        .with_context(|| format!("cannot open {}", cli.directory.display()))?;
    ensure!(root.is_dir(), "{} is not a directory", root.display());

    // Lock the stable directory inode. Replacing Coil.lock changes its inode.
    let guard = File::open(&root)?;
    let write = matches!(
        cli.command,
        Command::Lock {
            locked: false,
            dry_run: false
        }
    );
    if write {
        guard.lock().context("cannot lock the project directory")?;
    }
    let previous = Lock::read(&root)?;
    if !write && !matches!(cli.command, Command::Lock { dry_run: true, .. }) {
        ensure!(
            previous.is_some(),
            "Coil.lock is missing; run 'coil lock' first"
        );
    }
    let plan = Lock::single(resolve::resolve(&root)?);
    let changed = previous.as_ref() != Some(&plan);
    if write && changed {
        plan.write(&root).context("cannot write Coil.lock")?;
    }
    let program = plan.programs.values().next().unwrap();
    match cli.command {
        Command::Lock { dry_run: true, .. } => print!("{}", program.tree()),
        Command::Lock { locked: false, .. } if changed => {
            eprintln!("Locked {} packages", program.crates.len());
        }
        _ => {
            ensure!(
                !changed,
                "Coil.lock is stale; run 'coil lock' to refresh it"
            );
            match cli.command {
                Command::Tree => print!("{}", program.tree()),
                Command::Why { name } => print!("{}", program.why(&name)?),
                _ => eprintln!("Coil.lock is up to date"),
            }
        }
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
