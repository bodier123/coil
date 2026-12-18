use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::manifest::{Kind, Package, Request, relative};

/// A source identifies immutable content or a mutable, project-relative package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Path(String),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => write!(f, "{path}"),
        }
    }
}

impl Source {
    pub fn child(&self, request: &Request, patch: Option<&Request>) -> Result<Self> {
        // Overrides are always written relative to the project manifest.
        if let Some(patch) = patch {
            return Ok(Self::Path(relative(".", &patch.path)?));
        }
        match self {
            Self::Path(path) => Ok(Self::Path(relative(path, &request.path)?)),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub to: String,
    pub request: Request,
    pub patch: Option<Request>,
}

impl Edge {
    pub fn effective(&self) -> &Request {
        self.patch.as_ref().unwrap_or(&self.request)
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub package: Package,
    pub source: Source,
    #[serde(default)]
    pub dependencies: BTreeMap<String, Edge>,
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
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub root: String,
    pub crates: BTreeMap<String, Node>,
}

impl Program {
    pub fn validate(&self) -> Result<()> {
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
        node.package.validate()?;
        ensure!(
            node.package.emitted() == name,
            "wrong crate name for {node}"
        );
        let Source::Path(path) = &node.source;
        ensure!(&relative(".", path)? == path, "noncanonical path in {node}");
        for (key, edge) in &node.dependencies {
            edge.request.validate(key)?;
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
            ensure!(
                target.source == node.source.child(&edge.request, edge.patch.as_ref())?,
                "wrong source for '{name}' -> '{key}'"
            );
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

    pub fn why(&self, name: &str) -> Result<String> {
        // One shortest path per incoming edge. The number of all paths can be exponential.
        let mut pending = std::collections::VecDeque::from([(&self.root, self.root.clone())]);
        let mut seen = BTreeSet::new();
        let mut out = String::new();
        while let Some((id, path)) = pending.pop_front() {
            let node = &self.crates[id];
            if node.package.name == name || id == name {
                if out.is_empty() {
                    out.push_str(&format!("{node}\n"));
                }
                out.push_str(&format!("  {path}\n"));
            }
            if seen.insert(id) {
                for edge in node.dependencies.values() {
                    let mut child = format!("{path} -> {}", edge.to);
                    if edge.to == name || self.crates[&edge.to].package.name == name {
                        child += &format!(
                            " ({}{})",
                            edge.effective().path,
                            if edge.patch.is_some() {
                                ", patched"
                            } else {
                                ""
                            }
                        );
                    }
                    pending.push_back((&edge.to, child));
                }
            }
        }
        ensure!(
            !out.is_empty(),
            "no package or crate named '{name}' in this program"
        );
        Ok(out)
    }
}
