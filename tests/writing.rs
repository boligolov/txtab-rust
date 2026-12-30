//! fixtures/sql and fixtures/write.

mod common;

use common::{each, manifest, strings, suite};
use serde_json::Value;
use txtab::{Attrs, Directory, Editor, NewTable, Reader, Record, ddl};

type Check = Result<(), String>;

fn same(got: &[u8], path: &std::path::Path) -> Check {
    let want = std::fs::read(path).unwrap();
    if got == want { Ok(()) } else { Err(format!("{}\n--- instead of\n{}", String::from_utf8_lossy(got), String::from_utf8_lossy(&want))) }
}

fn has(e: &Value, list: &str, dialect: &str) -> bool {
    e.get(list).is_some_and(|l| strings(l).iter().any(|d| d == dialect))
}

#[test]
fn sql() {
    let all: Vec<&str> = ddl::dialects().collect();
    assert_eq!(all.len(), 8);
    each(&manifest("sql"), |e| {
        let path = suite("sql").join(e["id"].as_str().unwrap());
        let doc = txtab::load(&path).unwrap();
        let script = if e["schemas"] == true { ddl::script_in_schemas } else { ddl::script };
        for db in &all {
            let s = match script(&doc, db) {
                Ok(_) if has(e, "refused", db) => return Err(format!("{db}: not refused")),
                Err(_) if has(e, "refused", db) => continue,
                s => s.map_err(|e| format!("{db}: {e}"))?,
            };
            let lines = |all: &[String]| all.iter().map(|q| format!("{q};\n")).collect::<String>();
            let text = format!("{}-- data\n{}", lines(&s.before), lines(&s.after));
            same(text.as_bytes(), &path.with_extension(format!("{db}.sql"))).map_err(|e| format!("{db}:\n{e}"))?;
            if (s.notes.len() > ddl::warnings(db).len()) != has(e, "reported", db) {
                return Err(format!("{db}: reported {:?}", s.notes));
            }
        }
        for (db, want) in e.get("before").and_then(Value::as_object).into_iter().flatten() {
            let got = ddl::script(&doc, db).map_err(|e| e.to_string())?.before;
            if got != strings(want) {
                return Err(format!("{db}: {got:?}"));
            }
        }
        for (db, want) in e.get("extract").and_then(Value::as_object).into_iter().flatten() {
            for k in ["sql-pre-data", "sql-post-data", "sql-dql"] {
                let got = ddl::sql_for(&doc, db, Some(k)).map_err(|e| e.to_string())?;
                if got != want.get(k).map(strings).unwrap_or_default() {
                    return Err(format!("{db} {k}: {got:?}"));
                }
            }
        }
        match e.get("extract_error").map(strings).unwrap_or_default().iter().find(|db| ddl::sql_for(&doc, db, None).is_ok()) {
            Some(db) => Err(format!("{db}: extracted")),
            None => Ok(()),
        }
    });
}

fn records(v: &Value) -> Vec<Record> {
    v.as_array().unwrap().iter().map(|r| r.as_array().unwrap().iter().map(|x| x.as_str().map(str::to_owned)).collect()).collect()
}

/// Keys with their values: a map, or a list of pairs. true is 1; without a value the key goes.
fn pairs(v: Option<&Value>) -> Vec<(String, Vec<String>)> {
    let all: Vec<(String, Value)> = match v {
        None => Vec::new(),
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(v) => v.as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().to_owned(), p[1].clone())).collect(),
    };
    let values = |v: Value| match v {
        Value::Bool(true) => vec!["1".to_owned()],
        Value::Bool(false) => Vec::new(),
        Value::Number(n) => vec![n.to_string()],
        v => strings(&v),
    };
    all.into_iter().map(|(k, v)| (k, values(v))).collect()
}

fn attrs(v: Option<&Value>) -> Attrs {
    let mut out = Attrs::new();
    for (k, v) in pairs(v) {
        out.set_all(k, v);
    }
    out
}

fn new(e: &Value) -> Result<Vec<u8>, String> {
    let mut tables: Vec<NewTable> = e["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let columns = t["columns"].as_array().unwrap().iter().map(|c| attrs(Some(c))).collect();
            let mut n = NewTable::new(t["name"].as_str().unwrap(), columns, records(&t["rows"]));
            n.keys = attrs(t.get("keys"));
            n.lines = t.get("lines").map(strings).unwrap_or_default();
            n
        })
        .collect();
    let (lines, mut out) = (strings(&e["lines"]), Vec::new());
    txtab::write(&mut out, &mut tables, &lines.iter().map(String::as_str).collect::<Vec<_>>()).map_err(|e| e.to_string())?;
    Ok(out)
}

fn changed(e: &Value, path: &std::path::Path) -> Result<Vec<u8>, String> {
    let index = |v: &Value| v.as_u64().unwrap() as usize;
    let mut f = Editor::load(path).map_err(|e| e.to_string())?;
    for x in e["edits"].as_array().unwrap() {
        let t = &mut f.tables[index(&x["table"])];
        let position = |t: &txtab::EditTable, c: &str| c.parse().ok().or_else(|| t.table.position_of(c)).unwrap();
        let keys = pairs(x.get("keys"));
        let keys: Vec<(&str, Vec<&str>)> = keys.iter().map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect())).collect();
        let keys: Vec<(&str, &[&str])> = keys.iter().map(|(k, v)| (*k, &v[..])).collect();
        if let Some(order) = x.get("order") {
            let mut rows: Vec<_> = t.rows.drain(..).map(Some).collect();
            t.rows = order.as_array().unwrap().iter().map(|i| rows[index(i)].take().unwrap()).collect();
        } else if let Some(i) = x.get("remove") {
            t.rows.remove(index(i));
        } else if let Some(values) = x.get("add") {
            let mut positions = Vec::new();
            for (c, v) in values.as_object().unwrap() {
                positions.push((if t.table.reference.is_some() { 0 } else { position(t, c) }, v.as_str().map(str::to_owned)));
            }
            let row = t.add(&[], x["at"].as_u64().map(|i| i as usize)).map_err(|e| e.to_string())?;
            for (p, v) in positions {
                row.values[p] = v;
            }
        } else if let Some(values) = x.get("set") {
            for (c, v) in values.as_object().unwrap() {
                let (row, p) = (index(&x["row"]), position(t, c));
                t.rows[row].values[p] = v.as_str().map(str::to_owned);
            }
        } else if let Some(c) = x.get("column") {
            t.set_column(c.as_str().unwrap(), &keys).map_err(|e| e.to_string())?;
        } else {
            t.set(&keys).map_err(|e| e.to_string())?;
        }
    }
    f.bytes().map_err(|e| e.to_string())
}

#[test]
fn write() {
    each(&manifest("write"), |e| {
        let path = suite("write").join(e["id"].as_str().unwrap());
        let is_new = e["id"].as_str().unwrap().starts_with("new/");
        let got = if is_new { new(e) } else { changed(e, &path) };
        if e["error"] == true {
            return got.err().map(|_| ()).ok_or("not refused".to_owned());
        }
        let got = got?;
        same(&got, &if is_new { path.clone() } else { path.with_extension("expected.txtab") })?;
        let doc = Reader::new().files(Directory(path.parent().unwrap().to_owned())).parse(&got);
        if !doc.ok() || is_new && !(doc.verified() && doc.warnings().next().is_none()) {
            return Err(format!("{:?}", doc.diagnostics));
        }
        if is_new && !doc.tables.iter().zip(e["tables"].as_array().unwrap()).all(|(t, want)| t.records == records(&want["rows"])) {
            return Err("reads back as something else".to_owned());
        }
        Ok(())
    });
}

/// The SQL of the file makes the table, but the data would have nowhere to go.
#[test]
fn data_of_a_table_without_a_name() {
    let doc = txtab::parse(b"# texttables=1\n# table rows=1\n# sql-pre-data sqlite CREATE TABLE x (id int)\nid\n1\n");
    let script = txtab::ddl::script(&doc, "sqlite").unwrap();
    let mut done = Vec::new();
    let result = txtab::ddl::statements::<txtab::ddl::DdlError>(&doc, "sqlite", &script, |q| {
        done.push(q.to_owned());
        Ok(())
    });
    assert!(result.is_err() && done.is_empty(), "{done:?}");
}
