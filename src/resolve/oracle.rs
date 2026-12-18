//! Compare the actual search with enumeration. The oracle uses bit masks
//! rather than semver, and knows nothing about the search's decision trail.
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, BTreeSet};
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
    names: Vec<[usize; 2]>,
}

impl Case {
    // Each bit stands for a release. Two releases of one package can
    // coexist if they emit different names. Given a subset, start with its
    // leaves and include every release whose requirements are already met.
    // A cycle without a way out is never added to this set.
    fn possible(&self, subset: u16) -> bool {
        let mut names = 0u16;
        let mut pending = subset;
        while pending != 0 {
            let bit = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let name = 1 << self.names[bit / 2][bit % 2];
            if names & name != 0 {
                return false;
            }
            names |= name;
        }
        let satisfied = |edges: &Edges, built: u16| {
            edges
                .iter()
                .all(|&(i, mask)| built & ((mask as u16) << (i * 2)) != 0)
        };
        let mut built = 0;
        loop {
            let old = built;
            let mut pending = subset & !built;
            while pending != 0 {
                let bit = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                if satisfied(&self.deps[bit / 2][bit % 2], built) {
                    built |= 1 << bit;
                }
            }
            if old == built {
                return satisfied(&self.roots, built);
            }
        }
    }

    fn check_solution(&self, graph: &Program) {
        let mut seen = BTreeSet::new();
        let mut pending = vec![(&graph.root, &self.roots)];
        let mut children = BTreeMap::new();
        while let Some((id, required)) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let edges = &graph.crates[id].dependencies;
            assert_eq!(edges.len(), required.len());
            let mut direct = BTreeSet::new();
            for &(i, mask) in required {
                let package = format!("p{i}");
                let target = &edges[&package].to;
                let child = &graph.crates[target].package;
                let v = child.version.major as usize - 1;
                assert_eq!(child.name, package);
                assert_ne!(mask & (1 << v), 0);
                assert_eq!(target, &format!("c{}", self.names[i][v]));
                direct.insert(target);
                pending.push((target, &self.deps[i][v]));
            }
            children.insert(id, direct);
        }
        assert_eq!(seen.len(), graph.crates.len());
        while !children.is_empty() {
            let leaf = *children
                .iter()
                .find(|(_, edges)| edges.is_empty())
                .expect("cycle in solution")
                .0;
            children.remove(leaf);
            for edges in children.values_mut() {
                edges.remove(leaf);
            }
        }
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
                            crate_name: Some(format!("c{}", self.names[i][v])),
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
                .map(|i| {
                    let first = if random(5) == 0 { random(n) } else { i };
                    [first, if random(4) == 0 { random(n * 2) } else { first }]
                })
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
            let possible = (0..(1 << (2 * n))).any(|subset| case.possible(subset));
            let result = case.solve();
            assert_eq!(result.is_ok(), possible, "{case:?}: {result:?}");
            if let Ok(graph) = result {
                successes += 1;
                case.check_solution(&graph);
            }
        }
    }
    assert!((500..3500).contains(&successes));
}
