mod archive;

pub use archive::Archive;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::graph::Source;
use crate::manifest::{
    Kind, Package, Request, Spec, check_name, directory, parse, read_file, relative,
};
use crate::resolve::Candidate;
use crate::store::valid_hex;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub registry: String,
    pub path: String,
    pub sha256: String,
}

impl Pin {
    pub fn key(&self) -> String {
        hex::encode(Sha256::digest(format!(
            "tar\0{}\0{}\0{}",
            self.registry, self.path, self.sha256
        )))
    }

    pub fn validate(&self) -> Result<()> {
        check_name(&self.registry)?;
        ensure!(
            relative(".", &self.path)? == self.path,
            "invalid registry path"
        );
        ensure!(
            valid_hex(&self.sha256, 64),
            "invalid SHA-256 archive digest"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    release: Vec<Release>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    version: Version,
    sha256: String,
    #[serde(default)]
    yanked: bool,
    #[serde(rename = "crate")]
    crate_name: Option<String>,
    #[serde(rename = "const-eval", default)]
    const_eval: bool,
    #[serde(default)]
    dependencies: BTreeMap<String, Request>,
}

pub fn releases(root: &Path, registry: &str, dir: &str, name: &str) -> Result<Vec<Candidate>> {
    check_name(name)?;
    let base = directory(root, dir)?;
    let file = directory(&base, "index")?.join(format!("{name}.toml"));
    if !file.try_exists()? {
        return Ok(Vec::new());
    }
    let index: Index = parse(&read_file(&file)?, &file)?;
    let mut versions = BTreeSet::new();
    let mut releases = Vec::new();
    for record in index.release {
        let package = Package {
            name: name.to_owned(),
            version: record.version,
            kind: Kind::Lib,
            crate_name: record.crate_name,
            const_eval: record.const_eval,
        };
        package
            .validate()
            .with_context(|| file.display().to_string())?;
        ensure!(
            versions.insert(package.version.clone()),
            "duplicate release {name} {} in {}",
            package.version,
            file.display()
        );
        let pin = Pin {
            registry: registry.into(),
            path: dir.into(),
            sha256: record.sha256,
        };
        pin.validate().with_context(|| file.display().to_string())?;
        for (key, request) in &record.dependencies {
            request
                .validate(key)
                .with_context(|| format!("{}: {key}", file.display()))?;
            ensure!(
                matches!(request.spec()?, Spec::Registry(..)),
                "{}: registry packages may only request registry dependencies",
                file.display()
            );
        }
        releases.push(Candidate {
            package,
            source: Source::Registry(pin),
            dependencies: record.dependencies,
            yanked: record.yanked,
        });
    }
    // SemVer precedence, then build metadata, independent of index order.
    releases.sort_by(|a, b| b.package.version.cmp(&a.package.version));
    Ok(releases)
}
