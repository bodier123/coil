use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};

use crate::git::{Pin, Reference};
use crate::graph::{Edge, Node, Program, Source};
use crate::lock::Lock;
use crate::manifest::{Manifest, Request, Spec};
use crate::store::Store;

pub struct Resolver<'a, 'p> {
    store: &'a mut Store<'p>,
    immutable: BTreeMap<&'a Source, &'a Node>,
    locked: bool,
    pins: BTreeMap<Reference, Pin>,
}

impl<'a, 'p> Resolver<'a, 'p> {
    pub fn new(
        store: &'a mut Store<'p>,
        previous: Option<&'a Lock>,
        locked: bool,
        update: Option<&str>,
    ) -> Result<Self> {
        let pins = previous
            .map(|lock| lock.git_pins(update))
            .transpose()?
            .unwrap_or_default();
        let immutable = previous
            .into_iter()
            .flat_map(|lock| lock.programs.values())
            .flat_map(|program| program.crates.values())
            .filter(|n| matches!(n.source, Source::Git { .. }))
            .map(|n| (&n.source, n))
            .collect();
        Ok(Self {
            store,
            pins,
            immutable,
            locked,
        })
    }

    fn source(
        &mut self,
        parent: &Source,
        request: &Request,
        patch: Option<&Request>,
    ) -> Result<Source> {
        match patch.unwrap_or(request).spec()? {
            Spec::Path(path) => parent.relative(path, patch.is_some()),
            Spec::Git(reference, dir) => {
                let locked = self.pins.get(&reference).or_else(|| {
                    self.pins
                        .values()
                        .find(|pin| pin.url == reference.url && pin.commit == reference.reference)
                });
                ensure!(
                    !self.locked || locked.is_some(),
                    "missing Git pin for {}",
                    reference.url
                );
                let pin = reference.fetch(self.store, locked)?;
                self.pins.insert(reference, pin.clone());
                Ok(Source::Git {
                    pin,
                    subdir: dir.into(),
                })
            }
        }
    }

    pub fn resolve(&mut self) -> Result<Lock> {
        let mut manifest = Manifest::read(self.store.root)?;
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
                let route = || format!("{} -> {expected}", paths[&name]);
                let child = self
                    .source(&node.source, &request, patch.as_ref())
                    .with_context(route)?;
                let dependency = child
                    .directory(self.store)
                    .and_then(|dir| Manifest::read(&dir))
                    .with_context(|| format!("{} ({child})", route()))?;
                if let Some(locked) = self.immutable.get(&child) {
                    ensure!(
                        locked.matches(&dependency),
                        "Coil.lock disagrees with {child}/Coil.toml"
                    );
                }
                ensure!(
                    dependency.package.name == expected,
                    "{}: {child}/Coil.toml declares package '{}'",
                    route(),
                    dependency.package.name
                );
                let to = dependency.package.emitted();
                node.dependencies.insert(alias, Edge { to, request, patch });
                pending.push((child, dependency, path.clone()));
            }
            program.crates.insert(name, node);
        }
        program.validate()?;
        Ok(Lock::single(program))
    }
}
