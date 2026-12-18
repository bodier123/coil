//! Input history is for diagnostics only. Bazel always checks its own cache.
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::inputs::Inputs;
use super::{Options, Task, subdirectory};
use crate::manifest::read_file;

pub struct Trace {
    path: PathBuf,
}

impl Trace {
    pub fn new(build: &Path, package: &str, options: &Options) -> Result<Self> {
        let action = match options.task {
            Task::Test => "test",
            Task::Analyze => "analysis",
            Task::Build | Task::Run(_) => "build",
        };
        let path = subdirectory(build, "traces")?.join(format!("{package}.{action}.json"));
        Ok(Self { path })
    }

    pub fn explain(&self, current: &Inputs) {
        match std::fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                eprintln!("No previous successful invocation for this target");
                return;
            }
            _ => (),
        }
        let Ok(previous) = read_file(&self.path).and_then(|s| Ok(serde_json::from_str(&s)?)) else {
            eprintln!(
                "Ignoring unreadable input history at {}",
                self.path.display()
            );
            return;
        };
        let changed = differences(&previous, current);
        if changed.is_empty() {
            eprintln!("Inputs unchanged since the last successful invocation");
        } else {
            for name in changed {
                eprintln!("Changed input: {}", name.escape_default());
            }
        }
    }

    pub fn record(&self, inputs: &Inputs) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        serde_json::to_writer(&mut tmp, inputs)?;
        tmp.persist(&self.path)?;
        Ok(())
    }
}

fn differences<'a>(old: &'a Inputs, new: &'a Inputs) -> BTreeSet<&'a str> {
    old.keys()
        .chain(new.keys())
        .filter(|key| old.get(*key) != new.get(*key))
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_compiler_changes_and_removed_inputs() {
        let mut headers = Inputs::from([
            ("Rattle compiler".into(), "old".into()),
            ("client/src".into(), "same".into()),
        ]);
        let before = headers.clone();
        headers.insert("Rattle compiler".into(), "new".into());
        assert_eq!(
            differences(&before, &headers),
            BTreeSet::from(["Rattle compiler"])
        );
        headers.remove("client/src");
        assert!(differences(&before, &headers).contains("client/src"));
    }

    #[test]
    fn build_and_run_compare_the_same_snapshot_but_analysis_is_separate() {
        let project = tempfile::tempdir().unwrap();
        let at = |task| {
            Trace::new(
                project.path(),
                "demo",
                &Options {
                    task,
                    ..Options::default()
                },
            )
            .unwrap()
        };
        let build = at(Task::Build);
        let run = at(Task::Run(Vec::new()));
        let test = at(Task::Test);
        assert_eq!(build.path, run.path);
        assert_ne!(test.path, build.path);
        assert_ne!(at(Task::Analyze).path, build.path);
        let inputs = Inputs::from([("demo/src".into(), "initial".into())]);
        build.record(&inputs).unwrap();
        assert_eq!(
            serde_json::from_str::<Inputs>(&read_file(&run.path).unwrap()).unwrap(),
            inputs
        );
    }
}
