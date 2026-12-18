use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::store::valid_hex;

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Only the default outputs reachable from the requested target count. Bazel
/// may also report tools, aspects, and unrelated targets in the same stream.
pub fn outputs(events: &Path, label: &str, test: bool) -> Result<BTreeMap<String, String>> {
    let mut sets = BTreeMap::new();
    let mut roots = Vec::new();
    let mut completed = false;
    let mut passed = false;
    for line in BufReader::new(File::open(events)?).lines() {
        let mut event: Value = serde_json::from_str(&line?).context("invalid Bazel build event")?;
        let id = &event["id"];
        if let Some(key) = id["namedSet"]["id"].as_str() {
            sets.insert(key.to_string(), event["namedSetOfFiles"].take());
        } else if id["targetCompleted"]["label"] == label
            && id["targetCompleted"]["aspect"].is_null()
        {
            completed = event["completed"]["success"] == true;
            for group in list(&event["completed"]["outputGroup"]) {
                if group["name"] == "default" {
                    ensure!(
                        group["incomplete"] != true,
                        "Bazel reported incomplete outputs for {label}"
                    );
                    roots.extend(
                        list(&group["fileSets"])
                            .filter_map(|s| s["id"].as_str())
                            .map(String::from),
                    );
                }
            }
        } else if id["testSummary"]["label"] == label {
            passed = event["testSummary"]["overallStatus"] == "PASSED";
        }
    }
    ensure!(completed, "Bazel did not report completing {label}");
    ensure!(
        !test || passed,
        "Bazel did not report a passing test for {label}"
    );
    let mut seen = BTreeSet::new();
    let mut files = BTreeMap::new();
    while let Some(key) = roots.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let set = sets.get(&key).context("missing Bazel output set")?;
        roots.extend(
            list(&set["fileSets"])
                .filter_map(|s| s["id"].as_str())
                .map(String::from),
        );
        for file in list(&set["files"]) {
            if let (Some(name), Some(digest)) = (file["name"].as_str(), file["digest"].as_str())
                && valid_hex(digest, 64)
            {
                files.insert(name.to_owned(), digest.to_owned());
            }
        }
    }
    Ok(files)
}

#[test]
fn requires_the_requested_targets_complete_outputs() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let events = r#"{"id":{"targetCompleted":{"label":"//app:demo"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"0"}]}]}}"#;
    std::fs::write(file.path(), events).unwrap();
    assert!(outputs(file.path(), "//app:other", false).is_err());
    assert!(outputs(file.path(), "//app:demo", false).is_err());
    let nested = r#"{"id":{"namedSet":{"id":"0"}},"namedSetOfFiles":{"fileSets":[{"id":"1"}]}}
{"id":{"namedSet":{"id":"1"}},"namedSetOfFiles":{"files":[{"name":"app/demo","digest":"ed1a545bb85e55816bbf9566b028b2a0bc456b88f49f6f266c0401048824194b"}]}}"#;
    std::fs::write(file.path(), format!("{nested}\n{events}")).unwrap();
    assert_eq!(outputs(file.path(), "//app:demo", false).unwrap().len(), 1);
    assert!(outputs(file.path(), "//app:demo", true).is_err());
}
