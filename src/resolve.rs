use std::collections::BTreeMap;
use std::path::Path;

use crate::graph::{Edge, Node, Program, Source};
use crate::manifest::{Manifest, directory};
use anyhow::{Context, Result, ensure};

pub fn resolve(root: &Path) -> Result<Program> {
    let mut manifest = Manifest::read(root)?;
    let mut program = Program {
        root: manifest.package.emitted(),
        crates: BTreeMap::new(),
    };
    let mut paths = BTreeMap::new();
    let patches = std::mem::take(&mut manifest.patch);
    let mut pending = vec![(Source::Path(".".into()), manifest, Vec::new())];
    while let Some((source, manifest, mut path)) = pending.pop() {
        let name = manifest.package.emitted();
        path.push(manifest.package.name.clone());
        ensure!(
            manifest.patch.is_empty() || source == Source::Path(".".into()),
            "[patch] is only allowed at the project root ({source})"
        );
        let mut node = Node {
            package: manifest.package,
            source,
            dependencies: BTreeMap::new(),
        };
        if let Some(first) = program.crates.get(&name) {
            ensure!(
                first.source == node.source,
                "two packages emit crate '{name}':\n  {} ({})\n  {} ({})",
                paths[&name],
                first.source,
                path.join(" -> "),
                node.source
            );
            continue;
        }
        ensure!(path.len() <= 128, "dependency path exceeds 128 crates");
        paths.insert(name.clone(), path.join(" -> "));
        for (alias, request) in manifest.dependencies {
            let expected = request.name(&alias);
            let patch = patches.get(expected).cloned();
            let child = node
                .source
                .child(&request, patch.as_ref())
                .with_context(|| format!("{} -> {expected}", paths[&name]))?;
            let Source::Path(dir) = &child;
            let dependency = directory(root, dir)
                .and_then(|dir| Manifest::read(&dir))
                .with_context(|| format!("{} -> {expected}", paths[&name]))?;
            ensure!(
                dependency.package.name == expected,
                "{} -> {expected}: {child}/Coil.toml declares package '{}'",
                paths[&name],
                dependency.package.name
            );
            let to = dependency.package.emitted();
            node.dependencies.insert(alias, Edge { to, request, patch });
            pending.push((child, dependency, path.clone()));
        }
        program.crates.insert(name, node);
    }
    program.validate()?;
    Ok(program)
}
