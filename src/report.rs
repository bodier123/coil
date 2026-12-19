use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;
use std::io::{self, Write as _};

use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::graph::{Edge, Node, Program, Source};
use crate::lock::Lock;

fn print(text: &str) -> Result<()> {
    match io::stdout().lock().write_all(text.as_bytes()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

pub fn json(mut value: Value) -> Result<()> {
    value["version"] = json!(1);
    print(&format!("{value}\n"))
}

#[derive(Serialize)]
struct Path<'a> {
    path: Vec<&'a str>,
    alias: Option<&'a str>,
    edge: Option<&'a Edge>,
}

#[derive(Serialize)]
struct Explanation<'a> {
    program: &'a str,
    #[serde(rename = "crate")]
    id: &'a str,
    node: &'a Node,
    paths: Vec<Path<'a>>,
}

// Keep one shortest path per incoming edge. All paths through a chain of
// diamonds would be exponential, even though its lock is small.
fn explain<'a>(member: &'a str, graph: &'a Program, target: &str) -> Vec<Explanation<'a>> {
    let mut matches = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut pending = VecDeque::from([(
        &graph.root,
        Path {
            path: vec![member],
            alias: None,
            edge: None,
        },
    )]);
    while let Some((id, route)) = pending.pop_front() {
        let node = &graph.crates[id];
        if seen.insert(id) {
            for (alias, edge) in &node.dependencies {
                let mut path = route.path.clone();
                path.push(&graph.crates[&edge.to].package.name);
                pending.push_back((
                    &edge.to,
                    Path {
                        path,
                        alias: Some(alias),
                        edge: Some(edge),
                    },
                ));
            }
        }
        if node.package.name == target || id == target {
            matches
                .entry(id)
                .or_insert_with(|| Explanation {
                    program: member,
                    id,
                    node,
                    paths: Vec::new(),
                })
                .paths
                .push(route);
        }
    }
    matches.into_values().collect()
}

pub fn query(lock: &Lock, package: Option<&str>, why: Option<&str>, machine: bool) -> Result<()> {
    let programs = lock
        .programs
        .iter()
        .filter(|(name, _)| package.is_none_or(|p| *name == p));
    let Some(name) = why else {
        if machine {
            return json(json!({ "programs": programs.collect::<BTreeMap<_, _>>() }));
        }
        for (_, program) in programs {
            print(&program.tree())?;
        }
        return Ok(());
    };
    crate::manifest::check_name(name)?;
    let found: Vec<_> = programs
        .flat_map(|(member, graph)| explain(member, graph, name))
        .collect();
    ensure!(
        !found.is_empty(),
        "no package or crate named '{name}' in the selected programs"
    );
    if machine {
        return json(json!({ "matches": found }));
    }
    let mut out = String::new();
    for explanation in found {
        let node = explanation.node;
        write!(out, "{node}")?;
        if explanation.id != node.package.name {
            write!(out, " emits '{}'", explanation.id)?;
        }
        out.push('\n');
        for route in explanation.paths {
            write!(out, "  {}", route.path.join(" -> "))?;
            if let Some(edge) = route.edge {
                write!(out, " ({}", edge.request.reason())?;
                if let Some(patch) = &edge.patch {
                    write!(out, ", patched to {}", patch.reason())?;
                }
                out.push(')');
            }
            out.push('\n');
        }
    }
    print(&out)
}

#[derive(Serialize)]
struct Change<'a> {
    program: &'a str,
    #[serde(rename = "crate")]
    id: &'a str,
    before: Option<&'a Node>,
    after: Option<&'a Node>,
    reason: String,
}

fn changes<'a>(old: &'a Lock, new: &'a Lock, requested: &str) -> Vec<Change<'a>> {
    let mut changes = Vec::new();
    for (name, program) in &new.programs {
        let before = &old.programs[name];
        let mut incoming = BTreeMap::new();
        let mut requested_pins = BTreeSet::new();
        for parent in program.crates.values() {
            if parent.package.name == requested
                && let Source::Git { pin, .. } = &parent.source
            {
                requested_pins.insert(pin);
            }
            for edge in parent.dependencies.values() {
                incoming
                    .entry(&edge.to)
                    .or_insert_with(Vec::new)
                    .push((&parent.package.name, edge.effective()));
            }
        }
        let ids: BTreeSet<_> = program.crates.keys().chain(before.crates.keys()).collect();
        for id in ids {
            let prev = before.crates.get(id);
            let next = program.crates.get(id);
            if prev
                .zip(next)
                .is_some_and(|(a, b)| a.source == b.source && a.package == b.package)
            {
                continue;
            }
            let reason = match next {
                Some(node) if node.package.name == requested => "requested".to_owned(),
                Some(Node {
                    source: Source::Git { pin, .. },
                    ..
                }) if requested_pins.contains(pin) => {
                    format!("shares a Git revision with {requested}")
                }
                None => "no longer needed".to_owned(),
                // Prefer a requirement that actually excludes the old version
                // over a less restrictive parent that also uses the crate.
                Some(_) => incoming
                    .get(id)
                    .into_iter()
                    .flatten()
                    .max_by_key(|(_, request)| {
                        prev.is_some_and(|old| {
                            request
                                .version
                                .as_ref()
                                .is_some_and(|req| !req.matches(&old.package.version))
                        })
                    })
                    .map(|(parent, request)| format!("required by {parent} ({})", request.reason()))
                    .unwrap_or_else(|| "required".to_owned()),
            };
            changes.push(Change {
                program: name,
                id,
                before: prev,
                after: next,
                reason,
            });
        }
    }
    changes
}

pub fn update(
    old: &Lock,
    new: &Lock,
    name: &str,
    rejected: &BTreeMap<String, String>,
    dry_run: bool,
    machine: bool,
) -> Result<()> {
    let changes = changes(old, new, name);
    if machine {
        return json(json!({ "dry_run": dry_run, "changes": changes, "rejected": rejected }));
    }
    let mut out = String::new();
    let mut last = None;
    for change in changes {
        if new.programs.len() > 1 && last != Some(change.program) {
            writeln!(out, "{}", change.program)?;
            last = Some(change.program);
        }
        match (change.before, change.after) {
            (Some(prev), Some(next)) => write!(out, "  {prev} -> {next}")?,
            (None, Some(next)) => write!(out, "  + {next}")?,
            (Some(prev), None) => write!(out, "  - {prev}")?,
            _ => unreachable!(),
        }
        writeln!(out, " ({})", change.reason)?;
    }
    if out.is_empty() {
        out.push_str("No changes\n");
    }
    print(&out)
}
