use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::graph::{Node, Program};
use crate::manifest::{Kind, directory};
use crate::store::{Store, digest_tree};

use super::{Options, Task};

const MODULE: &str = r#"bazel_dep(name = "rattle")
local_path_override(module_name = "rattle", path = "toolchain")
"#;

pub type Inputs = BTreeMap<String, String>;

/// Bazel labels are derived only from validated crate names. Neither aliases
/// nor paths from manifests can become Starlark expressions.
fn rule(name: &str, node: &Node, options: &Options, harness: bool) -> String {
    let kind = match node.package.kind {
        Kind::Lib => "rattle_library",
        Kind::Bin => "rattle_binary",
    };
    let deps: BTreeSet<_> = node
        .dependencies
        .values()
        .map(|e| format!("//crates/{0}:{0}", e.to))
        .collect();
    let mut deps = deps.into_iter().collect::<Vec<_>>();
    deps.push("@rattle//library/std".into());
    let proved = if options.unproved {
        ",\n    proved = False"
    } else {
        ""
    };
    let opt = if options.release {
        ",\n    o3 = True"
    } else {
        ""
    };
    let flags = if node.package.kind == Kind::Bin {
        opt
    } else {
        ""
    };
    let constants = if node.package.const_eval {
        ",\n    const_eval = True"
    } else {
        ""
    };
    let load = if harness { ", \"rattle_test\"" } else { "" };
    let mut text = format!(
        r#"load("@rattle//bazel:rules.bzl", "{kind}"{load})

{kind}(
    name = "{name}",
    deps = {deps:?}{constants}{proved}{flags},
)
"#
    );
    if harness {
        text += &format!(
            r#"
rattle_test(
    name = "{name}_test",
    crate = ":{name}"{proved}{opt},
)
"#
        );
    }
    text
}

fn copy_inputs(source: &Path, dest: &Path, name: &str, inputs: &mut Inputs) -> Result<()> {
    for folder in ["src", "specs", "proofs", "lemmas"] {
        match fs::symlink_metadata(source.join(folder)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && folder != "src" => continue,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("cannot open {}", source.join(folder).display()));
            }
            Ok(_) => (),
        }
        let from = directory(source, folder)?;
        let into = dest.join(folder);
        let digest = digest_tree(&from, Some(&into))?;
        // An input named BUILD would introduce an untrusted Bazel subpackage
        // and silently change the set of files found by native.glob.
        let mut dirs = vec![into];
        while let Some(dir) = dirs.pop() {
            if !dir.try_exists()? {
                continue;
            }
            for item in fs::read_dir(dir)? {
                let entry = item?;
                ensure!(
                    !matches!(entry.file_name().to_str(), Some("BUILD" | "BUILD.bazel")),
                    "{name}: Bazel package files are not allowed under {folder}/"
                );
                if entry.file_type()?.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
        inputs.insert(format!("{name}/{folder}"), digest);
    }
    Ok(())
}

/// Stage complete copies before handing the graph to Bazel. The workspace
/// location stays stable between invocations for Bazel's incremental cache.
pub fn generate(
    build: &Path,
    toolchain: &Path,
    program: &Program,
    store: &Store<'_>,
    options: &Options,
    inputs: &mut Inputs,
) -> Result<PathBuf> {
    let stage = tempfile::tempdir_in(build)?;
    let project = stage.path();
    fs::write(project.join("MODULE.bazel"), MODULE)?;
    fs::copy(
        toolchain.join("MODULE.bazel.lock"),
        project.join("MODULE.bazel.lock"),
    )?;
    fs::copy(
        toolchain.join(".bazelversion"),
        project.join(".bazelversion"),
    )?;
    for file in ["MODULE.bazel", "MODULE.bazel.lock"] {
        inputs.insert(file.into(), super::digest(&project.join(file))?);
    }
    symlink(toolchain, project.join("toolchain"))?;

    for (name, node) in &program.crates {
        let src = node.source.directory(store)?;
        let dest = project.join("crates").join(name);
        fs::create_dir_all(&dest)?;
        copy_inputs(&src, &dest, name, inputs).with_context(|| format!("staging {node}"))?;
        let stem = if node.package.kind == Kind::Bin {
            "main"
        } else {
            "lib"
        };
        let exists = |ext| dest.join(format!("src/{stem}.{ext}")).is_file();
        ensure!(
            exists("rt") != exists("rs"),
            "{node}: expected exactly one of src/{stem}.rt or src/{stem}.rs"
        );
        let harness = name == &program.root && matches!(options.task, Task::Test);
        let text = rule(name, node, options, harness);
        inputs.insert(
            format!("{name}/BUILD.bazel"),
            hex::encode(Sha256::digest(&text)),
        );
        fs::write(dest.join("BUILD.bazel"), text)?;
    }
    let path = build.join("project");
    if path.try_exists()? {
        directory(build, "project")?;
        let old = tempfile::tempdir_in(build)?;
        fs::rename(&path, old.path().join("previous"))?;
        if let Err(error) = fs::rename(project, &path) {
            fs::rename(old.path().join("previous"), &path)?;
            return Err(error.into());
        }
    } else {
        fs::rename(project, &path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Lock;

    #[test]
    fn flags_affect_the_right_rules() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/diamond");
        let lock = Lock::read(&fixture).unwrap().unwrap();
        let crates = &lock.programs["demo"].crates;
        let mut options = Options::default();
        let binary = rule("demo", &crates["demo"], &options, false);
        assert!(!binary.contains("proved = False") && !binary.contains("o3 = True"));
        assert!(binary.contains("//crates/client:client"));
        assert!(binary.contains("//crates/parser:parser"));
        options.release = true;
        let harness = rule("wire", &crates["wire"], &options, true);
        assert!(harness.contains("rattle_test("));
        assert_eq!(harness.matches("o3 = True").count(), 1);
        options.unproved = true;
        let fast = rule("demo", &crates["demo"], &options, true);
        assert_eq!(fast.matches("proved = False").count(), 2);
    }

    #[test]
    fn staging_keeps_the_bytes_hashed_before_an_edit() {
        let source = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        for path in [
            "src/main.rt",
            "proofs/Lib.antt",
            "specs/Lib.antt",
            "lemmas/Lib.antt",
        ] {
            let file = source.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "before").unwrap();
        }
        let mut inputs = Inputs::new();
        copy_inputs(source.path(), dest.path(), "app", &mut inputs).unwrap();
        fs::write(source.path().join("src/main.rt"), "after").unwrap();
        assert_eq!(
            fs::read(dest.path().join("src/main.rt")).unwrap(),
            b"before"
        );
        assert_eq!(inputs.len(), 4);
        assert_eq!(
            inputs["app/src"],
            digest_tree(&dest.path().join("src"), None).unwrap()
        );
        assert_ne!(
            inputs["app/src"],
            digest_tree(&source.path().join("src"), None).unwrap()
        );
    }

    #[test]
    fn rejects_hidden_bazel_packages_and_links() {
        for name in ["BUILD.bazel", "BUILD", "link"] {
            let source = tempfile::tempdir().unwrap();
            let dest = tempfile::tempdir().unwrap();
            let dir = source.path().join("src/module");
            fs::create_dir_all(&dir).unwrap();
            if name == "link" {
                symlink(dest.path(), dir.join(name)).unwrap();
            } else {
                fs::write(dir.join(name), "invalid").unwrap();
            }
            assert!(copy_inputs(source.path(), dest.path(), "app", &mut Inputs::new()).is_err());
        }
    }
}
