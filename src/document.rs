//! A description as a page of Markdown: what the tables hold, for people.

use std::collections::HashSet;

use crate::attrs::Attrs;
use crate::model::{Doc, Note, SqlSource, Table};

const META: [(&str, &str); 10] = [
    ("source", "Source"),
    ("comment", "About"),
    ("grain", "One row is"),
    ("as-of", "As of"),
    ("exported", "Exported"),
    ("created", "Written"),
    ("author", "Author"),
    ("license", "License"),
    ("tool", "Tool"),
    ("tags", "Tags"),
];

/// A text from the file, so that Markdown and HTML show it as it is.
fn text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\`*_[]<>|#".contains(c) {
            out.push('\\');
        }
        if c == '&' { out += "&amp;" } else { out.push(c) }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A value or a name in a code span.
fn code(s: &str) -> String {
    let s = s.replace('\n', "\\n").replace('\r', "\\r").replace('|', "\\|");
    let mut fence = "`".to_owned();
    while s.contains(&fence) {
        fence.push('`');
    }
    if s.contains('`') || s != s.trim() || s.is_empty() { format!("{fence} {s} {fence}") } else { format!("`{s}`") }
}

fn codes(all: &[String]) -> String {
    all.iter().map(|s| code(s)).collect::<Vec<_>>().join(", ")
}

/// A table without the columns that are empty everywhere.
fn grid(head: &[&str], rows: &[Vec<String>]) -> Vec<String> {
    let keep: Vec<usize> = (0..head.len()).filter(|i| rows.iter().any(|r| !r[*i].is_empty())).collect();
    let line = |cell: &dyn Fn(usize) -> String| format!("| {} |", keep.iter().map(|i| cell(*i)).collect::<Vec<_>>().join(" | "));
    let mut out = vec![line(&|i| head[i].to_owned()), format!("|{}", " --- |".repeat(keep.len()))];
    out.extend(rows.iter().map(|r| line(&|i| r[i].clone())));
    out.push(String::new());
    out
}

fn meta(all: &indexmap::IndexMap<String, String>) -> Vec<String> {
    let name = |k: &str| META.iter().find(|(x, _)| *x == k).map_or_else(|| text(k), |(_, n)| (*n).to_owned());
    closed(all.iter().map(|(k, v)| if v.is_empty() { format!("- {}", name(k)) } else { format!("- {}: {}", name(k), text(v)) }).collect())
}

/// A list, with an empty line after it.
fn closed(mut list: Vec<String>) -> Vec<String> {
    if !list.is_empty() {
        list.push(String::new());
    }
    list
}

fn notes<'a>(found: impl Iterator<Item = &'a Note>, primary_key: &[String]) -> Vec<String> {
    let line = |n: &Note| {
        let (mut at, key) = (Vec::new(), n.keys.all("key"));
        if !key.is_empty() {
            let name = |i: usize| primary_key.get(i).map_or("", String::as_str);
            at.push(key.iter().enumerate().map(|(i, v)| format!("{} = {}", code(name(i)), code(v))).collect::<Vec<_>>().join(", "));
        } else if let Some(r) = n.row {
            at.push(format!("record {}", r + 1));
        }
        at.extend(n.col().map(code));
        let by: Vec<String> = ["author", "created"].iter().filter_map(|k| n.keys.get(k)).filter(|v| !v.is_empty()).map(text).collect();
        let by = if by.is_empty() { String::new() } else { format!(" ({})", by.join(", ")) };
        format!("- {}{}{}{by}", at.join(", "), if at.is_empty() { "" } else { ": " }, text(&n.text))
    };
    closed(found.map(line).collect())
}

/// What the values of a column may be.
fn rules(a: &Attrs, keys: &HashSet<&str>) -> String {
    let mut out = Vec::new();
    if a.get("name").is_some_and(|n| keys.contains(n)) {
        out.push("primary key".to_owned());
    } else if a.flag("required") {
        out.push("required".to_owned());
    }
    if a.flag("unique") {
        out.push("unique".to_owned());
    }
    if a.flag("identity") {
        out.push("numbered by the database".to_owned());
    }
    if let Some(e) = a.get("enum") {
        out.push(format!("one of {}", e.split('|').map(code).collect::<Vec<_>>().join(", ")));
    }
    let words = [
        ("min", "from"),
        ("max", "to"),
        ("len-min", "length from"),
        ("len-max", "length to"),
        ("pattern", "matches"),
        ("default", "default"),
        ("default-by", "default"),
        ("codelist", "codes of"),
        ("references", "refers to"),
    ];
    out.extend(words.iter().filter_map(|(k, w)| Some(format!("{w} {}", code(a.get(k)?)))));
    out.join(", ")
}

fn table(doc: &Doc, t: &Table) -> Vec<String> {
    let mut out = vec![format!("## {}", text(&t.label())), String::new()];
    if let Some(d) = t.keys.get("description").filter(|d| !d.is_empty()) {
        out.extend([text(d), String::new()]);
    }
    if !t.implicit {
        out.extend(meta(&t.meta)); // else it is the file's, and is there already
    }
    let count = if t.read { Some(t.records.len()) } else { t.rows };
    let mut facts: Vec<String> = count.map(|n| format!("{n} {}", if n == 1 { "record" } else { "records" })).into_iter().collect();
    facts.extend(t.reference.as_ref().map(|r| format!("in {}", code(r))));
    if !facts.is_empty() {
        out.extend([format!("{}.", facts.join(", ")), String::new()]);
    }
    let keys: HashSet<&str> = t.primary_key.iter().map(String::as_str).collect();
    let mut rows = Vec::new();
    for c in &t.columns {
        let a = &c.attrs;
        let or_empty = |k: &str| a.get(k).map(text).unwrap_or_default();
        let typ = a.get("type").map(|t| code(&format!("{t}{}", if a.flag("unsigned") { " unsigned" } else { "" })));
        let unit = a.get("unit").map(|u| u.strip_prefix('@').map_or_else(|| text(u), |c| format!("see {}", code(c))));
        let row = vec![code(&c.label()), or_empty("title"), typ.unwrap_or_default(), unit.unwrap_or_default(), rules(a, &keys), or_empty("description")];
        rows.push((c.position.or(c.index).unwrap_or(usize::MAX), row));
    }
    let described: HashSet<usize> = t.columns.iter().filter_map(|c| c.position).collect();
    for (p, h) in t.header_cells.iter().flatten().enumerate().filter(|(p, _)| !described.contains(p)) {
        let mut row = vec![String::new(); 6];
        row[0] = if h.is_empty() { code(&format!("column {p}")) } else { code(h) };
        rows.push((p, row));
    }
    rows.sort_by_key(|r| r.0);
    if !rows.is_empty() {
        out.extend(grid(&["Column", "Title", "Type", "Unit", "Values", "Description"], &rows.into_iter().map(|r| r.1).collect::<Vec<_>>()));
    }
    for (col, labels) in &t.labels {
        out.extend([format!("Values of {}:", code(col)), String::new()]);
        out.extend(grid(&["Value", "Meaning"], &labels.iter().map(|(v, x)| vec![code(v), text(x)]).collect::<Vec<_>>()));
    }
    let mut list: Vec<String> = if keys.is_empty() { Vec::new() } else { vec![format!("- Primary key: {}", codes(&t.primary_key))] };
    list.extend(t.unique.iter().map(|u| format!("- Unique: {}", codes(u))));
    list.extend(t.foreign_keys.iter().map(|f| {
        let act = |says: &str, act: &Option<String>| act.as_ref().map_or(String::new(), |a| format!(", {says}: {a}"));
        let acts = act("on delete", &f.on_delete) + &act("on update", &f.on_update);
        format!("- {} → {} ({}){acts}", codes(&f.columns), code(&f.table), codes(&f.target))
    }));
    out.extend(closed(list));
    let mine = notes(doc.notes.iter().filter(|n| n.table == Some(t.position)), &t.primary_key);
    if !mine.is_empty() {
        out.extend(["### Notes".to_owned(), String::new()]);
        out.extend(mine);
    }
    out.extend(sql(doc, Some(t.position), "###"));
    out
}

fn sql(doc: &Doc, position: Option<usize>, level: &str) -> Vec<String> {
    let mut out = Vec::new();
    for s in doc.sql.iter().filter(|s| s.table == position && s.keyword == "sql-dql") {
        let body = match &s.source {
            SqlSource::Statement(q) => q.clone(),
            SqlSource::Script(path) => format!("-- see {path}"),
        };
        let fence = if body.contains("```") { "````" } else { "```" };
        out.extend([format!("{fence}sql"), format!("-- {}", s.dialect), body, fence.to_owned(), String::new()]);
    }
    if !out.is_empty() {
        out.splice(..0, [format!("{level} Queries"), String::new()]);
    }
    out
}

/// The description of a file that was read, as a page of Markdown.
pub fn markdown(doc: &Doc, title: &str) -> String {
    let mut out = vec![format!("# {}", text(title)), String::new()];
    out.extend(meta(&doc.meta));
    out.extend(notes(doc.notes.iter().filter(|n| n.table.is_none()), &[]));
    out.extend(sql(doc, None, "##"));
    for t in &doc.tables {
        out.extend(table(doc, t));
    }
    format!("{}\n", out.join("\n").trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_column_without_a_header() {
        let doc = crate::parse(b"# texttables=1\n# column name=a type=int\na;\n1;2\n");
        let page = super::markdown(&doc, "t");
        assert!(page.contains("| `a` | `int` |\n| `column 1` |  |\n"), "{page}");
    }
}
