use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::git::{Pin, Reference};
use crate::graph::{Program, Source};
use crate::manifest::{MAX_DOCUMENT, Manifest, Spec, directory, parse, read_file};

const VERSION: u32 = 1;

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    version: u32,
    #[serde(rename = "program")]
    pub programs: BTreeMap<String, Program>,
}

impl Lock {
    pub fn single(program: Program) -> Self {
        let name = program.crates[&program.root].package.name.clone();
        Self {
            version: VERSION,
            programs: BTreeMap::from([(name, program)]),
        }
    }

    pub fn read(root: &Path) -> Result<Option<Self>> {
        let path = root.join("Coil.lock");
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| format!("cannot inspect {}", path.display()));
            }
            Ok(_) => (),
        }
        let text = read_file(&path)?;
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let header: Header = parse(&text, &path)?;
        ensure!(
            header.version == VERSION,
            "{}: unsupported lock version {} (expected {VERSION})",
            path.display(),
            header.version
        );
        let lock: Self = parse(&text, &path)?;
        lock.validate()
            .with_context(|| format!("invalid {}", path.display()))?;
        Ok(Some(lock))
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.programs.is_empty(), "lock has no programs");
        for (name, program) in &self.programs {
            program.validate()?;
            let root = &program.crates[&program.root];
            ensure!(
                root.package.name == *name && root.source == Source::Path(".".into()),
                "incorrect root for '{name}'"
            );
        }
        self.git_pins(None)?;
        Ok(())
    }

    pub fn git_pins(&self, update: Option<&str>) -> Result<BTreeMap<Reference, Pin>> {
        let mut pins = BTreeMap::new();
        let mut refresh = Vec::new();
        let mut commits = BTreeMap::new();
        for program in self.programs.values() {
            for node in program.crates.values() {
                for edge in node.dependencies.values() {
                    if let Spec::Git(reference, _) = edge.effective().spec()? {
                        let target = &program.crates[&edge.to];
                        let Source::Git { pin, .. } = &target.source else {
                            anyhow::bail!("missing Git pin for {}", target.package.name);
                        };
                        let key = (&pin.url, &pin.commit);
                        if let Some(old) = commits.insert(key, &pin.checksum) {
                            ensure!(
                                old == &pin.checksum,
                                "inconsistent checksums for {}",
                                pin.commit
                            );
                        }
                        if let Some(old) = pins.insert(reference.clone(), pin.clone()) {
                            ensure!(
                                &old == pin,
                                "multiple pins for {} at {}",
                                reference.url,
                                reference.reference
                            );
                        }
                        if Some(target.package.name.as_str()) == update
                            && reference.reference != pin.commit
                        {
                            refresh.push(reference);
                        }
                    }
                }
            }
        }
        if let Some(name) = update {
            ensure!(
                !refresh.is_empty()
                    || self
                        .programs
                        .values()
                        .flat_map(|p| p.crates.values())
                        .any(|n| n.package.name == name && matches!(n.source, Source::Registry(_))),
                "no moving Git or registry dependency named '{name}' in Coil.lock"
            );
        }
        for key in refresh {
            pins.remove(&key);
        }
        Ok(pins)
    }

    /// Queries only need the lock and mutable manifests, even before the first fetch.
    pub fn check_local(&self, root: &Path) -> Result<()> {
        let project = Manifest::read(root)?;
        let patches = project.patch;
        for program in self.programs.values() {
            for node in program.crates.values() {
                if let Source::Registry(pin) = &node.source {
                    ensure!(
                        project.registries.get(&pin.registry) == Some(&pin.path),
                        "Coil.lock is stale for registry '{}'",
                        pin.registry
                    );
                }
                if let Source::Path(dir) = &node.source {
                    let manifest = Manifest::read(&directory(root, dir)?)?;
                    ensure!(
                        dir == "." || (manifest.patch.is_empty() && manifest.registries.is_empty()),
                        "[patch] is only allowed at the project root ({dir})"
                    );
                    ensure!(
                        node.matches(&manifest),
                        "Coil.lock is stale for {dir}/Coil.toml; run 'coil lock'"
                    );
                }
                for (alias, edge) in &node.dependencies {
                    let name = edge.request.name(alias);
                    ensure!(
                        edge.patch.as_ref() == patches.get(name),
                        "Coil.lock is stale for patch '{name}'; run 'coil lock'"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn changes(&self, old: &Lock, requested: &str) -> String {
        let mut out = String::new();
        for (name, program) in &self.programs {
            let before = &old.programs[name];
            for (id, node) in &program.crates {
                if let Some(prev) = before.crates.get(id) {
                    if prev.source != node.source || prev.package != node.package {
                        let why = if node.package.name == requested {
                            "requested"
                        } else {
                            "required"
                        };
                        out.push_str(&format!("  {prev} -> {node} ({why})\n"));
                    }
                } else {
                    out.push_str(&format!("  + {node}\n"));
                }
            }
            for (id, node) in &before.crates {
                if !program.crates.contains_key(id) {
                    out.push_str(&format!("  - {node}\n"));
                }
            }
        }
        if out.is_empty() {
            out.push_str("No changes\n");
        }
        out
    }

    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let mut out = format!("version = {}\n", self.version);
        // Keep the request and its target on the same line so diffs stay local.
        for (name, program) in &self.programs {
            writeln!(out, "\n[program.{name}]\nroot = \"{}\"", program.root)?;
            for (id, node) in &program.crates {
                writeln!(out, "\n[program.{name}.crates.{id}]")?;
                writeln!(out, "package = {}", toml::Value::try_from(&node.package)?)?;
                writeln!(out, "source = {}", toml::Value::try_from(&node.source)?)?;
                for (alias, edge) in &node.dependencies {
                    writeln!(
                        out,
                        "dependencies.{alias} = {}",
                        toml::Value::try_from(edge)?
                    )?;
                }
            }
        }
        ensure!(out.len() as u64 <= MAX_DOCUMENT, "Coil.lock exceeds 8 MiB");
        Ok(out)
    }

    pub fn write(root: &Path, contents: &str) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(contents.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(root.join("Coil.lock"))?;
        File::open(root)?.sync_all()?;
        Ok(())
    }
}
