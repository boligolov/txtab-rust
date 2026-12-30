//! fixtures/core and fixtures/extensions.

mod common;

use common::{each, manifest, strings, suite};
use serde_json::{Value, json};
use txtab::{Attrs, Directory, Doc, EXTENSIONS, Parsed, Reader, Severity, SqlSource, Table};

type Check = Result<(), String>;

fn read(name: &str, e: &Value, extensions: &[&str]) -> Doc {
    let path = suite(name).join(e["id"].as_str().unwrap());
    let data = std::fs::read(&path).unwrap();
    let reader = Reader::new().extensions(extensions);
    if path.extension().unwrap() == "zip" { reader.parse_archive(data) } else { reader.files(Directory(path.parent().unwrap().to_owned())).parse(&data) }
}

fn same(what: &str, got: Value, want: &Value) -> Check {
    if got == *want { Ok(()) } else { Err(format!("{what}: {got} instead of {want}")) }
}

fn attrs(a: &Attrs, want: &Value) -> Check {
    for (k, v) in want.as_object().unwrap() {
        let got = if v.is_array() { json!(a.all(k)) } else { json!(a.get(k)) };
        same(k, got, v)?;
    }
    Ok(())
}

/// The entries of a map that `want` names; all of them when it is empty.
fn some_of<T: serde::Serialize>(what: &str, got: &txtab::IndexMap<String, T>, want: &Value) -> Check {
    let names = want.as_object().unwrap();
    if names.is_empty() {
        return same(what, json!(got), want);
    }
    names.iter().try_for_each(|(k, v)| same(k, json!(got.get(k)), v))
}

fn check(e: &Value, doc: &Doc) -> Check {
    let x = &e["expect"];
    if x["recognized"] == false {
        return same("recognized", json!(doc.recognized), &json!(false));
    }
    if x["parse"] == "fail" {
        return same("error", json!(doc.error.as_ref().map(|d| d.code)), &x["error_kind"]);
    }
    if let Some(e) = &doc.error {
        return Err(e.to_string());
    }
    let codes = |keep: &dyn Fn(&txtab::Diagnostic) -> bool| {
        let mut all: Vec<_> = doc.diagnostics.iter().filter(|d| keep(d)).map(|d| d.code).collect();
        all.sort_unstable();
        json!(all)
    };
    let sorted = |v: &Value| {
        let mut all = strings(v);
        all.sort();
        json!(all)
    };
    if let Some(w) = x.get("warnings") {
        same("warnings", codes(&|d| d.severity() == Severity::Warn), &sorted(w))?;
    }
    same("verify_errors", codes(&|d| d.validator_only()), &sorted(&x["verify_errors"]))?;
    same("verify", json!(if doc.verified() { "ok" } else { "fail" }), x.get("verify").unwrap_or(&json!("ok")))?;
    if let Some(v) = x.get("version") {
        same("version", json!(doc.version), v)?;
    }
    if let Some(v) = x.get("first_line") {
        attrs(&doc.first_line, v)?;
    }
    if let Some(v) = x.get("meta") {
        some_of("meta", &doc.meta, v)?;
    }
    if let Some(v) = x.get("notes") {
        let want = v.as_array().unwrap();
        same("notes", json!(doc.notes.len()), &json!(want.len()))?;
        for (n, want) in doc.notes.iter().zip(want) {
            for (k, v) in want.as_object().unwrap() {
                let got = match &k[..] {
                    "table" => json!(n.table),
                    "text" => json!(n.text),
                    "row" if v.is_string() => json!(n.keys.get("row")),
                    "row" => json!(n.row),
                    _ if v.is_array() => json!(n.keys.all(k)),
                    _ => json!(n.keys.get(k)),
                };
                same(k, got, v)?;
            }
        }
    }
    if let Some(v) = x.get("sql") {
        let all = doc.sql.iter().map(|s| {
            let (k, text) = match &s.source {
                SqlSource::Statement(t) => ("statement", t),
                SqlSource::Script(t) => ("reference", t),
            };
            json!({"table": s.table, "keyword": s.keyword, "dialect": s.dialect, k: text})
        });
        same("sql", all.collect(), v)?;
    }
    if let Some(v) = x.get("table_count") {
        same("table_count", json!(doc.tables.len()), v)?;
    }
    let tables = x["tables"].as_array().cloned().unwrap_or_default();
    if doc.tables.len() < tables.len() {
        return Err(format!("{} tables", doc.tables.len()));
    }
    doc.tables.iter().zip(&tables).try_for_each(|(t, want)| table(t, want))
}

fn table(t: &Table, want: &Value) -> Check {
    for (k, v) in want.as_object().unwrap() {
        match &k[..] {
            "records" | "bindings" | "attrs" | "parsed" => {
                for (name, v) in v.as_object().into_iter().flatten() {
                    let c = t.column(name);
                    match &k[..] {
                        "records" => same(name, json!(t.records[name.parse::<usize>().unwrap()]), v)?,
                        "bindings" => same(name, json!(c.ok_or("no such column")?.position), v)?,
                        "attrs" => attrs(&c.ok_or("no such column")?.attrs, v)?,
                        _ => {
                            let c = c.or_else(|| t.column_at(name.parse().ok()?)).ok_or("no such column")?;
                            let all = c.parsed.iter().map(|p| match p {
                                None => Value::Null,
                                Some(Parsed::One(s)) => json!(s),
                                Some(Parsed::Parts(all)) => json!(all),
                            });
                            same(name, all.collect(), v)?;
                        }
                    }
                }
                continue;
            }
            "meta" => {
                some_of("meta", &t.meta, v)?;
                continue;
            }
            _ => {}
        }
        let mut want = v.clone();
        let got = match &k[..] {
            "name" => json!(t.name),
            "rows" => json!(t.rows),
            "rows_read" => json!(t.read.then_some(t.records.len())),
            "header" => json!(u8::from(t.header)),
            "header_cells" => json!(t.header_cells),
            "primary_key" if t.primary_key.is_empty() => Value::Null,
            "primary_key" => json!(t.primary_key),
            "unique" => json!(t.unique),
            "index" => json!(t.index),
            "labels" => json!(t.labels),
            "links" => json!(t.links),
            "foreign_keys" => {
                let sorted = |v: &Value| {
                    let mut all: Vec<String> = v
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|f| format!("{} {} {} {} {}", f["columns"], f["table"], f["target"], f["on_delete"], f["on_update"]))
                        .collect();
                    all.sort();
                    json!(all)
                };
                want = sorted(&want);
                let all = t
                    .foreign_keys
                    .iter()
                    .map(|f| json!({"columns": f.columns, "table": f.table, "target": f.target, "on_delete": f.on_delete, "on_update": f.on_update}));
                sorted(&all.collect())
            }
            _ => return Err(format!("the runner does not check {k}")),
        };
        same(k, got, &want)?;
    }
    Ok(())
}

#[test]
fn core() {
    each(&manifest("core"), |e| check(e, &read("core", e, &[])));
}

#[test]
fn core_with_all_extensions() {
    each(&manifest("core"), |e| check(e, &read("core", e, &EXTENSIONS)));
}

#[test]
fn extensions() {
    each(&manifest("extensions"), |e| {
        let names = strings(&e["extensions"]);
        check(e, &read("extensions", e, &names.iter().map(String::as_str).collect::<Vec<_>>()))
    });
}

/// An extension never changes what the core reads.
#[test]
fn extensions_change_no_records() {
    each(&manifest("extensions"), |e| {
        if e["id"].as_str().unwrap().ends_with(".zip") {
            return Ok(());
        }
        let (core, all) = (read("extensions", e, &[]), read("extensions", e, &EXTENSIONS));
        same("ok", json!(core.ok()), &json!(true))?;
        for (a, b) in core.tables.iter().zip(&all.tables) {
            if b.keys.get("storage") != Some("columns") && a.records != b.records {
                return Err("other records".to_owned());
            }
        }
        Ok(())
    });
}

#[test]
fn the_vocabularies_are_those_of_the_specification() {
    for name in ["core", "extensions", "ddl"] {
        let read = |p: std::path::PathBuf| serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap();
        let own = read(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("src/data/{name}.json")));
        assert!(own == read(common::spec().join(format!("spec/{name}.json"))), "src/data/{name}.json is not that of the specification: scripts/fetch-spec");
    }
}
