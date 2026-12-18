use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use anyhow::{Result, ensure};

use super::Candidate;
use crate::graph::{Edge, Node, Program};
use crate::manifest::Request;

#[derive(Default, Clone)]
struct Route {
    packages: Vec<String>,
    crates: Vec<String>,
    reasons: Vec<String>,
}

impl Route {
    fn description(&self) -> String {
        format!(
            "{} ({})",
            self.packages.join(" -> "),
            self.reasons.join(", ")
        )
    }
}

struct Decision {
    package: String,
    selected: usize,
    count: usize,
    conflicts: BTreeSet<String>,
}

#[derive(Debug)]
struct Conflict {
    message: String,
    involved: Vec<String>,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Conflict {}

struct Search<'a, F> {
    alternatives: F,
    patches: &'a BTreeMap<String, Request>,
    preferred: &'a BTreeSet<(&'a str, &'a str)>,
    decisions: Vec<Decision>,
}

/// Replay only the prefix leading to a different decision. Manifest and index
/// reads are memoized by the provider. Failed attempts own no persistent state.
pub fn solve<F>(
    root: &Candidate,
    patches: &BTreeMap<String, Request>,
    preferred: &BTreeSet<(&str, &str)>,
    alternatives: F,
) -> Result<(Program, Option<String>)>
where
    F: FnMut(&Node, &str, &Request, Option<&Request>) -> Result<Vec<Rc<Candidate>>>,
{
    let mut search = Search {
        alternatives,
        patches,
        preferred,
        decisions: Vec::new(),
    };
    let mut first = None;
    loop {
        let failure = match search.attempt(root) {
            Ok(program) => return Ok((program, first)),
            Err(error) => error.downcast::<Conflict>()?,
        };
        let mut involved = BTreeSet::from_iter(failure.involved);
        first.get_or_insert(failure.message);
        while let Some(choice) = search.decisions.last_mut() {
            if involved.contains(&choice.package) {
                // Each alternative may conflict with a different ancestor. Only
                // pass those causes up the trail once all alternatives fail.
                if choice.selected + 1 < choice.count {
                    choice.conflicts.extend(involved);
                    choice.selected += 1;
                    break;
                }
                involved.append(&mut choice.conflicts);
            }
            search.decisions.pop();
        }
        if search.decisions.is_empty() {
            anyhow::bail!("{}", first.unwrap());
        }
    }
}

impl<F> Search<'_, F>
where
    F: FnMut(&Node, &str, &Request, Option<&Request>) -> Result<Vec<Rc<Candidate>>>,
{
    fn attempt(&mut self, root: &Candidate) -> Result<Program> {
        let mut program = Program {
            root: root.package.emitted(),
            crates: BTreeMap::new(),
        };
        let mut paths = BTreeMap::new();
        let mut pending = Vec::new();
        let mut next = 0;
        let add = |program: &mut Program, candidate: &Candidate, pending: &mut Vec<_>| {
            let id = candidate.package.emitted();
            let mut dependencies: Vec<_> = candidate.dependencies.iter().rev().collect();
            dependencies
                .sort_by_key(|(key, _)| self.preferred.contains(&(id.as_str(), key.as_str())));
            pending.extend(
                dependencies
                    .into_iter()
                    .map(|(key, req)| (id.clone(), key.clone(), req.clone())),
            );
            program.crates.insert(
                id,
                Node {
                    package: candidate.package.clone(),
                    source: candidate.source.clone(),
                    dependencies: BTreeMap::new(),
                },
            );
        };
        add(&mut program, root, &mut pending);
        paths.insert(
            program.root.clone(),
            Route {
                packages: vec![root.package.name.clone()],
                crates: vec![program.root.clone()],
                reasons: Vec::new(),
            },
        );
        while let Some((parent, alias, request)) = pending.pop() {
            let expected = request.name(&alias);
            let patch = self.patches.get(expected);
            let mut route = paths[&parent].clone();
            route.packages.push(expected.to_owned());
            route
                .reasons
                .push(format!("{expected} {}", patch.unwrap_or(&request).reason()));
            let options = (self.alternatives)(&program.crates[&parent], &alias, &request, patch)
                .map_err(|e| e.context(route.description()))?;
            if options.is_empty() {
                return Err(Conflict {
                    message: format!("no matching release for {}", route.description()),
                    involved: route.packages,
                }
                .into());
            }
            let choice = if options.len() == 1 {
                0
            } else if let Some(existing) = program.crates.get(&options[0].package.emitted())
                && options
                    .iter()
                    .all(|c| c.package.emitted() == existing.package.emitted())
            {
                // A shared crate has one possible identity. If none matches,
                // let the regular collision diagnostic below explain both paths.
                options
                    .iter()
                    .position(|c| c.source == existing.source && c.package == existing.package)
                    .unwrap_or(0)
            } else {
                if self.decisions.len() == next {
                    self.decisions.push(Decision {
                        package: expected.into(),
                        selected: 0,
                        count: options.len(),
                        conflicts: BTreeSet::new(),
                    });
                }
                next += 1;
                self.decisions[next - 1].selected
            };
            let selected = &options[choice];
            let id = selected.package.emitted();
            if matches!(selected.source, crate::graph::Source::Registry(_)) {
                route
                    .reasons
                    .last_mut()
                    .unwrap()
                    .push_str(&format!(" selected v{}", selected.package.version));
            }
            ensure!(
                selected.package.name == expected,
                "{}: {}/Coil.toml declares package '{}'",
                route.description(),
                selected.source,
                selected.package.name
            );
            if let Some(existing) = program.crates.get(&id) {
                if selected.source != existing.source || selected.package != existing.package {
                    let other = &paths[&id];
                    return Err(Conflict {
                        message: format!(
                            "two packages emit crate '{id}':\n  {}: {existing}\n  {}: {} v{} ({})",
                            other.description(),
                            route.description(),
                            selected.package.name,
                            selected.package.version,
                            selected.source
                        ),
                        involved: other
                            .packages
                            .iter()
                            .cloned()
                            .chain(route.packages)
                            .collect(),
                    }
                    .into());
                }
                if route.crates.contains(&id) {
                    return Err(Conflict {
                        message: format!("dependency cycle: {}", route.packages.join(" -> ")),
                        involved: route.packages,
                    }
                    .into());
                }
            } else {
                ensure!(
                    route.packages.len() <= 128,
                    "dependency path exceeds 128 crates"
                );
                route.crates.push(id.clone());
                paths.insert(id.clone(), route);
                add(&mut program, selected, &mut pending);
            }
            let edge = Edge {
                to: id,
                request,
                patch: patch.cloned(),
            };
            program
                .crates
                .get_mut(&parent)
                .unwrap()
                .dependencies
                .insert(alias, edge);
        }
        program.validate()?;
        Ok(program)
    }
}
