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
    parent: String,
    alias: String,
    options: Vec<Rc<Candidate>>,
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
                if choice.selected + 1 < choice.options.len() {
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
    fn collision_causes(
        &self,
        id: &str,
        first: &Route,
        second: &Route,
        request: &Request,
    ) -> Vec<String> {
        let (a, left) = first.packages.split_last().unwrap();
        let (b, right) = second.packages.split_last().unwrap();
        // If every release of wire ^2 still emits wire and the other
        // parent needs ^1, retry the parents directly. A release that
        // changes its crate name could instead let both versions coexist.
        let can_share = |candidate: &Candidate| {
            a == b
                && request
                    .version
                    .as_ref()
                    .is_none_or(|req| req.matches(&candidate.package.version))
        };
        let can_move = self
            .decisions
            .iter()
            .filter(|d| &d.package == a || &d.package == b)
            .flat_map(|d| &d.options)
            .any(|c| can_share(c) || c.package.emitted() != id);
        let mut involved: Vec<_> = left.iter().chain(right).cloned().collect();
        if can_move {
            involved.extend([a.clone(), b.clone()]);
        }
        involved
    }

    fn choose(
        &mut self,
        program: &Program,
        parent: &str,
        alias: &str,
        request: &Request,
        route: &Route,
        next: &mut usize,
    ) -> Result<Rc<Candidate>> {
        // A retained decision has the same incoming edge and prefix.
        // Filter its version range once, even if many releases conflict.
        if let Some(choice) = self.decisions.get(*next)
            && choice.parent == parent
            && choice.alias == alias
        {
            *next += 1;
            return Ok(choice.options[choice.selected].clone());
        }
        let expected = request.name(alias);
        let patch = self.patches.get(expected);
        let mut options = (self.alternatives)(&program.crates[parent], alias, request, patch)
            .map_err(|e| e.context(route.description()))?;
        // A source replacement still has to meet the parent's declared range.
        let mut proposed = None;
        if patch.is_some()
            && let Some(range) = &request.version
        {
            if options.len() == 1 {
                proposed = Some(options[0].package.version.clone());
            }
            options.retain(|candidate| range.matches(&candidate.package.version));
        }
        let Some(first) = options.first().cloned() else {
            let message = match proposed {
                Some(version) => format!(
                    "{}: patched {expected} v{version} does not satisfy {}",
                    route.description(),
                    request.reason()
                ),
                None => format!("no matching release for {}", route.description()),
            };
            return Err(Conflict {
                message,
                involved: route.packages.clone(),
            }
            .into());
        };
        if options.len() == 1 {
            return Ok(first);
        }
        if let Some(existing) = program.crates.get(&first.package.emitted())
            && options
                .iter()
                .all(|c| c.package.emitted() == existing.package.emitted())
        {
            // A shared crate has one possible identity. If none matches,
            // let the regular collision diagnostic below explain both paths.
            return Ok(options
                .into_iter()
                .find(|c| c.source == existing.source && c.package == existing.package)
                .unwrap_or(first));
        }
        debug_assert_eq!(*next, self.decisions.len());
        self.decisions.push(Decision {
            package: expected.into(),
            parent: parent.into(),
            alias: alias.into(),
            selected: 0,
            options,
            conflicts: BTreeSet::new(),
        });
        *next += 1;
        Ok(first)
    }

    fn attempt(&mut self, root: &Candidate) -> Result<Program> {
        let mut program = Program {
            root: root.package.emitted(),
            crates: BTreeMap::new(),
        };
        let mut paths = BTreeMap::new();
        let mut pending = Vec::new();
        let mut next = 0;
        let preferred = self.preferred;
        let add = |program: &mut Program, candidate: &Candidate, pending: &mut Vec<_>| {
            let id = candidate.package.emitted();
            let mut dependencies: Vec<_> = candidate.dependencies.iter().rev().collect();
            dependencies.sort_by_key(|(key, _)| preferred.contains(&(id.as_str(), key.as_str())));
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
            let mut reason = format!("{expected} {}", request.reason());
            if let Some(replacement) = patch {
                reason.push_str(&format!(" patched to {}", replacement.reason()));
            }
            route.reasons.push(reason);
            let selected = self.choose(&program, &parent, &alias, &request, &route, &mut next)?;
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
                        involved: self.collision_causes(&id, other, &route, &request),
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
                add(&mut program, &selected, &mut pending);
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
