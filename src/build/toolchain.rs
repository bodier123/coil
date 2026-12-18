use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::manifest::{Manifest, read_file};

pub const REVISION: &str = "3237c1496bb7566637d2bacf51c67d8c984d4e56";

pub fn digest(file: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut reader = File::open(file).with_context(|| format!("cannot open {}", file.display()))?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

pub struct Toolchain {
    pub module: PathBuf,
    pub revision: String,
    pub bazel_version: String,
    bazel: OsString,
}

impl Toolchain {
    pub fn find(project: &Path) -> Result<Self> {
        let path = env::var_os("COIL_RATTLE")
            .context("set COIL_RATTLE to a prepared checkout of anthropics/rattle")?;
        let checkout = PathBuf::from(path)
            .canonicalize()
            .context("cannot open COIL_RATTLE")?;
        let module = checkout.join("rattle");
        let pin = Manifest::read(project)?
            .toolchain
            .map(|t| t.rattle)
            .unwrap_or_else(|| REVISION.to_string());
        let git = |args: &[&str]| {
            Command::new("git")
                .current_dir(&checkout)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .args(args)
                .output()
                .context("cannot run git")
        };
        let head = git(&["rev-parse", "--verify", "HEAD"])?;
        ensure!(head.status.success(), "COIL_RATTLE must be a Git checkout");
        let revision = String::from_utf8(head.stdout)?.trim().to_string();
        ensure!(
            revision == pin,
            "wrong Rattle revision: expected {pin}, got {revision}"
        );
        ensure!(
            git(&[
                "diff",
                "--quiet",
                "--no-ext-diff",
                "HEAD",
                "--",
                "rattle",
                "antt",
                "x86-model"
            ])?
            .status
            .success(),
            "tracked Rattle toolchain files differ from {pin}"
        );
        let bazel_version = read_file(&module.join(".bazelversion"))?.trim().to_owned();
        ensure!(
            bazel_version.split('.').count() == 3
                && bazel_version.split('.').all(|s| s.parse::<u32>().is_ok()),
            "invalid upstream .bazelversion"
        );
        let bazel = env::var_os("COIL_BAZEL").unwrap_or_else(|| "bazel".into());
        Ok(Self {
            module,
            revision,
            bazel_version,
            bazel,
        })
    }

    pub fn compiler(&self) -> Result<String> {
        let file = self.module.join("build/rattle");
        ensure!(
            file.is_file(),
            "Rattle compiler missing at {}; run rattle/bootstrap.sh in the pinned checkout first",
            file.display()
        );
        digest(&file)
    }

    pub fn command(&self, project: &Path) -> Result<(Command, Option<PathBuf>)> {
        let create = || {
            let mut cmd = Command::new(&self.bazel);
            cmd.current_dir(project)
                .env("USE_BAZEL_VERSION", &self.bazel_version)
                .env_remove("X86_MODEL");
            cmd
        };
        let version = create()
            .arg("--version")
            .output()
            .context("cannot start Bazel; install the pinned version or set COIL_BAZEL")?;
        ensure!(
            version.status.success(),
            "cannot run Bazel {}; make sure it is installed locally",
            self.bazel_version
        );
        let found = String::from_utf8(version.stdout)?;
        ensure!(
            found.trim() == format!("bazel {}", self.bazel_version),
            "expected Bazel {}, got {}",
            self.bazel_version,
            found.trim()
        );
        // Batch mode keeps offline work out of a pre-existing networked server.
        let mut command = create();
        command.args([
            "--batch",
            "--nohome_rc",
            "--noworkspace_rc",
            "--bazelrc=/dev/null",
        ]);
        let cache = env::var_os("COIL_BAZEL_ROOT").map(PathBuf::from);
        if let Some(path) = &cache {
            ensure!(path.is_absolute(), "COIL_BAZEL_ROOT must be absolute");
            command.arg(format!("--output_user_root={}", path.display()));
        }
        Ok((command, cache))
    }
}
