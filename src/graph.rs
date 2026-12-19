use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::git::Pin;
use crate::manifest::{Kind, Manifest, Package, Request, Spec, check_name, directory, relative};
use crate::store::{Store, valid_hex};
use std::path::PathBuf;

/// A source identifies immutable content or a mutable, project-relative package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    Path(String),
    Git { pin: Pin, subdir: String },
    Registry(crate::registry::Pin),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => write!(f, "{path}"),
            Self::Registry(pin) => write!(f, "registry {}", pin.registry),
            Self::Git { pin, subdir } => {
                write!(
                    f,
                    "{}#{}",
                    pin.url,
                    pin.commit.get(..12).unwrap_or("invalid")
                )?;
                if subdir != "." {
                    write!(f, ":{subdir}")?;
                }
                Ok(())
            }
        }
    }
}

impl Source {
    pub fn check_request(&self, request: &Request) -> Result<()> {
        match self {
            Self::Registry(_) => ensure!(
                request.registry.is_some(),
                "registry packages may only request registry dependencies"
            ),
            Self::Git { pin, .. } if !pin.url.starts_with("file:") => ensure!(
                !request
                    .git
                    .as_deref()
                    .is_some_and(|url| url.starts_with("file:")),
                "a remote Git package cannot request a local repository"
            ),
            _ => (),
        }
        Ok(())
    }

    pub fn relative(&self, path: &str, patched: bool) -> Result<Self> {
        // Overrides are always relative to the project manifest.
        if patched {
            return Ok(Self::Path(relative(".", path)?));
        }
        match self {
            Self::Registry(_) => anyhow::bail!("registry packages cannot depend on paths"),
            Self::Path(base) => Ok(Self::Path(relative(base, path)?)),
            Self::Git { pin, subdir } => Ok(Self::Git {
                pin: pin.clone(),
                subdir: relative(subdir, path)?,
            }),
        }
    }

    pub fn directory(&self, store: &Store<'_>) -> Result<PathBuf> {
        match self {
            Self::Path(path) => directory(store.root, path),
            Self::Registry(pin) => store.archive_dir(pin),
            Self::Git { pin, subdir } => directory(store.path(&pin.key()), subdir),
        }
    }

    fn validate(&self) -> Result<()> {
        let path = match self {
            Self::Path(path) => path,
            Self::Registry(pin) => return pin.validate(),
            Self::Git { pin, subdir } => {
                pin.validate()?;
                subdir
            }
        };
        ensure!(&relative(".", path)? == path, "noncanonical source path");
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub to: String,
    pub request: Request,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<Request>,
}

impl Edge {
    pub fn effective(&self) -> &Request {
        self.patch.as_ref().unwrap_or(&self.request)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub package: Package,
    pub source: Source,
    #[serde(default)]
    pub dependencies: BTreeMap<String, Edge>,
}

impl Node {
    pub fn matches(&self, manifest: &Manifest) -> bool {
        self.package == manifest.package
            && manifest.dependencies.iter().eq(self
                .dependencies
                .iter()
                .map(|(key, edge)| (key, &edge.request)))
    }
}

impl fmt::Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} v{} ({})",
            self.package.name, self.package.version, self.source
        )
    }
}

/// Each Rattle program has its own namespace. Only the keys here are crate names.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub root: String,
    pub crates: BTreeMap<String, Node>,
}

impl Program {
    pub fn validate(&self) -> Result<()> {
        // Validate untrusted identities before including them in diagnostics.
        check_name(&self.root).context("invalid root crate")?;
        for (name, node) in &self.crates {
            check_name(name).context("invalid lock entry")?;
            node.package.validate()?;
            node.source.validate()?;
        }
        let mut done = BTreeSet::new();
        self.visit(&self.root, &mut Vec::new(), &mut done)?;
        ensure!(
            done.len() == self.crates.len(),
            "lock contains unreachable packages"
        );
        Ok(())
    }

    fn visit<'a>(
        &'a self,
        name: &'a str,
        stack: &mut Vec<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if done.contains(name) {
            return Ok(());
        }
        let node = self
            .crates
            .get(name)
            .with_context(|| format!("missing crate '{name}'"))?;
        ensure!(
            !stack.contains(&name),
            "dependency cycle: {} -> {name}",
            stack.join(" -> ")
        );
        ensure!(stack.len() < 128, "dependency path exceeds 128 crates");
        stack.push(name);
        ensure!(
            node.package.emitted() == name,
            "wrong crate name for {node}"
        );
        for (key, edge) in &node.dependencies {
            edge.request.validate(key)?;
            check_name(&edge.to).context("invalid dependency target")?;
            node.source.check_request(&edge.request)?;
            if let Some(patch) = &edge.patch {
                patch.validate(edge.request.name(key))?;
            }
            let target = self
                .crates
                .get(&edge.to)
                .with_context(|| format!("{name} requires missing crate '{}'", edge.to))?;
            ensure!(
                target.package.name == edge.request.name(key),
                "{name} expects package '{}', found {target}",
                edge.request.name(key)
            );
            if let Some(range) = &edge.request.version {
                ensure!(
                    range.matches(&target.package.version),
                    "{target} does not satisfy {name}'s requirement {range}"
                );
            }
            let matches = match edge.effective().spec()? {
                Spec::Path(path) => {
                    node.source.relative(path, edge.patch.is_some())? == target.source
                }
                Spec::Registry(registry, req) => matches!(&target.source, Source::Registry(pin)
                    if pin.registry == registry && req.matches(&target.package.version)),
                Spec::Git(git, dir) => matches!(&target.source, Source::Git { pin, subdir }
                    if git.url == pin.url && dir == subdir &&
                    (!valid_hex(&git.reference, 40) || git.reference == pin.commit)),
            };
            ensure!(matches, "wrong source for '{name}' -> '{key}'");
            self.visit(&edge.to, stack, done)?;
            ensure!(
                target.package.kind == Kind::Lib,
                "{name} depends on {target}, which is a binary"
            );
        }
        stack.pop();
        done.insert(name);
        Ok(())
    }

    /// Walk incoming edges, stopping at an edge when follow returns false.
    pub fn paths_to(&self, target: &str, follow: impl Fn(&Edge) -> bool) -> BTreeSet<(&str, &str)> {
        let mut incoming = BTreeMap::new();
        let mut pending = Vec::new();
        for (id, node) in &self.crates {
            if node.package.name == target {
                pending.push(id.as_str());
            }
            for (alias, edge) in &node.dependencies {
                incoming
                    .entry(edge.to.as_str())
                    .or_insert_with(Vec::new)
                    .push((id.as_str(), alias.as_str()));
            }
        }
        let mut edges = BTreeSet::new();
        while let Some(id) = pending.pop() {
            for (parent, alias) in incoming.remove(id).unwrap_or_default() {
                edges.insert((parent, alias));
                if follow(&self.crates[parent].dependencies[alias]) {
                    pending.push(parent);
                }
            }
        }
        edges
    }

    pub fn tree(&self) -> String {
        fn show(
            graph: &Program,
            name: &str,
            seen: &mut BTreeSet<String>,
            depth: usize,
            out: &mut String,
        ) {
            let node = &graph.crates[name];
            out.push_str(&format!("{}{node}", "  ".repeat(depth)));
            if !seen.insert(name.to_string()) {
                out.push_str(" (*)\n");
                return;
            }
            out.push('\n');
            for edge in node.dependencies.values() {
                show(graph, &edge.to, seen, depth + 1, out);
            }
        }
        let mut out = String::new();
        show(self, &self.root, &mut BTreeSet::new(), 0, &mut out);
        out
    }
}
