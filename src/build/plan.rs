//! Lower one resolved program to Rattle CLI steps. Rattle checks a library
//! with typing, a binary with verdict, and the test variant of each crate
//! with its own theorem. Only an explicitly unproved build uses object/link.
use std::collections::BTreeSet;

use super::Options;
use super::inputs::{Role, Unit};
use super::toolchain::LOGIC;

#[derive(Debug)]
pub struct Action {
    pub step: &'static str,
    pub name: String,
    pub args: Vec<String>,
    // Source fingerprints and the earlier outputs this command reads.
    pub inputs: BTreeSet<String>,
    pub outputs: Vec<String>,
    pub allow_empty: bool,
}

fn output(name: &str, ext: &str) -> String {
    format!("out/{name}.{ext}")
}

impl Action {
    fn new(step: &'static str, name: &str, path: String) -> Self {
        Self {
            step,
            name: name.into(),
            args: vec![
                "--crate-name".into(),
                name.into(),
                "--output".into(),
                path.clone(),
            ],
            inputs: BTreeSet::new(),
            outputs: vec![path],
            allow_empty: false,
        }
    }

    fn flag(&mut self, word: &str) {
        self.args.push(word.into());
    }
    fn option(&mut self, key: &str, value: &str) {
        self.flag(key);
        self.flag(value);
    }

    fn read(&mut self, path: String) {
        self.inputs.insert(path.clone());
        self.args.push(path);
    }

    fn logic(&mut self) {
        let full = matches!(self.step, "logic" | "verdict");
        self.inputs.insert("Rattle logic".into());
        self.option(
            "--logic-hashes",
            if full {
                "logic/linux.hashes"
            } else {
                "logic/base.hashes"
            },
        );
        if self.step != "logic" {
            self.flag("--checked-logic");
            self.read("out/logic".into());
        }
        let count = if full { LOGIC.len() } else { LOGIC.len() - 1 };
        for &(name, _) in &LOGIC[..count] {
            self.option("--logic", &format!("{name}=logic/{name}"));
        }
    }

    fn io_tests(&mut self, unit: &Unit) {
        if unit.role == Role::IoHarness {
            self.allow_empty = true;
            for name in &unit.deps {
                self.flag("--if-io-tests");
                self.read(output(name, "rti"));
            }
        }
    }
}

impl Unit {
    fn action(&self, step: &'static str, ext: &str) -> Action {
        let mut action = Action::new(step, &self.name, output(&self.name, ext));
        if self.standard.is_some() && step != "contracts" {
            action.option("--library-crates", &self.name);
        }
        if self.role == Role::Tests {
            action.flag("--tests");
        }
        action
    }

    fn source_step(&self, step: &'static str, ext: &str) -> Action {
        let mut action = self.action(step, ext);
        let proof = matches!(step, "contracts" | "theorem");
        if proof {
            action.logic();
        }
        for name in &self.deps {
            action.flag("--interface");
            action.read(output(name, "rti"));
        }
        if !proof || self.const_eval {
            for name in &self.deps {
                action.flag("--codegen-interface");
                action.read(output(name, "rtc"));
            }
        }
        if matches!(self.role, Role::Harness | Role::IoHarness) {
            action.inputs.insert(self.source.root.clone());
            action.inputs.insert("harness/protocol.rt".into());
            if proof && self.role == Role::IoHarness {
                action.inputs.insert("harness/proofs/Lib.antt".into());
            }
        } else {
            action.inputs.insert(format!("{}/src", self.name));
            if proof {
                for folder in ["specs", "proofs", "lemmas"] {
                    action.inputs.insert(format!("{}/{folder}", self.name));
                }
            }
        }
        action
    }

    fn frontend(&self, actions: &mut Vec<Action>) {
        if self.role == Role::Tests {
            let mut list = self.source_step("test-list", "test-list");
            list.flag(&self.source.root);
            actions.push(list);
        }
        let mut steps = vec![("bodies", "rtb", "--export-output", "rtg")];
        if self.shared() {
            steps.insert(0, ("interface", "rti", "--codegen-output", "rtc"));
        }
        for (step, ext, option, extra) in steps {
            let mut action = self.source_step(step, ext);
            let file = output(&self.name, extra);
            action.option(option, &file);
            action.outputs.push(file);
            action.flag(&self.source.root);
            actions.push(action);
        }
    }

    fn shared(&self) -> bool {
        matches!(self.role, Role::Library | Role::Tests)
    }

    fn proof(&self, below: &[&Unit], step: &'static str, ext: &str) -> Action {
        let mut action = self.source_step(step, ext);
        let contracts = step == "contracts";
        let test_variant = ext == "tests.theorem";
        if test_variant {
            action.flag("--tests");
            // Rattle writes an empty file if there is no additional test code.
            action.allow_empty = true;
        }
        for dep in below {
            if dep.standard.is_some() || self.deps.contains(&dep.name) {
                action.flag("--contracts");
                action.read(output(&dep.name, "contracts"));
            }
        }
        let reuse_contracts = self.shared() && !contracts && !test_variant;
        if reuse_contracts {
            action.flag("--contracts");
            action.read(output(&self.name, "contracts"));
        }
        if let Some(depth) = self.standard.and_then(|lib| lib.type_depth) {
            action.option("--max-type-depth", &depth.to_string());
        }
        if contracts {
            let libraries: Vec<_> = below
                .iter()
                .filter_map(|u| u.standard)
                .chain(self.standard)
                .map(|lib| lib.name)
                .collect();
            if !libraries.is_empty() {
                action.option("--library-crates", &libraries.join(","));
            }
            for suffix in ["below", "layouts", "records"] {
                action
                    .outputs
                    .push(format!("{}.{suffix}", action.outputs[0]));
            }
        } else {
            if let Some(lib) = self.standard {
                for module in lib.excluded {
                    action.option("--unproved-module", module);
                }
                if !test_variant {
                    action.flag("--sliced");
                }
            }
            for path in &self.source.proofs {
                action.option("--antt", path);
            }
            action.io_tests(self);
        }
        if !reuse_contracts {
            let flag = if contracts { "--antt" } else { "--spec" };
            for path in &self.source.specs {
                action.option(flag, path);
            }
        }
        action.flag(&self.source.root);
        action
    }

    fn prove(&self, below: &[&Unit], actions: &mut Vec<Action>) {
        if self.shared() {
            actions.push(self.proof(below, "contracts", "contracts"));
        }
        actions.push(self.proof(below, "theorem", "theorem"));
        if self.role == Role::Library {
            let mut action = self.action("typing", "typing");
            action.logic();
            if self.standard.is_some() {
                action.flag("--sliced");
            }
            for dep in below {
                action.flag("--contracts");
                action.read(output(&dep.name, "contracts"));
            }
            action.read(output(&self.name, "theorem"));
            actions.push(action);
        }
        if matches!(self.role, Role::Library | Role::Binary) {
            actions.push(self.proof(below, "theorem", "tests.theorem"));
        }
    }

    fn object(&self, below: &[&Unit], release: bool) -> Action {
        let mut action = self.action("object", "rto");
        if release {
            action.flag("-O3");
        }
        action.read(output(&self.name, "rtb"));
        for dep in below {
            action.read(output(&dep.name, if release { "rtb" } else { "rtg" }));
        }
        action
    }

    fn link(&self, below: &[&Unit], options: &Options) -> Action {
        let units = below.iter().copied().chain([self]);
        if options.unproved {
            let mut action = self.action("link", "unproved");
            action.flag("--unproved");
            for unit in units {
                action.read(output(&unit.name, "rto"));
            }
            return action;
        }

        let mut action = self.action("verdict", "verdict");
        action.logic();
        if options.release {
            action.flag("-O3");
        }
        action.io_tests(self);
        for unit in units.clone() {
            action.flag("--bodies");
            action.read(output(&unit.name, "rtb"));
        }
        for unit in units {
            // A verdict type-checks its own slice of the standard library.
            let typed = unit.role == Role::Library && unit.standard.is_none();
            action.read(output(&unit.name, if typed { "typing" } else { "theorem" }));
        }
        action
    }
}

pub struct Plan {
    pub actions: Vec<Action>,
    pub executables: Vec<String>,
    pub test_list: Option<String>,
}

impl Plan {
    pub fn new(units: &[Unit], options: &Options) -> Self {
        let mut plan = Self {
            actions: Vec::new(),
            executables: Vec::new(),
            test_list: None,
        };
        for unit in units {
            unit.frontend(&mut plan.actions);
            if unit.role == Role::Tests {
                plan.test_list = Some(output(&unit.name, "test-list"));
            }
        }
        if !options.unproved {
            let mut logic = Action::new("logic", "checked_linux_logic", "out/logic".into());
            logic.logic();
            plan.actions.push(logic);
        }
        for (index, unit) in units.iter().enumerate() {
            // Keep the original dependency-first order. In particular neither
            // sibling in a diamond may see the other sibling's contracts.
            let mut needed: BTreeSet<_> = unit.deps.iter().collect();
            let mut below = Vec::new();
            for dep in units[..index].iter().rev() {
                if needed.contains(&dep.name) {
                    below.push(dep);
                    needed.extend(&dep.deps);
                }
            }
            below.reverse();
            if options.unproved {
                plan.actions.push(unit.object(&below, options.release));
            } else {
                unit.prove(&below, &mut plan.actions);
            }
            if !unit.shared() {
                let link = unit.link(&below, options);
                plan.executables.push(link.outputs[0].clone());
                plan.actions.push(link);
            }
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::inputs::Source;
    use crate::build::toolchain::LIBRARIES;

    fn unit(name: &str, role: Role, deps: &[&str]) -> Unit {
        Unit {
            name: name.into(),
            role,
            deps: deps.iter().map(|n| n.to_string()).collect(),
            standard: LIBRARIES.iter().copied().find(|lib| lib.name == name),
            const_eval: false,
            source: Source {
                root: format!("crates/{name}/src/lib.rt"),
                ..Source::default()
            },
        }
    }

    #[test]
    fn proof_and_link_modes_cannot_mix() {
        let units = [
            unit("core", Role::Library, &[]),
            unit("wire", Role::Library, &["core"]),
            unit("app", Role::Binary, &["core", "wire"]),
        ];
        for release in [false, true] {
            for unproved in [false, true] {
                let plan = Plan::new(
                    &units,
                    &Options {
                        release,
                        unproved,
                        ..Options::default()
                    },
                );
                let last = plan.actions.last().unwrap();
                assert_eq!(last.step, if unproved { "link" } else { "verdict" });
                assert_eq!(last.args.iter().any(|s| s == "--unproved"), unproved);
                assert_eq!(last.inputs.contains("out/core.theorem"), !unproved);
                assert_eq!(last.inputs.contains("out/wire.typing"), !unproved);
                assert_eq!(last.inputs.contains("out/app.rto"), unproved);
                let mut available = BTreeSet::new();
                for action in &plan.actions {
                    let optimized = matches!(action.step, "verdict" | "object") && release;
                    assert_eq!(action.args.iter().any(|s| s == "-O3"), optimized);
                    assert!(!action.args.iter().any(|s| s == "--untracked"));
                    if unproved {
                        assert!(!action.inputs.contains("Rattle logic"));
                    }
                    for read in action.inputs.iter().filter(|s| s.starts_with("out/")) {
                        assert!(
                            available.contains(read),
                            "{} reads {read} before it exists",
                            action.step
                        );
                    }
                    for output in &action.outputs {
                        assert!(available.insert(output));
                    }
                }
            }
        }
    }

    #[test]
    fn test_harness_links_the_tested_crate_with_its_contracts() {
        let units = [
            unit("core", Role::Library, &[]),
            unit("app", Role::Tests, &["core"]),
            unit("plain", Role::Harness, &["core", "app"]),
            unit("io", Role::IoHarness, &["core", "app"]),
        ];
        let plan = Plan::new(&units, &Options::default());
        assert_eq!(plan.test_list.as_deref(), Some("out/app.test-list"));
        assert_eq!(plan.executables, ["out/plain.verdict", "out/io.verdict"]);
        let get = |out: &str| plan.actions.iter().find(|a| a.outputs[0] == out).unwrap();
        let theorem = get("out/app.theorem");
        assert!(theorem.args.iter().any(|s| s == "--tests"));
        assert!(theorem.inputs.contains("out/app.contracts"));
        assert!(get("out/plain.verdict").inputs.contains("out/app.theorem"));
        assert!(!get("out/plain.verdict").allow_empty);
        let io = get("out/io.verdict");
        assert!(io.allow_empty && io.inputs.contains("out/app.rti"));
        assert!(!io.inputs.contains("out/plain.theorem"));
    }
}
