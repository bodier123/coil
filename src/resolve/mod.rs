#[cfg(test)]
mod oracle;
mod solve;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use anyhow::{Context, Result, ensure};

use crate::git::{Pin, Reference};
use crate::graph::{Node, Program, Source};
use crate::lock::Lock;
use crate::manifest::{Manifest, Package, Project, Request, Spec};
use crate::registry;
use crate::store::Store;

#[derive(Debug, Clone)]
pub struct Candidate {
    pub package: Package,
    pub source: Source,
    pub dependencies: BTreeMap<String, Request>,
    pub yanked: bool,
}

impl Candidate {
    fn locked(node: &Node) -> Self {
        Self {
            package: node.package.clone(),
            source: node.source.clone(),
            dependencies: node
                .dependencies
                .iter()
                .map(|(alias, edge)| (alias.clone(), edge.request.clone()))
                .collect(),
            yanked: false,
        }
    }
}

// Resolve the paths to the requested package first. An earlier sibling's
// flexible requirement must not make its old pin win over a viable update.
fn update_edges<'a>(old: &'a Program, target: &str) -> BTreeSet<(&'a str, &'a str)> {
    let mut incoming = BTreeMap::new();
    let mut pending = Vec::new();
    for (id, node) in &old.crates {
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
    let mut preferred = BTreeSet::new();
    while let Some(id) = pending.pop() {
        for (parent, alias) in incoming.remove(id).unwrap_or_default() {
            preferred.insert((parent, alias));
            pending.push(parent);
        }
    }
    preferred
}

pub struct Resolution {
    pub lock: Lock,
    pub rejected: BTreeMap<String, String>,
}

pub struct Resolver<'a, 'p> {
    store: &'a mut Store<'p>,
    previous: Option<&'a Lock>,
    update: Option<&'a str>,
    locked: bool,
    pins: BTreeMap<Reference, Pin>,
    exact: BTreeMap<Source, Rc<Candidate>>,
    releases: BTreeMap<(String, String), Vec<Rc<Candidate>>>,
}

impl<'a, 'p> Resolver<'a, 'p> {
    pub fn new(
        store: &'a mut Store<'p>,
        previous: Option<&'a Lock>,
        locked: bool,
        update: Option<&'a str>,
    ) -> Result<Self> {
        let pins = previous
            .map(|lock| lock.git_pins(update))
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            store,
            previous,
            update,
            locked,
            pins,
            exact: BTreeMap::new(),
            releases: BTreeMap::new(),
        })
    }

    fn exact(&mut self, source: Source) -> Result<Rc<Candidate>> {
        if let Some(known) = self.exact.get(&source) {
            return Ok(known.clone());
        }
        let manifest = Manifest::read(&source.directory(self.store)?)
            .with_context(|| format!("reading {source}"))?;
        if let Source::Git { .. } = &source
            && let Some(lock) = self.previous
        {
            for node in lock
                .programs
                .values()
                .flat_map(|p| p.crates.values())
                .filter(|n| n.source == source)
            {
                ensure!(
                    node.matches(&manifest),
                    "Coil.lock disagrees with {source}/Coil.toml"
                );
            }
        }
        let candidate = Rc::new(Candidate {
            package: manifest.package,
            source: source.clone(),
            dependencies: manifest.dependencies,
            yanked: false,
        });
        self.exact.insert(source, candidate.clone());
        Ok(candidate)
    }

    fn versions(
        &mut self,
        registry: &str,
        path: &str,
        name: &str,
        old: Option<&Program>,
    ) -> Result<Vec<Rc<Candidate>>> {
        let locked = old
            .into_iter()
            .flat_map(|p| p.crates.values())
            .filter(|node| {
                node.package.name == name
                    && matches!(&node.source, Source::Registry(pin)
                if pin.registry == registry && pin.path == path)
            })
            .collect::<Vec<_>>();
        let updating = Some(name) == self.update;
        if self.locked
            || (!updating
                && !locked.is_empty()
                && !self.store.root.join(path).join("index").try_exists()?)
        {
            return Ok(locked
                .into_iter()
                .map(|node| Rc::new(Candidate::locked(node)))
                .collect());
        }
        let key = (registry.to_owned(), name.to_owned());
        if !self.releases.contains_key(&key) {
            let releases = registry::releases(self.store.root, registry, path, name)
                .with_context(|| format!("reading '{registry}' index for '{name}'"))?;
            self.releases
                .insert(key.clone(), releases.into_iter().map(Rc::new).collect());
        }
        let mut preferred = Vec::new();
        let mut available = Vec::new();
        for choice in &self.releases[&key] {
            if let Some(prev) = locked
                .iter()
                .find(|n| n.package.version == choice.package.version)
            {
                ensure!(
                    prev.source == choice.source,
                    "registry '{registry}' changed the digest of {name} {}",
                    choice.package.version
                );
                if !updating {
                    preferred.push(choice.clone());
                    continue;
                }
            }
            if !choice.yanked {
                available.push(choice.clone());
            }
        }
        // A missing index entry does not revoke a previously locked,
        // digest-checked archive. Only an explicit update can drop that pin.
        if !updating {
            for node in locked {
                if !preferred.iter().any(|c| c.source == node.source) {
                    preferred.push(Rc::new(Candidate::locked(node)));
                }
            }
        }
        preferred.extend(available);
        Ok(preferred)
    }

    pub fn resolve(&mut self, project: &Project, selected: Option<&str>) -> Result<Resolution> {
        let mut rejected = BTreeMap::new();
        let mut programs = BTreeMap::new();
        for (name, member) in &project.members {
            let old = self.previous.and_then(|lock| lock.programs.get(name));
            // A locked build needs only the selected program's sources.
            if self.locked && selected.is_some_and(|target| name != target) {
                programs.insert(
                    name.clone(),
                    old.context("missing locked workspace member")?.clone(),
                );
                continue;
            }
            let root = Rc::new(Candidate {
                package: member.manifest.package.clone(),
                source: Source::Path(member.path.clone()),
                dependencies: member.manifest.dependencies.clone(),
                yanked: false,
            });
            self.exact.insert(root.source.clone(), root.clone());
            let (program, conflict) = self.program(&root, project, old)?;
            if let Some(reason) = conflict {
                rejected.insert(name.clone(), reason);
            }
            programs.insert(name.clone(), program);
        }
        Ok(Resolution {
            lock: Lock::new(programs),
            rejected,
        })
    }

    fn program(
        &mut self,
        root: &Candidate,
        project: &Project,
        old: Option<&Program>,
    ) -> Result<(Program, Option<String>)> {
        let preferred = old
            .zip(self.update)
            .map(|(old, target)| update_edges(old, target))
            .unwrap_or_default();
        let (program, conflict) = solve::solve(
            root,
            &project.patch,
            &preferred,
            |parent, alias, request, patch| {
                parent.source.check_request(request)?;
                let name = request.name(alias);
                let source = match patch.unwrap_or(request).spec()? {
                    Spec::Path(path) => parent.source.relative(path, patch.is_some())?,
                    Spec::Git(reference, dir) => {
                        let locked = self.pins.get(&reference).or_else(|| {
                            self.pins.values().find(|pin| {
                                pin.url == reference.url && pin.commit == reference.reference
                            })
                        });
                        ensure!(
                            !self.locked || locked.is_some(),
                            "missing Git pin for {}",
                            reference.url
                        );
                        let pin = reference.fetch(self.store, locked)?;
                        self.pins.insert(reference, pin.clone());
                        Source::Git {
                            pin,
                            subdir: dir.into(),
                        }
                    }
                    Spec::Registry(registry, requirement) => {
                        let path = project.registries.get(registry).with_context(|| {
                            format!(
                                "registry '{registry}' is not declared in the root [registries]"
                            )
                        })?;
                        let mut versions = self.versions(registry, path, name, old)?;
                        // Different releases can export different crates. Prefer the
                        // target of this edge over other pins of the same package.
                        if self.update != Some(name)
                            && let Some(prev) = old
                            && let Some(edge) = prev
                                .crates
                                .get(&parent.package.emitted())
                                .and_then(|node| node.dependencies.get(alias))
                            && let Some(i) = versions
                                .iter()
                                .position(|c| c.source == prev.crates[&edge.to].source)
                        {
                            versions[..=i].rotate_right(1);
                        }
                        return Ok(versions
                            .into_iter()
                            .filter(|c| requirement.matches(&c.package.version))
                            .collect());
                    }
                };
                Ok(vec![self.exact(source)?])
            },
        )?;
        // Archive I/O only takes place for the winning closure.
        for node in program.crates.values() {
            if let Source::Registry(pin) = &node.source {
                self.store.unpack(node, pin)?;
                if self
                    .releases
                    .get(&(pin.registry.clone(), node.package.name.clone()))
                    .is_some_and(|list| list.iter().any(|r| r.source == node.source && r.yanked))
                {
                    eprintln!("warning: keeping yanked {node} from Coil.lock");
                }
            }
        }
        Ok((program, conflict))
    }
}
