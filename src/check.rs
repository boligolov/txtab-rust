//! What only a validator reports about the core: keys, required values, types.

use std::collections::HashSet;

use crate::model::{Column, Doc, Table};
use crate::parse::unescape;
use crate::types::elements;

pub(crate) fn primary_keys(doc: &mut Doc) {
    let mut found = Vec::new();
    for t in doc.tables.iter().filter(|t| t.read && !t.primary_key.is_empty()) {
        let Some(at) = t.positions(&t.primary_key) else { continue };
        let mut seen = HashSet::with_capacity(t.records.len());
        for r in &t.records {
            let key: Vec<Option<&str>> = at.iter().map(|p| r[*p].as_deref()).collect();
            let what = match key.iter().copied().collect::<Option<Vec<_>>>() {
                None => "a null".to_owned(),
                Some(k) if seen.contains(&key) => format!("{} is there twice", k.join(",")),
                Some(_) => {
                    seen.insert(key);
                    continue;
                }
            };
            found.push((t.line, format!("{}, {what}", t.label())));
            break;
        }
    }
    for (line, what) in found {
        doc.report("primary-key-violation", line, what);
    }
}

pub(crate) fn values(doc: &mut Doc) {
    let mut found = Vec::new();
    for t in &doc.tables {
        for c in &t.columns {
            column(t, c, &mut |code, what| found.push((code, c.line, what)));
        }
        for names in t.unique.iter().filter(|_| t.read) {
            let Some(at) = t.positions(names) else { continue };
            let mut seen = HashSet::new();
            let keys = t.records.iter().filter_map(|r| at.iter().map(|p| r[*p].as_deref()).collect::<Option<Vec<_>>>());
            if !keys.into_iter().all(|k| seen.insert(k)) {
                let line = t.set_lines.get(names).copied().unwrap_or(t.line);
                found.push(("constraint-violation", line, format!("unique {}", names.join(","))));
            }
        }
    }
    for (code, line, what) in found {
        doc.report(code, line, what);
    }
}

fn column(t: &Table, c: &Column, report: &mut impl FnMut(&'static str, String)) {
    let a = &c.attrs;
    let at = c.position.filter(|_| t.read);
    let all = || at.into_iter().flat_map(|p| t.records.iter().map(move |r| r[p].as_deref()));
    let some = || all().flatten();
    if a.flag("required") && all().any(|v| v.is_none()) {
        report("constraint-violation", format!("required, {}", c.label()));
    }
    if a.flag("unique") {
        let mut seen = HashSet::new();
        if !some().all(|v| seen.insert(v)) {
            report("constraint-violation", format!("unique, {}", c.label()));
        }
    }
    let typ = c.typ();
    if let Some(list) = a.get("enum") {
        let known: HashSet<&str> = list.split('|').collect();
        let other = if typ.is_some_and(|t| t.array) {
            some().find_map(|v| elements(v)?.into_iter().filter(|x| *x != "null").map(text).find(|x| !known.contains(&x[..])))
        } else {
            some().find(|v| !known.contains(v)).map(str::to_owned)
        };
        if let Some(v) = other {
            report("constraint-violation", format!("enum, {} has {v:?}", c.label()));
        }
    }
    if let Some(typ) = typ {
        let default = a.get("default").map(|d| if a.get("escape") == Some("backslash") { unescape(d) } else { d.to_owned() });
        if let Some(v) = some().chain(default.as_deref()).find(|v| !typ.fits(a, v)) {
            report("type-mismatch", format!("{} {typ} has {v:?}", c.label()));
        }
    }
}

/// An element of an array as text: a string without its quotes, anything else as it is written.
fn text(raw: &str) -> String {
    serde_json::from_str(raw).unwrap_or_else(|_| raw.to_owned())
}
