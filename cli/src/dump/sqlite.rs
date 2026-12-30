//! The catalogue of SQLite.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use rusqlite::types::ValueRef;
use txtab::{IndexMap, WriteError, ddl};

use super::check;
use super::{Catalogue, Column, ForeignKey, Found, Names, Source, base64, from_hex};
use crate::connect::utf8;
use crate::error::{Fail, Result, fail};

fn regex(s: &str) -> Regex {
    RegexBuilder::new(s).case_insensitive(true).dot_matches_new_line(true).build().expect("a regular expression")
}

/// Type, and whether the declared type has to be kept too. SQLite takes any name: these are the usual ones.
fn type_of(declared: &str) -> (String, bool) {
    static NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"\A([a-z ]+?) ?(?:\((\d+) ?(?:, ?(\d+) ?)?\))?\z"));
    let b = crate::error::one_line(&declared.to_lowercase());
    let m = NAME.captures(&b);
    let group = |i: usize| m.as_ref().and_then(|m| m.get(i)).map(|g| g.as_str());
    let (n, p, s) = (group(1).unwrap_or(&b), group(2), group(3));
    let (typ, kept) = match n {
        "numeric" | "decimal" => return (p.map_or("decimal".into(), |p| format!("decimal({p},{})", s.unwrap_or("0"))), n == "decimal"),
        "varchar" | "char" | "character varying" | "nvarchar" | "nchar" | "character" => {
            return (p.map_or("string".into(), |p| format!("string({p})")), n != "varchar" || p.is_none());
        }
        "integer" => ("long", false),
        "int" | "bigint" => ("long", true),
        "text" => ("string", false),
        "clob" => ("string", true),
        "blob" => ("binary", false),
        "real" => ("double", false),
        "double" | "double precision" | "float" => ("double", true),
        "boolean" => ("boolean", false),
        "bool" => ("boolean", true),
        "date" => ("date", true),
        "datetime" | "timestamp" => ("datetime", true),
        "json" => ("json", true),
        "uuid" => ("uuid", true),
        "time" => ("time", true),
        _ => return (if n.contains("int") { "long" } else { "string" }.into(), !b.is_empty()),
    };
    (typ.into(), kept || p.is_some())
}

/// The value of a text, as the type of the column writes it.
fn text(v: &str, typ: &str) -> String {
    match v.split_at_checked(10) {
        Some((date, time)) if typ.starts_with("datetime") && time.starts_with(' ') => format!("{date}T{}", &time[1..]),
        _ => v.to_owned(),
    }
}

fn number(f: f64, typ: &str) -> String {
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if typ.starts_with("decimal") { f.to_string() } else { format!("{f:?}") }
}

/// What takes the records.
type Each<'a> = dyn FnMut(&[Option<&str>]) -> std::result::Result<(), WriteError> + 'a;

/// The records of a query, each value as the type of its column writes it.
pub fn rows(c: &rusqlite::Connection, sql: &str, table: &str, columns: &[Column], each: &mut Each) -> std::result::Result<(), WriteError> {
    let mut s = c.prepare(sql).map_err(Fail::from)?;
    let mut rows = s.query([]).map_err(Fail::from)?;
    let at = |i: usize| move |e: Fail| Fail(format!("{table}.{}: {e}", columns[i].name));
    while let Some(r) = rows.next().map_err(Fail::from)? {
        let mut out: Vec<Option<String>> = Vec::with_capacity(columns.len());
        for (i, c) in columns.iter().enumerate() {
            let typ = c.typ();
            out.push(match r.get_ref(i).map_err(Fail::from)? {
                ValueRef::Null => None,
                ValueRef::Integer(0) if typ == "boolean" => Some("false".into()),
                ValueRef::Integer(1) if typ == "boolean" => Some("true".into()),
                ValueRef::Integer(n) => Some(n.to_string()),
                ValueRef::Real(f) => Some(number(f, typ)),
                ValueRef::Text(t) => Some(text(utf8(t).map_err(at(i))?, typ)),
                ValueRef::Blob(b) => Some(base64(b)),
            });
        }
        each(&out.iter().map(Option::as_deref).collect::<Vec<_>>())?;
    }
    Ok(())
}

pub struct Sqlite {
    /// The statements that made the tables, those that are left out too.
    sql: IndexMap<String, String>,
    tables: Vec<String>,
    /// Per table: name, type, not null, default, place in the primary key, generated.
    columns: IndexMap<String, Vec<Info>>,
    data: bool,
}

struct Info {
    name: String,
    declared: String,
    needed: bool,
    default: Option<String>,
    key: usize,
    generated: bool,
}

fn pragma(s: &Source, what: &str, columns: &str, of: &str) -> Result<Vec<Vec<Option<String>>>> {
    s.query(&format!("select {columns} from pragma_{what}({})", ddl::text("sqlite", of)?))
}

fn is(v: Option<&String>) -> bool {
    v.is_some_and(|v| v != "0")
}

pub fn read(s: &Source, data: bool) -> Result<Sqlite> {
    s.execute("begin")?;
    let virtual_table = regex(r"\Acreate\s+virtual");
    let shadows: Vec<_> =
        s.query("select name from pragma_table_list where schema='main' and type='shadow'")?.into_iter().filter_map(|mut r| r.remove(0)).collect();
    let mut out = Sqlite { sql: IndexMap::new(), tables: Vec::new(), columns: IndexMap::new(), data };
    for r in s.query(r"select type, name, sql from sqlite_master where name not like 'sqlite\_%' escape '\' order by name")? {
        let Ok::<[_; 3], _>([Some(kind), Some(name), sql]) = r.try_into() else { continue };
        match &kind[..] {
            "view" | "trigger" => s.no(kind, 1),
            "table" => {
                let sql = sql.unwrap_or_default();
                if virtual_table.is_match(&sql) {
                    s.no("virtual table", 1);
                } else if !shadows.contains(&name) {
                    out.tables.push(name.clone());
                }
                out.sql.insert(name, sql);
            }
            _ => {}
        }
    }
    for t in &out.tables {
        let mut columns = Vec::new();
        for r in pragma(s, "table_xinfo", "name, type, \"notnull\", dflt_value, pk, hidden", t)? {
            if r[5].as_deref() == Some("1") {
                continue; // a hidden column of a virtual table
            }
            columns.push(Info {
                name: r[0].clone().unwrap_or_default(),
                declared: r[1].clone().unwrap_or_default(),
                needed: is(r[2].as_ref()),
                default: r[3].clone(),
                key: r[4].as_ref().and_then(|k| k.parse().ok()).unwrap_or(0),
                generated: is(r[5].as_ref()),
            });
        }
        out.columns.insert(t.clone(), columns);
    }
    Ok(out)
}

impl Sqlite {
    fn primary_key(&self, table: &str) -> Vec<String> {
        let mut key: Vec<_> = self.columns[table].iter().filter(|c| c.key > 0).collect();
        key.sort_by_key(|c| c.key);
        key.into_iter().map(|c| c.name.clone()).collect()
    }

    /// Names have no case in SQLite.
    fn real(&self, table: &str, column: &str) -> String {
        let same = |c: &&Info| c.name.eq_ignore_ascii_case(column);
        self.columns[table].iter().find(same).map_or(column, |c| &c.name).to_owned()
    }

    /// A column may hold bytes without a binary type, or the other way round. All its values are of one kind, or it
    /// cannot be written.
    fn kinds(&self, s: &Source, table: &str, columns: &mut [Column]) -> Result<()> {
        if !self.data {
            return Ok(());
        }
        let of = |c: &Column| {
            let q = ddl::quote("sqlite", &c.name)?;
            Ok(format!("max(typeof({q}) = 'blob'), max(typeof({q}) not in ('blob', 'null'))"))
        };
        for part in columns.chunks_mut(500) {
            let what = part.iter().map(of).collect::<Result<Vec<_>>>()?.join(", ");
            let found = s.query(&format!("select {what} from {}", ddl::quote("sqlite", table)?))?.pop().unwrap_or_default();
            for (c, kinds) in part.iter_mut().zip(found.chunks(2)) {
                let typ = match (is(kinds[0].as_ref()), is(kinds[1].as_ref())) {
                    (true, true) => return fail(format!("{table}.{} has both binary values and texts or numbers", c.name)),
                    (true, false) if c.typ() != "binary" => "binary",
                    (false, true) if c.typ() == "binary" => "string",
                    _ => continue,
                };
                c.attrs.set("type", typ);
                c.keep_native("sqlite");
            }
        }
        Ok(())
    }
}

fn default(s: &Source, c: &mut Column, d: &str) {
    static LITERAL: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"\A\(*('(?:[^']|'')*'|"[^"]*"|[+-]?[0-9.]+(?:e[+-]?\d+)?|x'[0-9a-f]*'|true|false|null|current_timestamp|current_date)\)*\z"#));
    let Some(m) = LITERAL.captures(d.trim()) else {
        s.no(format!("default {}", d.chars().take(60).collect::<String>()), 1);
        return;
    };
    let v = &m[1];
    let lower = v.to_lowercase();
    let value = match (&lower[..], c.typ()) {
        ("null", _) => return,
        ("current_timestamp", _) => return c.attrs.set("default-by", "now"),
        ("current_date", _) => return c.attrs.set("default-by", "today"),
        _ if v.starts_with('\'') => v[1..v.len() - 1].replace("''", "'"),
        _ if v.starts_with('"') => v[1..v.len() - 1].to_owned(),
        _ if lower.starts_with('x') => base64(&from_hex(&v[2..v.len() - 1]).unwrap_or_default()),
        ("0", "boolean") => "false".into(),
        ("1", "boolean") => "true".into(),
        (_, "boolean") => lower,
        ("true", _) => "1".into(),
        ("false", _) => "0".into(),
        _ => v.to_owned(),
    };
    c.attrs.set("default", text(&value, c.typ()));
}

impl Catalogue for Sqlite {
    fn tables(&self) -> Vec<String> {
        self.tables.clone()
    }

    fn columns(&self, table: &str) -> Vec<String> {
        self.columns[table].iter().map(|c| c.name.clone()).collect()
    }

    fn table(&self, s: &Source, names: &Names, table: &str) -> Result<Found> {
        static TEXTS: LazyLock<Regex> = LazyLock::new(|| regex(r#"'(?:[^']|'')*'|"(?:[^"]|"")*"|--[^\n]*|/\*.*?\*/"#));
        let body = TEXTS.replace_all(&self.sql[table], "''");
        let count = |word: &str| regex(&format!(r"\b{word}\b")).find_iter(&body).count();
        let checks = check::of_table(&self.sql[table]).map_or_else(|| vec![None; count("CHECK")], |all| all.into_iter().map(Some).collect());
        s.no("COLLATE", count("COLLATE"));
        for end in ["WITHOUT ROWID", "STRICT"] {
            s.no(end, usize::from(regex(&format!(r"\b{end}\b[^)]*\z")).is_match(&body)));
        }
        let primary_key = self.primary_key(table);
        let mut columns = Vec::new();
        for i in &self.columns[table] {
            let (typ, keep) = type_of(&i.declared);
            let mut c = Column::new(&i.name, &i.declared, &typ);
            c.exact = count("COLLATE") == 0;
            c.flag("required", i.needed && !primary_key.contains(&i.name));
            c.flag("identity", primary_key == [i.name.clone()] && i.declared.eq_ignore_ascii_case("integer"));
            if keep {
                c.keep_native("sqlite");
            }
            if i.generated {
                s.no("expression of a generated column", 1);
            } else if let Some(d) = &i.default {
                default(s, &mut c, d);
            }
            columns.push(c);
        }
        self.kinds(s, table, &mut columns)?;
        let mut lines = Vec::new();
        let mut keys: IndexMap<String, Vec<Vec<Option<String>>>> = IndexMap::new();
        for r in pragma(s, "foreign_key_list", "id, \"table\", \"from\", \"to\", on_delete, on_update", table)? {
            keys.entry(r[0].clone().unwrap_or_default()).or_default().push(r);
        }
        let mut keys: Vec<_> = keys.into_values().collect();
        keys.sort_by(|a, b| a.iter().map(|r| &r[2]).cmp(b.iter().map(|r| &r[2])));
        for k in keys {
            let get = |i: usize| k[0][i].as_deref().unwrap_or_default();
            let target = self.sql.keys().find(|n| n.eq_ignore_ascii_case(get(1))).map_or("", |n| n);
            let target_columns = match k.iter().map(|r| r[3].as_ref()).collect::<Option<Vec<_>>>() {
                _ if !self.columns.contains_key(target) => Vec::new(),
                None => self.primary_key(target),
                Some(to) => to.into_iter().map(|c| self.real(target, c)).collect(),
            };
            let act = |i: usize| get(i).to_lowercase().replace(' ', "-");
            let columns = k.iter().map(|r| self.real(table, r[2].as_deref().unwrap_or_default())).collect();
            lines.extend(names.foreign_key(s, table, &ForeignKey { columns, target, target_columns, on_delete: &act(4), on_update: &act(5) }));
        }
        let mut found = Vec::new();
        for i in pragma(s, "index_list", "name, \"unique\", origin, partial", table)? {
            if i[2].as_deref() == Some("pk") {
                continue;
            }
            let unique = is(i[1].as_ref());
            let parts = pragma(s, "index_xinfo", "name, \"desc\", coll, key", i[0].as_deref().unwrap_or_default())?;
            let parts: Vec<_> = parts.into_iter().filter(|p| is(p[3].as_ref())).collect();
            if is(i[3].as_ref()) || parts.iter().any(|p| p[0].is_none() || is(p[1].as_ref()) || p[2].as_deref() != Some("BINARY")) {
                s.no(if unique { "unique index on a part of the records or an expression" } else { "index of another kind" }, 1);
            } else {
                found.push((!unique, names.list(table, parts.iter().filter_map(|p| p[0].as_ref()))));
            }
        }
        found.sort();
        lines.extend(found.into_iter().map(|(index, cs)| format!("{} columns={cs}", if index { "index" } else { "unique" })));
        Ok(Found { columns, primary_key, description: None, lines, checks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        let all = ["INTEGER", "varchar(20)", "decimal(10, 2)", "NUMERIC", "UNSIGNED BIG INT", "money", "", "Double  Precision"].map(type_of);
        let all: Vec<_> = all.iter().map(|(t, k)| (&t[..], *k)).collect();
        let expected = [
            ("long", false),
            ("string(20)", false),
            ("decimal(10,2)", true),
            ("decimal", false),
            ("long", true),
            ("string", true),
            ("string", false),
            ("double", true),
        ];
        assert_eq!(all, expected);
    }
}
