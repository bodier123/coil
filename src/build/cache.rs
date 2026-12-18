//! Compiler results belong to the user, never to a cloned project. Rattle
//! trusts prechecked logic and AnTT's per-output scratch directories.
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::inputs::Inputs;
use super::plan::{Action, Plan};
use super::toolchain::digest;
use super::{diagnostics, subdirectory};
use crate::manifest::read_file;
use crate::store;

pub struct Cache {
    pub root: PathBuf,
}

pub enum Outcome {
    Failed(ExitStatus),
    Built { outputs: Inputs, reused: usize },
}

fn hash(value: impl serde::Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&value)?)))
}

fn key(action: &Action, inputs: &Inputs) -> Result<String> {
    let mut reads = BTreeMap::new();
    for name in action
        .inputs
        .iter()
        .map(String::as_str)
        .chain(["Rattle compiler", "Rattle revision"])
    {
        reads.insert(
            name,
            inputs
                .get(name)
                .with_context(|| format!("missing build input {name}"))?,
        );
    }
    hash((action.step, &action.args, &action.outputs, reads))
}

fn fingerprints(action: &Action, root: &Path, work: &Path) -> Result<Inputs> {
    let mut result = Inputs::new();
    for name in &action.outputs {
        let file = root.join(name.strip_prefix("out/").unwrap());
        let meta = fs::symlink_metadata(&file)
            .with_context(|| format!("Rattle did not produce {name}"))?;
        let sum = if action.step == "logic" {
            ensure!(meta.is_dir(), "invalid checked logic directory");
            let mut list = fs::read(work.join("logic/linux.hashes"))?;
            list.push(0);
            let mut files = BTreeMap::new();
            for (path, input) in store::files(&file, None)? {
                files.insert(path, digest(&input)?);
            }
            ensure!(
                files.get("libraries") == Some(&hex::encode(Sha256::digest(&list)))
                    && files.len() > 2,
                "incomplete Rattle logic"
            );
            hash(files)?
        } else {
            ensure!(
                meta.is_file() && (meta.len() > 0 || action.allow_empty),
                "invalid Rattle output {name}"
            );
            if matches!(action.step, "link" | "verdict") && meta.len() > 0 {
                ensure!(
                    meta.mode() & 0o100 != 0,
                    "Rattle did not make {name} executable"
                );
            }
            digest(&file)?
        };
        result.insert(name.clone(), sum);
    }
    Ok(result)
}

fn cached(action: &Action, entry: &Path, work: &Path) -> Result<Inputs> {
    ensure!(
        fs::symlink_metadata(entry)?.is_dir(),
        "invalid compiler cache entry"
    );
    let receipt: Inputs = serde_json::from_str(&read_file(&entry.join("outputs.json"))?)?;
    ensure!(
        fingerprints(action, entry, work)? == receipt,
        "damaged Rattle outputs"
    );
    Ok(receipt)
}

fn publish(action: &Action, entry: &Path, work: &Path) -> Result<Inputs> {
    let out = work.join("out");
    let receipt = fingerprints(action, &out, work)?;
    let stage = tempfile::tempdir_in(entry.parent().unwrap())?;
    for name in &action.outputs {
        fs::rename(
            work.join(name),
            stage.path().join(name.strip_prefix("out/").unwrap()),
        )?;
    }
    fs::write(
        stage.path().join("outputs.json"),
        serde_json::to_vec(&receipt)?,
    )?;
    if fs::symlink_metadata(entry).is_ok() {
        fs::remove_dir_all(entry)?;
    }
    fs::rename(stage.path(), entry)?;
    Ok(receipt)
}

impl Cache {
    pub fn open(project: &Path) -> Result<Self> {
        let home = env::var_os("COIL_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("XDG_CACHE_HOME").map(|p| PathBuf::from(p).join("coil")))
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache/coil")))
            .context("set COIL_HOME to a private cache directory")?;
        let root = home.join("actions-v1");
        ensure!(
            root.is_absolute() && !root.starts_with(project),
            "COIL_HOME must be an absolute path outside the project"
        );
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let meta = fs::symlink_metadata(&root)?;
        let root = root.canonicalize()?;
        ensure!(
            meta.is_dir()
                && meta.mode() & 0o077 == 0
                && meta.uid() == fs::metadata("/proc/self")?.uid()
                && !root.starts_with(project),
            "{} must be a private directory outside the project",
            root.display()
        );
        Ok(Self { root })
    }

    pub fn build(
        &self,
        work: &Path,
        plan: &Plan,
        inputs: &Inputs,
        jobs: usize,
        explain: bool,
    ) -> Result<Outcome> {
        let mut outputs = inputs.clone();
        let mut reused = 0;
        fs::create_dir(work.join("out"))?;
        for action in &plan.actions {
            let id = key(action, &outputs)?;
            let slot = subdirectory(&self.root, &id)?;
            let guard = File::open(&slot)?;
            guard.lock()?;
            let entry = slot.join("result");
            let receipt = match cached(action, &entry, work) {
                Ok(files) => {
                    reused += 1;
                    if explain {
                        eprintln!("Reused {} for {}", action.step, action.name);
                    }
                    files
                }
                Err(error) => {
                    if entry.try_exists()? {
                        eprintln!("Rebuilding {} for {}: {error}", action.step, action.name);
                    } else {
                        eprintln!("Running {} for {}", action.step, action.name);
                    }
                    let status = Command::new(work.join("rattle"))
                        .current_dir(work)
                        .env_clear()
                        .arg(action.step)
                        .args(&action.args)
                        .arg("--threads")
                        .arg(jobs.to_string())
                        .stdout(diagnostics()?)
                        .status()
                        .context("cannot launch Rattle")?;
                    if !status.success() {
                        eprintln!(
                            "Rattle {} failed for {} ({status})",
                            action.step, action.name
                        );
                        return Ok(Outcome::Failed(status));
                    }
                    let scratch = work.join(format!("{}.cache", action.outputs[0]));
                    if scratch.try_exists()? {
                        fs::remove_dir_all(scratch)?;
                    }
                    if action.step == "verdict" {
                        ensure!(
                            !work
                                .join(format!("{}.axioms", action.outputs[0]))
                                .try_exists()?,
                            "verdict used additional axioms"
                        );
                    }
                    publish(action, &entry, work)?
                }
            };
            // A consumer of .contracts may implicitly read .below, .records
            // and .layouts. Fingerprint the complete set together.
            let group = hash(&receipt)?;
            for (name, sum) in receipt {
                let from = entry.join(name.strip_prefix("out/").unwrap());
                let to = work.join(&name);
                if action.step == "logic" {
                    symlink(from, to)?;
                } else {
                    fs::hard_link(from, to)?;
                }
                outputs.insert(
                    name,
                    if action.step == "contracts" {
                        group.clone()
                    } else {
                        sum
                    },
                );
            }
        }
        Ok(Outcome::Built { outputs, reused })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface() -> Action {
        Action {
            step: "interface",
            name: "wire".into(),
            args: vec!["src/lib.rt".into()],
            inputs: ["wire/src".into()].into(),
            outputs: vec!["out/wire.rti".into(), "out/wire.rtc".into()],
            allow_empty: false,
        }
    }

    #[test]
    fn key_covers_compiler_flags_and_declared_inputs_only() {
        let mut inputs = Inputs::from([
            ("Rattle revision".into(), "rev".into()),
            ("Rattle compiler".into(), "compiler".into()),
            ("wire/src".into(), "wire".into()),
        ]);
        let mut action = interface();
        let base = key(&action, &inputs).unwrap();
        for name in inputs.keys() {
            let mut changed = inputs.clone();
            changed.insert(name.clone(), "different".into());
            assert_ne!(base, key(&action, &changed).unwrap());
        }
        inputs.insert("parser/src".into(), "unrelated".into());
        assert_eq!(base, key(&action, &inputs).unwrap());
        action.args.push("--tests".into());
        assert_ne!(base, key(&action, &inputs).unwrap());
        inputs.remove("wire/src");
        assert!(key(&action, &inputs).is_err());
    }

    #[test]
    fn incomplete_publication_and_corrupt_outputs_are_never_cache_hits() {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path();
        let out = work.join("out");
        let entry = work.join("result");
        let action = interface();
        let check = || cached(&action, &entry, work);
        fs::create_dir(&out).unwrap();
        fs::write(out.join("wire.rti"), b"interface").unwrap();
        assert!(publish(&action, &entry, work).is_err());
        assert!(!entry.exists());
        fs::write(out.join("wire.rtc"), b"codegen").unwrap();
        publish(&action, &entry, work).unwrap();
        assert!(check().is_ok());
        let file = entry.join("wire.rti");
        fs::write(&file, b"truncated").unwrap();
        assert!(check().is_err());
        fs::remove_file(&file).unwrap();
        assert!(check().is_err());
        let outside = work.join("outside");
        fs::write(&outside, b"interface").unwrap();
        symlink(outside, file).unwrap();
        assert!(check().is_err());
    }

    #[test]
    fn checked_logic_is_bound_to_its_sources_and_all_cache_files() {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path();
        let logic = work.join("out/logic");
        fs::create_dir_all(&logic).unwrap();
        fs::create_dir(work.join("logic")).unwrap();
        fs::write(work.join("logic/linux.hashes"), b"list").unwrap();
        fs::write(logic.join("begun"), b"list\0").unwrap();
        fs::write(logic.join("libraries"), b"other\0").unwrap();
        fs::write(logic.join("a.oantt"), b"proof").unwrap();
        let action = Action {
            step: "logic",
            outputs: vec!["out/logic".into()],
            ..interface()
        };
        let entry = work.join("result");
        assert!(publish(&action, &entry, work).is_err());
        fs::write(logic.join("libraries"), b"list\0").unwrap();
        publish(&action, &entry, work).unwrap();
        assert!(cached(&action, &entry, work).is_ok());
        fs::write(entry.join("logic/a.oantt"), b"changed").unwrap();
        assert!(cached(&action, &entry, work).is_err());
    }
}
