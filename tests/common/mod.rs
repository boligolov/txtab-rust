//! The shared fixtures of the specification: TXTAB_SPEC, or the repository next to this one.

#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::Value;

pub fn spec() -> PathBuf {
    let next = || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../texttables");
    let at = std::env::var_os("TXTAB_SPEC").map_or_else(next, PathBuf::from);
    assert!(at.join("fixtures/core").is_dir(), "no fixtures in {}: set TXTAB_SPEC to a copy of github.com/boligolov/txtab", at.display());
    at
}

pub fn suite(name: &str) -> PathBuf {
    spec().join("fixtures").join(name)
}

pub fn manifest(name: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(suite(name).join("fixtures.json")).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap();
    all["entries"].as_array().unwrap().iter().filter(|e| e.get("superseded_by").is_none()).cloned().collect()
}

pub fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Null => Vec::new(),
        Value::Array(a) => a.iter().map(|x| x.as_str().unwrap().to_owned()).collect(),
        _ => vec![v.as_str().unwrap().to_owned()],
    }
}

/// Runs a check on every fixture, and fails with all that is wrong.
pub fn each(entries: &[Value], check: impl Fn(&Value) -> Result<(), String>) {
    assert!(!entries.is_empty());
    let wrong: Vec<String> = entries.iter().filter_map(|e| check(e).err().map(|why| format!("{}: {why}", e["id"].as_str().unwrap()))).collect();
    assert!(wrong.is_empty(), "{} of {} fixtures:\n{}", wrong.len(), entries.len(), wrong.join("\n"));
}
