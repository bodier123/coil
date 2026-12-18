//! Stage only the inputs to this program. Every compiler path below is
//! relative to a fresh working directory, including paths recorded in proofs.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::toolchain::{LIBRARIES, LOGIC, Library, Toolchain, digest};
use super::{Options, Task};
use crate::graph::Program;
use crate::manifest::{Kind, directory};
use crate::store::{self, Store};

pub type Inputs = BTreeMap<String, String>;

#[derive(Default)]
pub struct Source {
    pub root: String,
    pub specs: Vec<String>,
    pub proofs: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Library,
    Binary,
    Tests,
    Harness,
    IoHarness,
}

pub struct Unit {
    pub name: String,
    pub deps: Vec<String>,
    pub standard: Option<Library>,
    pub const_eval: bool,
    pub role: Role,
    pub source: Source,
}

fn copy_inputs(
    dir: &Path,
    work: &Path,
    name: &str,
    kind: Kind,
    checkout: Option<&Path>,
    proved: bool,
    inputs: &mut Inputs,
) -> Result<Source> {
    let mut source = Source::default();
    let mut specs = BTreeSet::new();
    for folder in ["src", "lemmas", "specs", "proofs"] {
        if !proved && folder != "src" {
            continue;
        }
        if folder != "src"
            && matches!(fs::symlink_metadata(dir.join(folder)), Err(e) if e.kind()==ErrorKind::NotFound)
        {
            inputs.insert(format!("{name}/{folder}"), "absent".into());
            continue;
        }
        let mut files = store::files(&directory(dir, folder)?, checkout)?;
        // Rattle assigns source locations to AnTT files in argument order.
        if folder != "src" {
            files.sort_unstable();
        }
        let path = format!("crates/{name}/{folder}");
        inputs.insert(
            format!("{name}/{folder}"),
            store::snapshot(&files, Some(&work.join(&path)))?,
        );
        if folder == "src" {
            continue;
        }

        for (file, _) in files {
            ensure!(
                file.ends_with(".antt") && !file.contains('='),
                "expected an AnTT file at {folder}/{file}"
            );
            let assignment = format!("{file}={path}/{file}");
            let entry = match folder {
                "proofs" => {
                    source.proofs.push(assignment.clone());
                    if file != "Impls.antt" && !file.starts_with("Impls/") {
                        continue;
                    }
                    format!("../proofs/{assignment}")
                }
                "lemmas" => format!("Lemmas/{assignment}"),
                _ => assignment,
            };
            let (key, _) = entry.split_once('=').unwrap();
            ensure!(specs.insert(key.to_owned()), "duplicate spec {key}");
            source.specs.push(entry);
        }
    }
    let stem = if kind == Kind::Bin { "main" } else { "lib" };
    let root = format!("crates/{name}/src/{stem}");
    let rt = work.join(format!("{root}.rt")).is_file();
    let rs = work.join(format!("{root}.rs")).is_file();
    ensure!(
        rt != rs,
        "expected exactly one of src/{stem}.rt or src/{stem}.rs"
    );
    source.root = format!("{root}.{}", if rt { "rt" } else { "rs" });
    Ok(source)
}

// KnownLogic hashes the length followed by the NUL-terminated file contents,
// in the lexical order of the paths in each library's file list.
fn stage_logic(toolchain: &Toolchain, work: &Path, inputs: &mut Inputs) -> Result<()> {
    let mut list = String::new();
    for &(name, folder) in LOGIC {
        let mut files = store::files(&toolchain.module.join(folder), toolchain.module.parent())
            .with_context(|| format!("cannot read Rattle logic {name} from {folder}"))?;
        files.retain(|(path, _)| path.ends_with(".antt"));
        files.sort_unstable();
        ensure!(!files.is_empty(), "empty Rattle logic library {name}");
        let mut data = Vec::new();
        let target = work.join("logic").join(name);
        for (path, file) in &files {
            ensure!(
                !path.contains(char::is_whitespace),
                "invalid logic path {path:?}"
            );
            let bytes = fs::read(file)?;
            let output = target.join(path);
            fs::create_dir_all(output.parent().unwrap())?;
            fs::write(output, &bytes)?;
            data.extend_from_slice(&bytes);
            data.push(0);
        }
        let hash = Sha256::new()
            .chain_update((data.len() as u64).to_le_bytes())
            .chain_update(&data)
            .finalize();
        write!(list, "{name} {}", hex::encode(hash))?;
        for (path, _) in files {
            write!(list, " {path}")?;
        }
        list.push('\n');
        if name == LOGIC[LOGIC.len() - 2].0 {
            fs::write(work.join("logic/base.hashes"), &list)?;
        }
    }
    fs::write(work.join("logic/linux.hashes"), &list)?;
    inputs.insert("Rattle logic".into(), hex::encode(Sha256::digest(&list)));
    Ok(())
}

fn order<'a>(
    program: &'a Program,
    name: &'a str,
    seen: &mut BTreeSet<&'a str>,
    result: &mut Vec<&'a str>,
) {
    if !seen.insert(name) {
        return;
    }
    for edge in program.crates[name].dependencies.values() {
        order(program, &edge.to, seen, result);
    }
    result.push(name);
}

pub fn stage(
    work: &Path,
    toolchain: &Toolchain,
    program: &Program,
    store: &Store<'_>,
    options: &Options,
    inputs: &mut Inputs,
) -> Result<Vec<Unit>> {
    let proved = !options.unproved;
    let mut units = Vec::new();
    for lib in LIBRARIES {
        let dir = toolchain.module.join("library").join(lib.name);
        let source = copy_inputs(
            &dir,
            work,
            lib.name,
            Kind::Lib,
            toolchain.module.parent(),
            proved,
            inputs,
        )
        .with_context(|| format!("staging Rattle library {}", lib.name))?;
        units.push(Unit {
            name: lib.name.into(),
            deps: lib.deps.iter().map(|s| s.to_string()).collect(),
            standard: Some(lib),
            const_eval: lib.const_eval,
            role: Role::Library,
            source,
        });
    }

    let test = matches!(options.task, Task::Test);
    let mut names = Vec::new();
    order(program, &program.root, &mut BTreeSet::new(), &mut names);
    for name in names {
        let node = &program.crates[name];
        let dir = node.source.directory(store)?;
        let source = copy_inputs(&dir, work, name, node.package.kind, None, proved, inputs)
            .with_context(|| format!("staging {node}"))?;
        let mut deps = vec!["core".into(), "std".into()];
        let others: BTreeSet<_> = node.dependencies.values().map(|d| d.to.clone()).collect();
        deps.extend(others);
        let role = if test && name == program.root {
            Role::Tests
        } else if node.package.kind == Kind::Lib {
            Role::Library
        } else {
            Role::Binary
        };
        inputs.insert(format!("{name}/dependencies"), deps.join(","));
        inputs.insert(
            format!("{name}/const-eval"),
            node.package.const_eval.to_string(),
        );
        units.push(Unit {
            name: name.into(),
            deps,
            standard: None,
            const_eval: node.package.const_eval,
            role,
            source,
        });
    }
    if proved {
        stage_logic(toolchain, work, inputs)?;
    }
    if test {
        toolchain.tests(work)?;
        for (file, path) in store::files(&work.join("harness"), None)? {
            inputs.insert(format!("harness/{file}"), digest(&path)?);
        }
        for (role, file, stem) in [
            (Role::Harness, "plain", "coil_tests"),
            (Role::IoHarness, "with_io", "coil_io_tests"),
        ] {
            let mut name = stem.to_owned();
            while program.crates.contains_key(&name) {
                name.push('_');
            }
            let mut source = Source {
                root: format!("harness/{file}.rt"),
                ..Source::default()
            };
            if role == Role::IoHarness {
                source
                    .proofs
                    .push("Lib.antt=harness/proofs/Lib.antt".into());
            }
            units.push(Unit {
                name,
                deps: vec!["core".into(), program.root.clone(), "std".into()],
                standard: None,
                const_eval: false,
                role,
                source,
            });
        }
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn stages_the_bytes_it_hashes_and_maps_specs() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut inputs = Inputs::new();
        for path in [
            "src/main.rt",
            "specs/Lib.antt",
            "proofs/Impls.antt",
            "proofs/Impls/A.antt",
            "proofs/Lib.antt",
            "lemmas/A.antt",
        ] {
            let file = dir.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "before").unwrap();
        }
        let source = copy_inputs(
            dir.path(),
            work.path(),
            "app",
            Kind::Bin,
            None,
            true,
            &mut inputs,
        )
        .unwrap();
        fs::write(dir.path().join("src/main.rt"), "after").unwrap();
        assert_eq!(fs::read(work.path().join(&source.root)).unwrap(), b"before");
        assert_eq!(
            inputs["app/src"],
            store::digest_tree(&work.path().join("crates/app/src"), None).unwrap()
        );
        assert_ne!(
            inputs["app/src"],
            store::digest_tree(&dir.path().join("src"), None).unwrap()
        );
        assert_eq!(source.proofs.len(), 3);
        assert!(source.proofs[1].starts_with("Impls/A.antt="));
        assert_eq!(source.specs.len(), 4);
        assert!(
            source
                .specs
                .iter()
                .any(|a| a.starts_with("../proofs/Impls/A.antt="))
        );
        assert!(source.specs.iter().any(|a| a.starts_with("Lemmas/A.antt=")));
    }

    #[test]
    fn only_the_toolchain_can_use_contained_file_links() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.rt");
        fs::write(&file, "input").unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        symlink(&file, src.join("module.rt")).unwrap();
        assert!(store::files(&src, None).is_err());
        assert!(store::files(&src, Some(&src)).is_err());
        assert_eq!(store::files(&src, Some(dir.path())).unwrap().len(), 1);
    }
}
