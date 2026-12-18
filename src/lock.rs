use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::graph::{Program, Source};
use crate::manifest::{parse, read_file};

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
        Ok(())
    }

    fn encode(&self) -> Result<String> {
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
        Ok(out)
    }

    pub fn write(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let contents = self.encode()?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(contents.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(root.join("Coil.lock"))?;
        File::open(root)?.sync_all()?;
        Ok(())
    }
}
