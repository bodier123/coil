//! Compare the actual search with enumeration. The oracle uses bit masks
//! rather than semver, and knows nothing about the search's decision trail.
use semver::{Version, VersionReq};
use std::collections::BTreeMap;
use std::rc::Rc;

use super::{Candidate, solve};
use crate::graph::{Program, Source};
use crate::manifest::{Kind, Package, Request};
use crate::registry::Pin;

type Edges = Vec<(usize, u8)>;

#[derive(Debug)]
struct Case {
    roots: Edges,
    deps: Vec<[Edges; 2]>,
    names: Vec<usize>,
}

impl Case {
    fn check(&self, assignment: usize) -> Option<usize> {
        // Independently compute the reachable set, checking each incoming edge.
        let mut reachable = 0;
        let mut names = 0;
        let mut work = self.roots.clone();
        let mut next = vec![0_usize; self.deps.len()];
        while let Some((package, mask)) = work.pop() {
            let version = (assignment >> package) & 1;
            if mask & (1 << version) == 0 {
                return None;
            }
            if reachable & (1 << package) != 0 {
                continue;
            }
            let name = 1 << self.names[package];
            if names & name != 0 {
                return None;
            }
            names |= name;
            reachable |= 1 << package;
            for &(to, allowed) in &self.deps[package][version] {
                next[package] |= 1 << to;
                work.push((to, allowed));
            }
        }
        // A nonempty graph with no remaining leaf has a directed cycle.
        let mut left = reachable;
        while left != 0 {
            let leaf = (0..next.len()).find(|i| left & (1 << i) != 0 && next[*i] & left == 0)?;
            left &= !(1 << leaf);
        }
        Some(reachable)
    }

    fn solve(&self) -> anyhow::Result<Program> {
        let requests = |edges: &Edges| {
            edges
                .iter()
                .map(|&(i, mask)| {
                    let req = match mask {
                        1 => "=1.0.0",
                        2 => "=2.0.0",
                        3 => "*",
                        _ => unreachable!(),
                    };
                    (
                        format!("p{i}"),
                        Request {
                            registry: Some("local".into()),
                            version: Some(VersionReq::parse(req).unwrap()),
                            ..Request::default()
                        },
                    )
                })
                .collect()
        };
        let root = Candidate {
            package: Package {
                name: "root".into(),
                version: Version::new(1, 0, 0),
                crate_name: None,
                kind: Kind::Bin,
                const_eval: false,
            },
            source: Source::Path(".".into()),
            dependencies: requests(&self.roots),
            yanked: false,
        };
        let prefs = Default::default();
        solve::solve(&root, &BTreeMap::new(), &prefs, |_, name, req, _| {
            let i: usize = name[1..].parse().unwrap();
            Ok((0..2)
                .rev()
                .filter_map(|v| {
                    let version = Version::new(v as u64 + 1, 0, 0);
                    if !req.version.as_ref().unwrap().matches(&version) {
                        return None;
                    }
                    Some(Rc::new(Candidate {
                        package: Package {
                            name: name.into(),
                            version,
                            crate_name: Some(format!("c{}", self.names[i])),
                            kind: Kind::Lib,
                            const_eval: false,
                        },
                        source: Source::Registry(Pin {
                            registry: "local".into(),
                            path: "local".into(),
                            sha256: format!("{:064x}", i * 2 + v),
                        }),
                        dependencies: requests(&self.deps[i][v]),
                        yanked: false,
                    }))
                })
                .collect())
        })
        .map(|(graph, _)| graph)
    }
}

#[test]
fn agrees_with_exhaustive_assignments() {
    let mut seed = 0x21ca_80f1_0522_7123u64;
    let mut random = |max| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % max
    };
    let mut successes = 0;
    for n in 2..=5 {
        for _ in 0..1000 {
            let names = (0..n)
                .map(|i| if random(5) == 0 { random(n) } else { i })
                .collect();
            let mut edges = |rate| {
                let mut result = Vec::new();
                for i in 0..n {
                    if random(rate) == 0 {
                        result.push((i, random(3) as u8 + 1));
                    }
                }
                result
            };
            let deps = (0..n).map(|_| [edges(4), edges(4)]).collect();
            let mut roots = edges(2);
            if roots.is_empty() {
                roots.push((0, 3));
            }
            let case = Case { roots, deps, names };
            let valid = (0..(1 << n))
                .filter_map(|a| case.check(a).map(|set| (a & set, set)))
                .collect::<Vec<_>>();
            let result = case.solve();
            assert_eq!(result.is_ok(), !valid.is_empty(), "{case:?}: {result:?}");
            if let Ok(graph) = result {
                successes += 1;
                let mut assignment = 0;
                let mut selected = 0;
                for (id, node) in &graph.crates {
                    if id == &graph.root {
                        continue;
                    }
                    let i: usize = node.package.name[1..].parse().unwrap();
                    assert_eq!(id, &format!("c{}", case.names[i]));
                    selected |= 1 << i;
                    assignment |= (node.package.version.major as usize - 1) << i;
                }
                assert!(
                    valid.contains(&(assignment, selected)),
                    "{case:?}: {graph:?}"
                );
            }
        }
    }
    assert!((500..3500).contains(&successes));
}
