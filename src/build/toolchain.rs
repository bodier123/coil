use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::manifest::Project;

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
}

impl Toolchain {
    pub fn find(project: &Project) -> Result<Self> {
        let path = env::var_os("COIL_RATTLE")
            .context("set COIL_RATTLE to a prepared checkout of anthropics/rattle")?;
        let checkout = PathBuf::from(path)
            .canonicalize()
            .context("cannot open COIL_RATTLE")?;
        let pin = project
            .toolchain
            .as_ref()
            .map_or(REVISION, |t| t.rattle.as_str());
        let git = |args: &[&str]| {
            Command::new("git")
                .current_dir(&checkout)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .args(["-c", "core.fsmonitor=false"])
                .args(args)
                .output()
                .context("cannot run git")
        };
        let head = git(&["rev-parse", "--verify", "HEAD"])?;
        ensure!(head.status.success(), "COIL_RATTLE must be a Git checkout");
        let revision = String::from_utf8(head.stdout)?.trim().to_owned();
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
        Ok(Self {
            module: checkout.join("rattle"),
            revision,
        })
    }

    pub fn compiler(&self) -> Result<PathBuf> {
        let file = self.module.join("build/rattle");
        ensure!(
            file.is_file(),
            "Rattle compiler missing at {}. Run ./bootstrap.sh in the checkout's rattle/ directory first.",
            file.display()
        );
        Ok(file)
    }

    pub fn tests(&self, work: &Path) -> Result<()> {
        // These are the compiler project's test programs and protocol runner.
        // Only source and the runner are used, independent of its build system.
        let assets = self.module.join("bazel");
        let target = work.join("harness");
        fs::create_dir_all(target.join("proofs"))?;
        for name in ["plain.rt", "with_io.rt", "protocol.rt", "proofs/Lib.antt"] {
            fs::copy(assets.join("harness").join(name), target.join(name))
                .with_context(|| format!("missing Rattle test harness file {name}"))?;
        }
        fs::copy(assets.join("run_tests.sh"), target.join("run_tests.sh"))?;
        Ok(())
    }
}

// Rattle's standard library has privileges that ordinary packages never inherit.
// These settings belong to the pinned toolchain, never a dependency manifest.
#[derive(Clone, Copy, Debug)]
pub struct Library {
    pub name: &'static str,
    pub deps: &'static [&'static str],
    pub type_depth: Option<u32>,
    pub const_eval: bool,
    pub excluded: &'static [&'static str],
}

pub const LIBRARIES: [Library; 7] = [
    Library {
        name: "core",
        deps: &[],
        type_depth: Some(2),
        const_eval: false,
        excluded: &[
            "any-outline-unproved",
            "mem-unproved",
            "object-unproved",
            "slice-disjoint-unproved",
        ],
    },
    Library {
        name: "os",
        deps: &["core"],
        type_depth: Some(1),
        const_eval: false,
        excluded: &[],
    },
    Library {
        name: "access",
        deps: &["core", "os"],
        type_depth: Some(0),
        const_eval: false,
        excluded: &[],
    },
    Library {
        name: "global",
        deps: &["core"],
        type_depth: None,
        const_eval: false,
        excluded: &[],
    },
    Library {
        name: "alloc",
        deps: &["core", "global"],
        type_depth: Some(6),
        const_eval: true,
        excluded: &["alloc-unproved", "object-unproved", "vec-unproved"],
    },
    Library {
        name: "heap",
        deps: &["core", "access", "os"],
        type_depth: Some(4),
        const_eval: true,
        excluded: &[],
    },
    Library {
        name: "std",
        deps: &["core", "access", "alloc", "global", "heap", "os"],
        type_depth: Some(9),
        const_eval: true,
        excluded: &[
            "error-unproved",
            "object-unproved",
            "rc-object-counts-unproved",
            "string-unproved",
            "sync-arc-object-counts-unproved",
        ],
    },
];

// KnownLogic requires the compiler's libraries as an ordered prefix. The
// final library supplies the Linux proof used only by the verdict.
pub const LOGIC: &[(&str, &str)] = &[
    ("std", "antt/lib/src"),
    ("native", "antt/lib/native/src"),
    ("collections", "antt/port/collections/src"),
    ("seplogic", "antt/port/seplogic/src"),
    ("RattleIntegers", "logic/semantics/integers/src"),
    ("RattleTrees", "logic/semantics/trees/src"),
    ("RattleIeee", "logic/semantics/ieee/src"),
    ("RattleLanguage", "logic/semantics/language/src"),
    ("RattleTypeCheck", "logic/guarantees/typecheck/src"),
    ("RattleMemory", "logic/semantics/memory/src"),
    ("RattleDenotation", "logic/semantics/denotation/src"),
    ("RattleMachine", "logic/semantics/machine/src"),
    ("RattleGuarantees", "logic/guarantees/src"),
    ("RattleLinuxInputs", "logic/linux/inputs/src"),
    ("RattleAssembly", "logic/assembly/src"),
    ("RattleRoutines", "logic/routines/src"),
    ("RattleCallTable", "build/call-table/src"),
    ("RattleLinux", "logic/linux/calls/src"),
    ("RattleAssertions", "logic/assertions/src"),
    ("RattleTriples", "logic/triples/src"),
    ("RattleOwnership", "logic/ownership/src"),
    ("RattleSpecs", "logic/specs/src"),
    ("RattleLinuxSignatures", "logic/linux/signatures/src"),
    ("RattleDescriptions", "logic/descriptions/src"),
    ("RattleGenerated", "logic/generated/src"),
    ("RattleSep", "logic/sep/src"),
    ("RattleTypes", "logic/types/src"),
    ("RattleContracts", "logic/contracts/src"),
    ("RattleStatements", "logic/statements/src"),
    ("RattleCoroutines", "logic/coroutines/src"),
    ("RattleTyping", "logic/typing/src"),
    ("RattleFutures", "logic/futures/src"),
    ("RattleGlue", "logic/glue/src"),
    ("reals", "antt/lib/reals/src"),
    ("RattleFloats", "logic/floats/src"),
    ("RattleForeign", "logic/foreign/src"),
    ("RattleSwapping", "logic/swapping/src"),
    ("text", "antt/lib/native-text/src"),
    ("RattleChecker", "logic/checker/src"),
    ("RattleLinuxDescriptors", "logic/linux/descriptors/src"),
    ("RattleReordering", "logic/reordering/src"),
    ("RattleLinuxHost", "logic/linux/host/src"),
];
