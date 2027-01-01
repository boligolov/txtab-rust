//! A description → `CREATE TABLE` for a database, by the rules of the specification: data/ddl.json.
//!
//! ```
//! let doc = txtab::parse(b"# texttables=1\n# table name=t primary-key=id\n# column name=id type=long\n# column name=x type=string(9)\n");
//! let s = txtab::ddl::script(&doc, "postgres")?;
//! assert_eq!(s.before, ["create table \"t\" (\n  \"id\" bigint not null,\n  \"x\" varchar(9),\n  primary key (\"id\")\n)"]);
//! # Ok::<(), txtab::ddl::DdlError>(())
//! ```
//!
//! This only writes SQL. It never runs any. Nothing is dropped silently: what a database cannot do is in [`Script::notes`].

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Write;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::{Captures, Regex};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::attrs::Attrs;
use crate::model::{Doc, Record, Sql, SqlSource, Table};
use crate::parse::{BOM, unescape};
use crate::types::{Type, base64, date_of, elements, seconds};
use crate::vocab::{CORE, regex};

type Map<T> = IndexMap<String, T>;

#[derive(Deserialize)]
struct File {
    dialects: Map<Rules>,
}

#[derive(Deserialize)]
struct Rules {
    name: String,
    quote: (String, String),
    name_max: Option<NameMax>,
    #[serde(default)]
    not_in_names: String,
    types: Map<TypeRules>,
    literals: Literals,
    default_by: Map<String>,
    default_in_parentheses: Option<String>,
    identity: Identity,
    comments: Comments,
    length: Length,
    /// Kind of type → the SQL types a check can compare.
    own_types: Map<String>,
    schemas: Option<Schemas>,
    #[serde(default)]
    after_table: String,
    not_null: Option<NotNull>,
    keys: Keys,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Deserialize)]
struct Length {
    sql: String,
    not_on: Option<String>,
}

#[derive(Deserialize)]
struct Schemas {
    create: Option<String>,
    #[serde(default)]
    default: String,
    #[serde(default)]
    foreign_key: String,
    note: Option<String>,
}

#[derive(Deserialize)]
struct NameMax {
    length: usize,
    #[serde(rename = "in")]
    unit: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TypeRules {
    Sql(String),
    Many(Vec<TypeRule>),
    One(TypeRule),
}

#[derive(Deserialize)]
struct TypeRule {
    sql: String,
    #[serde(default)]
    with: Vec<String>,
    #[serde(default)]
    max: Map<u64>,
    #[serde(default)]
    key: bool,
    #[serde(default)]
    text: bool,
    note: Option<String>,
}

#[derive(Deserialize)]
struct Literals {
    boolean: (String, String),
    string: String,
    #[serde(default)]
    backslash_doubled: bool,
    special_numbers: Option<String>,
    date: String,
    datetime: String,
    separator: String,
    datetimetz: String,
    offset: String,
    binary: String,
    array: String,
}

#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
struct Identity {
    column: Option<String>,
    only_primary_key: bool,
    types: Map<String>,
    before: Vec<String>,
    before_data: Vec<String>,
    after_data: Vec<String>,
    key: Option<String>,
    note: Option<String>,
}

#[derive(Deserialize)]
struct Comments {
    in_table: Option<String>,
    in_column: Option<String>,
    table: Option<String>,
    column: Option<String>,
    note: Option<String>,
}

#[derive(Deserialize)]
struct NotNull {
    nullable: String,
    except: String,
}

#[derive(Deserialize)]
struct Keys {
    primary_key: String,
    unique: String,
    foreign_key: String,
    index: String,
    check: String,
    #[serde(default)]
    check_null: bool,
    #[serde(default)]
    check_not_on: Vec<String>,
    on_delete: Vec<String>,
    on_update: Vec<String>,
    #[serde(default)]
    on_delete_not_on: Vec<String>,
    #[serde(default)]
    one_cascade_path: bool,
    #[serde(default)]
    check_named: bool,
    #[serde(default)]
    foreign_key_named: bool,
    #[serde(default)]
    one_index_per_columns: bool,
    not_in_keys: Option<String>,
    max_bytes: Option<MaxBytes>,
}

#[derive(Deserialize)]
struct MaxBytes {
    total: u64,
    character: u64,
}

static RULES: LazyLock<Map<Rules>> = LazyLock::new(|| {
    let f: File = serde_json::from_str(include_str!("data/ddl.json")).expect("ddl.json");
    f.dialects
});

/// The databases there are rules for.
pub fn dialects() -> impl Iterator<Item = &'static str> {
    RULES.keys().map(String::as_str)
}

/// What is reported for every script of a dialect.
pub fn warnings(dialect: &str) -> &'static [String] {
    RULES.get(base_of(dialect)).map_or(&[], |r| &r.warnings)
}

/// A name in quotes.
pub fn quote(dialect: &str, name: &str) -> Result<String> {
    RULES.get(base_of(dialect)).map_or_else(|| refuse(format!("no rules for {dialect}")), |r| r.quote(name))
}

/// A text as a literal.
pub fn text(dialect: &str, s: &str) -> Result<String> {
    RULES.get(base_of(dialect)).map_or_else(|| refuse(format!("no rules for {dialect}")), |r| Ok(r.text(s)))
}

fn base_of(dialect: &str) -> &str {
    dialect.split('-').next().unwrap_or_default()
}

/// The tables cannot be made in this database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlError(String);

impl fmt::Display for DdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DdlError {}

type Result<T> = std::result::Result<T, DdlError>;

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(DdlError(why.into()))
}

/// Everything that makes the tables of a file in a database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    /// Statements before the data: what the file has for it, then the tables.
    pub before: Vec<String>,
    /// After the data: counters, comments, indexes, foreign keys, and what the file has for it.
    pub after: Vec<String>,
    /// What the database cannot do, and what was assumed.
    pub notes: Vec<String>,
    /// The tables in the order to fill them.
    pub order: Vec<String>,
    /// The tables are in the schemas of the file.
    pub schemas: bool,
}

/// A column with what a database has to know.
#[derive(Clone)]
struct Col {
    name: String,
    /// The name in the database.
    sql_name: String,
    position: usize,
    typ: Type,
    attrs: Attrs,
    default: Option<String>,
    choices: Vec<String>,
    /// The constraints that make sense.
    limits: IndexMap<String, String>,
    required: bool,
    unsigned: bool,
    identity: bool,
    /// Dialect → type.
    /// The type it has of its own in this database.
    own_type: Option<String>,
    /// The number of the next record, when the records are known.
    start: Option<i128>,
}

/// Where a table is in the database.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place {
    /// When the schemas are asked for, and the database has them.
    schema: Option<String>,
    name: String,
}

#[derive(Clone)]
struct Tab {
    name: String,
    place: Place,
    schema: Option<String>,
    description: Option<String>,
    primary_key: Vec<String>,
    columns: Vec<Col>,
    unique: Vec<Vec<String>>,
    index: Vec<Vec<String>>,
    foreign_keys: Vec<Fk>,
    notes: Vec<String>,
}

#[derive(Clone)]
struct Fk {
    columns: Vec<String>,
    table: String,
    target: Vec<String>,
    /// Empty when there is none.
    on_delete: String,
    on_update: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Delete,
    Update,
}

impl Event {
    const ALL: [Self; 2] = [Self::Delete, Self::Update];

    fn says(self) -> &'static str {
        if self == Self::Delete { "on delete" } else { "on update" }
    }

    fn known(self, k: &Keys) -> &[String] {
        if self == Self::Delete { &k.on_delete } else { &k.on_update }
    }
}

impl Fk {
    fn act(&self, e: Event) -> &str {
        if e == Event::Delete { &self.on_delete } else { &self.on_update }
    }

    fn drop_act(&mut self, e: Event) {
        if e == Event::Delete { &mut self.on_delete } else { &mut self.on_update }.clear();
    }

    /// Does the database know what it does then?
    fn known(&self, e: Event, k: &Keys) -> bool {
        e.known(k).contains(&dashed(self.act(e)))
    }
}

fn dashed(act: &str) -> String {
    act.replace(' ', "-")
}

impl Tab {
    /// The names of its columns in the database.
    fn in_db(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|n| self.columns.iter().find(|c| c.name == *n).map_or(n, |c| &c.sql_name).clone()).collect()
    }
}

/// Fills in `{name}` places.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([a-z_]+)\}").expect("a regular expression"));
    let value = |m: &Captures| values.iter().find(|(k, _)| *k == &m[1]).map_or_else(|| m[0].to_owned(), |(_, v)| (*v).to_owned());
    PLACE.replace_all(template, value).into_owned()
}

/// Records, and bytes, of one INSERT.
const ROWS: usize = 500;
const SIZE: usize = 500_000;

/// All the SQL that makes the tables and fills them, in the order to run it. `each` gets one statement at a time, without
/// the semicolon; it may be a script of the file, with several statements.
pub fn statements<E: From<DdlError>>(
    doc: &Doc,
    dialect: &str,
    script: &Script,
    mut each: impl FnMut(&str) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    steps(doc, dialect, script, |step| match step {
        Step::Sql(q) => each(q),
        Step::Data(d) => d.inserts(&mut each),
    })
}

/// What [`steps`] gives.
pub enum Step<'a> {
    /// A statement, or a script of the file.
    Sql(&'a str),
    /// The records of a table.
    Data(Data<'a>),
}

/// The records of a table, on their way into a database.
pub struct Data<'a> {
    table: &'a Table,
    columns: &'a [Col],
    rules: &'a Rules,
    db: &'a str,
    /// The table and its columns in SQL.
    target: String,
}

impl Data<'_> {
    /// As INSERT statements of many records each.
    pub fn inserts<E: From<DdlError>>(&self, mut each: impl FnMut(&str) -> std::result::Result<(), E>) -> std::result::Result<(), E> {
        let t = self.table;
        let head = format!("insert into {} values\n", self.target);
        let groups = if self.rules.keys.foreign_key == "in_table, target first" { levels(t) } else { vec![t.records.iter().collect()] };
        for group in groups {
            let (mut sql, mut count) = (head.clone(), 0);
            for r in group {
                let mut row = String::from("(");
                for (i, c) in self.columns.iter().enumerate() {
                    row += if i > 0 { ", " } else { "" };
                    match &r[c.position] {
                        Some(v) => row += &self.rules.value(v, c, c.typ, self.db)?,
                        None => row += "NULL",
                    }
                }
                row.push(')');
                if count == ROWS || count > 0 && sql.len() + row.len() > SIZE {
                    each(&sql)?;
                    (sql, count) = (head.clone(), 0);
                }
                sql += if count > 0 { ",\n" } else { "" };
                sql += &row;
                count += 1;
            }
            each(&sql)?;
        }
        Ok(())
    }

    /// The statement that takes what [`copy_into`](Self::copy_into) writes. Only PostgreSQL has one.
    pub fn copy(&self) -> Option<String> {
        (self.db == "postgres").then(|| format!("copy {} from stdin", self.target))
    }

    /// The records in the text format of COPY: much faster than INSERT. Unlike INSERT it does not turn a value into
    /// another type, which matters for a column with a `sql-type` of its own.
    pub fn copy_into(&self, out: &mut dyn Write) -> std::io::Result<()> {
        let mut line = String::new();
        for r in &self.table.records {
            line.clear();
            for (i, c) in self.columns.iter().enumerate() {
                line += if i > 0 { "\t" } else { "" };
                match &r[c.position] {
                    Some(v) => copy_field(&self.rules.value(v, c, c.typ, self.db).map_err(std::io::Error::other)?, &mut line),
                    None => line += "\\N",
                }
            }
            line.push('\n');
            out.write_all(line.as_bytes())?;
        }
        Ok(())
    }
}

/// A literal of PostgreSQL, a bare word or a text in quotes, as a field of COPY.
fn copy_field(literal: &str, out: &mut String) {
    let Some(text) = literal.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        *out += literal;
        return;
    };
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                chars.next(); // a quote is doubled
                out.push('\'');
            }
            '\\' => *out += "\\\\",
            '\n' => *out += "\\n",
            '\r' => *out += "\\r",
            '\t' => *out += "\\t",
            c => out.push(c),
        }
    }
}

/// The same as [`statements`], with the data of a table in one piece, for a database with a faster way than INSERT.
pub fn steps<E: From<DdlError>>(
    doc: &Doc,
    dialect: &str,
    script: &Script,
    mut step: impl FnMut(Step) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let db = base_of(dialect);
    let Some(rules) = RULES.get(db) else { return Err(DdlError(format!("no rules for {dialect}")).into()) };
    if let Some(t) = doc.tables.iter().find(|t| t.name.is_none()) {
        // the SQL of the file makes it, but under which name
        return Err(DdlError(format!("the data of table {} has nowhere to go: write # table name=…", t.position)).into());
    }
    if matches!(db, "mysql" | "mariadb") {
        // moments are written in UTC without saying so; a 0 stays a 0 in a numbered column; 0000-00-00 comes back as it was
        step(Step::Sql("set time_zone = '+00:00'"))?;
        step(Step::Sql("set sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO'"))?;
    }
    script.before.iter().try_for_each(|q| step(Step::Sql(q)))?;
    for n in &script.order {
        let Some(t) = doc.table(n) else { continue };
        if !t.read {
            return Err(DdlError(format!("{n}: the data in {} cannot be read", t.reference.as_deref().unwrap_or_default())).into());
        }
        if t.records.is_empty() {
            continue;
        }
        let tab = table(t, n, rules, dialect, script.schemas);
        let name = rules.full(&tab.place)?;
        let columns: Vec<Col> = tab.columns.into_iter().filter(|c| c.position < t.width.unwrap_or(0)).collect();
        let numbered = columns.iter().any(|c| c.identity);
        let own = |all: &'static [String]| {
            all.iter().filter(move |q| numbered && q.contains("identity_insert")).map(|q| fill(q, &[("table", &name)])).collect::<Vec<_>>()
        };
        own(&rules.identity.before_data).iter().try_for_each(|q| step(Step::Sql(q)))?;
        let names = rules.quote_all(&columns.iter().map(|c| c.sql_name.clone()).collect::<Vec<_>>())?;
        step(Step::Data(Data { table: t, columns: &columns, rules, db, target: format!("{name} ({names})") }))?;
        own(&rules.identity.after_data).iter().try_for_each(|q| step(Step::Sql(q)))?;
    }
    script.after.iter().try_for_each(|q| step(Step::Sql(q)))
}

/// The records in groups: those that refer to records of the same table come in a later group than these.
fn levels(t: &Table) -> Vec<Vec<&Record>> {
    let own = t.foreign_keys.iter().filter(|f| Some(&f.table) == t.name.as_ref());
    let links: Vec<(Vec<usize>, Vec<usize>)> = own.filter_map(|f| Some((t.positions(&f.columns)?, t.positions(&f.target)?))).collect();
    fn key<'r>(r: &'r Record, at: &[usize]) -> Vec<Option<&'r str>> {
        at.iter().map(|p| r[*p].as_deref()).collect()
    }
    let (mut left, mut out): (Vec<&Record>, Vec<_>) = (t.records.iter().collect(), Vec::new());
    while !links.is_empty() && !left.is_empty() {
        let there: Vec<HashSet<_>> = links.iter().map(|(_, b)| left.iter().map(|r| key(r, b)).collect()).collect();
        let waits = |r: &&Record| {
            links.iter().zip(&there).any(|((a, _), there)| {
                let k = key(r, a);
                !k.contains(&None) && there.contains(&k)
            })
        };
        let (later, ready): (Vec<_>, Vec<_>) = left.iter().copied().partition(waits);
        if ready.is_empty() {
            break; // a circle: the database will say so
        }
        out.push(ready);
        left = later;
    }
    if !left.is_empty() {
        out.push(left);
    }
    out
}

fn matches_whole(pattern: Option<&String>, s: &str) -> bool {
    pattern.is_some_and(|p| regex(p).is_match(s))
}

impl Rules {
    fn sql_type(&self, c: &Col, db: &str, key: bool, notes: &mut Vec<String>) -> Result<String> {
        if let Some(own) = &c.own_type {
            return Ok(own.clone());
        }
        let mut note = |n: &str| notes.push(format!("{}: {n}", c.name));
        if c.typ.array {
            return match self.types.get("array") {
                Some(TypeRules::Sql(sql)) => Ok(sql.replace("{type}", &self.sql_type(&Col { typ: c.typ.element(), ..c.clone() }, db, false, notes)?)),
                Some(TypeRules::One(r)) => {
                    note(r.note.as_deref().unwrap_or_default());
                    Ok(r.sql.clone())
                }
                _ => refuse(format!("{}: no arrays in {db}", c.name)),
            };
        }
        let (sql, rule) = self.type_rule(c, db, key)?;
        if let Some(n) = rule.and_then(|r| r.note.as_ref()) {
            note(n);
        }
        Ok(sql)
    }

    /// The SQL of a type that is no array, and the rule it is from.
    fn type_rule(&self, c: &Col, db: &str, key: bool) -> Result<(String, Option<&TypeRule>)> {
        let name = format!("{}{}", c.typ.name(), if c.unsigned && c.typ.is_integer() { " unsigned" } else { "" });
        let rules = match self.types.get(&name) {
            Some(TypeRules::Sql(sql)) => return Ok((sql.clone(), None)),
            Some(TypeRules::Many(all)) => &all[..],
            Some(TypeRules::One(r)) => std::slice::from_ref(r),
            None => &[],
        };
        let size = |k: &str| c.typ.param(k);
        for r in rules {
            let fits = r.with.iter().all(|k| size(k).is_some()) && r.max.iter().all(|(k, top)| size(k).is_none_or(|n| n <= *top));
            if !fits || r.key && !key {
                continue;
            }
            let sizes: Vec<(&str, String)> = ["length", "precision", "scale", "fraction"].into_iter().filter_map(|k| Some((k, size(k)?.to_string()))).collect();
            return Ok((fill(&r.sql, &sizes.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>()), Some(r)));
        }
        refuse(format!("{}: no type for {} in {db}", c.name, c.typ))
    }

    fn quote(&self, n: &str) -> Result<String> {
        if let Some(max) = &self.name_max
            && (if max.unit == "bytes" { n.len() } else { n.chars().count() }) > max.length
        {
            return refuse(format!("{}: the name is too long: {n}", self.name));
        }
        if n.contains(|c| self.not_in_names.contains(c)) {
            return refuse(format!("{}: a name cannot have {}: {n}", self.name, self.not_in_names));
        }
        let (a, b) = &self.quote;
        Ok(format!("{a}{}{b}", n.replace(b, &b.repeat(2))))
    }

    fn full(&self, p: &Place) -> Result<String> {
        let schema = p.schema.as_ref().map_or(Ok(String::new()), |s| Ok(self.quote(s)? + "."))?;
        Ok(schema + &self.quote(&p.name)?)
    }

    fn quote_all(&self, names: &[String]) -> Result<String> {
        Ok(names.iter().map(|n| self.quote(n)).collect::<Result<Vec<_>>>()?.join(", "))
    }

    fn text(&self, s: &str) -> String {
        let s = if self.literals.backslash_doubled { s.replace('\\', "\\\\") } else { s.to_owned() };
        self.literals.string.replace("{}", &s.replace('\'', "''"))
    }

    /// A value that is not null as a literal.
    fn value(&self, v: &str, c: &Col, typ: Type, db: &str) -> Result<String> {
        let lit = &self.literals;
        let wrong = || DdlError(format!("{}: {v:?} is not a {typ}", c.name));
        if typ.array {
            if lit.array == "json" {
                return Ok(self.text(v));
            }
            let one = typ.element();
            let elements = elements(v).ok_or_else(wrong)?;
            let elements = elements.into_iter().map(|x| match x {
                "null" => Ok(None),
                x if typ.name() != "json" && x.starts_with('"') => serde_json::from_str::<String>(x).map(Some).map_err(|_| wrong()),
                x => Ok(Some(x.to_owned())),
            });
            let elements = elements.collect::<Result<Vec<Option<String>>>>()?;
            if lit.array == "{}" {
                let one = |x: Option<String>| match x {
                    None => Ok("NULL".to_owned()),
                    Some(x) => {
                        let x = if typ.name() == "binary" { format!("\\x{}", hex(&base64(&x).ok_or_else(wrong)?)) } else { x };
                        Ok(format!("\"{}\"", x.replace('\\', "\\\\").replace('"', "\\\"")))
                    }
                };
                return Ok(self.text(&format!("{{{}}}", elements.into_iter().map(one).collect::<Result<Vec<_>>>()?.join(","))));
            }
            let all = elements.into_iter().map(|x| x.map_or_else(|| Ok("NULL".to_owned()), |x| self.value(&x, c, one, db)));
            return Ok(format!("[{}]", all.collect::<Result<Vec<_>>>()?.join(",")));
        }
        Ok(match typ.name() {
            "float" | "double" if matches!(v.trim_start_matches('-'), "NaN" | "Infinity") => match &lit.special_numbers {
                Some(s) => s.replace("{}", v),
                None => return refuse(format!("{} has no {v}", self.name)),
            },
            "float" | "double" if db == "oracle" => format!("to_binary_double('{v}')"),
            _ if typ.is_number() => v.to_owned(),
            "boolean" if typ.is_true(&c.attrs, v) => lit.boolean.0.clone(),
            "boolean" => lit.boolean.1.clone(),
            "date" => lit.date.replace("{}", v),
            "datetime" => lit.datetime.replace("{}", &v.replace('T', &lit.separator)),
            "datetimetz" => {
                let (n, fraction) = seconds(v).ok_or_else(wrong)?;
                let ((y, m, d), s) = (date_of(n.div_euclid(86_400)), n.rem_euclid(86_400));
                let fraction = if fraction.is_empty() { String::new() } else { format!(".{fraction}") };
                let offset = match lit.offset.as_str() {
                    "utc, left out" => "",
                    "+00:00" => "+00:00",
                    _ => " +00:00",
                };
                let v = format!("{y:04}-{m:02}-{d:02}{}{:02}:{:02}:{:02}{fraction}{offset}", lit.separator, s / 3600, s / 60 % 60, s % 60);
                lit.datetimetz.replace("{}", &v)
            }
            "binary" => lit.binary.replace("{}", &hex(&base64(v).ok_or_else(wrong)?)),
            _ => self.text(v),
        })
    }
}

/// The condition of the CHECK of a column. What cannot be checked is reported. `sql`: its type.
fn check(t: &Tab, c: &Col, db: &str, sql: &str, needed: bool, rules: &Rules, notes: &mut Vec<String>) -> Result<Option<String>> {
    let k = &rules.keys;
    let name = rules.quote(&c.sql_name)?;
    let mut left = |keys: &[&str], why: &str| {
        if !keys.is_empty() {
            notes.push(format!("{}: {} not checked: {why}", c.name, keys.join(", ")));
        }
    };
    let there = |keys: [&'static str; 2]| keys.into_iter().filter(|k| c.limits.contains_key(*k)).collect::<Vec<_>>();
    if c.limits.contains_key("pattern") {
        left(&["pattern"], "every database has its own regular expressions");
    }
    let (mut bounds, mut lengths) = (there(["min", "max"]), there(["len-min", "len-max"]));
    let all = [if c.choices.is_empty() { &[][..] } else { &["enum"] }, &bounds, &lengths].concat();
    let not_on = |what: &str| k.check_not_on.iter().any(|x| x == what);
    let changes = |f: &&Fk| {
        f.columns.contains(&c.name) && Event::ALL.iter().any(|e| f.known(*e, k) && not_on(&format!("{} {}", e.says().replace(' ', "-"), dashed(f.act(*e)))))
    };
    let kind = match c.typ.name() {
        "byte" | "short" | "int" | "long" | "decimal" | "double" => "number",
        "string" => "text",
        other => other,
    };
    let unknown = |own: &String| !own.is_empty() && !matches_whole(rules.own_types.get(kind), &own.to_lowercase());
    let why = if c.typ.array {
        "the column is an array"
    } else if c.own_type.as_ref().is_some_and(unknown) {
        "the type is written for this database"
    } else if c.identity && not_on("identity") {
        "the database numbers the column"
    } else if t.foreign_keys.iter().any(|f| changes(&f)) {
        "a foreign key changes the column"
    } else {
        ""
    };
    if !why.is_empty() {
        left(&all, why);
        return Ok(None);
    }

    let mut parts = Vec::new();
    if !c.choices.is_empty() {
        let one = |v: &String| if c.typ.is_integer() { rules.value(v, c, c.typ, db) } else { Ok(rules.text(v)) };
        parts.push(format!("{name} in ({})", c.choices.iter().map(one).collect::<Result<Vec<_>>>()?.join(", ")));
    }
    let compared = |k: &str| if k.ends_with("min") { ">=" } else { "<=" };
    if c.attrs.has("separator") {
        left(&[&bounds[..], &lengths].concat(), "they are for the parts of a value");
        (bounds, lengths) = (Vec::new(), Vec::new());
    }
    if let Some(typ) = c.attrs.get("parse-as") {
        left(&bounds, &format!("the column is a text, not a {typ}"));
    } else if !bounds.is_empty() && rules.type_rule(c, db, false)?.1.is_some_and(|r| r.text) {
        left(&bounds, "the database keeps the values as text");
    } else {
        for k in bounds {
            let bound = &c.limits[k];
            if bound.trim_start_matches('-') == "Infinity" && rules.literals.special_numbers.is_none() {
                left(&[k], &format!("the database has no {bound}"));
                continue;
            }
            let v = rules.value(bound, c, c.typ, db)?;
            // 0.1 of 32 bits is not 0.1 of 64
            let v = if c.typ.name() == "float" { format!("cast({v} as {sql})") } else { v };
            parts.push(format!("{name} {} {v}", compared(k)));
        }
    }
    if c.typ.name() != "string" {
        left(&lengths, "the column is no text in the database");
    } else if matches_whole(rules.length.not_on.as_ref(), sql) {
        left(&lengths, "the database does not count the characters of a long text");
    } else {
        for k in lengths {
            let n = c.limits[k].trim_start_matches('0');
            parts.push(format!("{} {} {}", fill(&rules.length.sql, &[("name", &name)]), compared(k), if n.is_empty() { "0" } else { n }));
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let all = parts.join(" and ");
    Ok(Some(if k.check_null && !needed { format!("{name} is null or ({all})") } else { all }))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A generated name that fits every database.
fn short(name: String) -> String {
    if name.len() <= 60 {
        return name;
    }
    let start: String = name.chars().take(40).collect();
    format!("{start}_{}", hex(&Sha256::digest(name.as_bytes())[..4]))
}

fn push_new<T: PartialEq>(all: &mut Vec<T>, x: T) {
    if !all.contains(&x) {
        all.push(x);
    }
}

/// Tables in the order to create them, with the foreign keys the database can have. `own`: tables made by other SQL.
fn ordered(mut all: Vec<Tab>, rules: &Rules, own: &HashSet<String>) -> Vec<Tab> {
    let k = &rules.keys;
    if k.foreign_key == "none" {
        return all;
    }
    if rules.schemas.as_ref().is_some_and(|s| s.foreign_key == "in one schema") {
        let schemas: HashMap<String, Option<String>> = all.iter().map(|t| (t.name.clone(), t.place.schema.clone())).collect();
        for t in &mut all {
            let (stay, apart): (Vec<_>, Vec<_>) = std::mem::take(&mut t.foreign_keys).into_iter().partition(|f| schemas.get(&f.table) == Some(&t.place.schema));
            t.foreign_keys = stay;
            t.notes.extend(apart.iter().map(|f| format!("the foreign key to {} is left out: it is in another schema", f.table)));
        }
    }
    let mut keys: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    for t in &all {
        let full = |u: &[String]| u.iter().all(|n| t.primary_key.contains(n) || t.columns.iter().any(|c| c.required && c.name == *n));
        let unique = t.unique.iter().filter(|u| k.unique != "index where not null" || full(u));
        keys.insert(t.name.clone(), std::iter::once(&t.primary_key).chain(unique).cloned().collect());
    }
    let target_first = k.foreign_key == "in_table, target first";
    let reach: IndexMap<String, HashSet<String>> = all.iter().map(|t| (t.name.clone(), HashSet::from([t.name.clone()]))).collect();
    let mut paths = [reach.clone(), reach];
    let (mut done, mut todo) = (Vec::new(), all);
    while !todo.is_empty() {
        let left: HashSet<String> = todo.iter().map(|t| t.name.clone()).collect();
        let waits = |t: &Tab| t.foreign_keys.iter().any(|f| f.table != t.name && left.contains(&f.table));
        let next = if target_first { todo.iter().position(|t| !waits(t)).unwrap_or(0) } else { 0 };
        let mut t = todo.remove(next);
        for mut f in std::mem::take(&mut t.foreign_keys) {
            if let Some(keys) = keys.get(&f.table).filter(|_| !own.contains(&f.table)) {
                let sorted = |k: &[String]| {
                    let mut k = k.to_vec();
                    k.sort();
                    k
                };
                let Some(key) = keys.iter().find(|k| sorted(k) == sorted(&f.target)) else {
                    t.notes.push(format!("the foreign key to {} is left out: its target is no key", f.table));
                    continue;
                };
                // the last one, when a column is there twice
                let pair = |n: &String| f.target.iter().rposition(|x| x == n).map(|i| f.columns[i].clone()).unwrap_or_default();
                f.columns = key.iter().map(pair).collect();
                f.target.clone_from(key);
            }
            if target_first && f.table != t.name && left.contains(&f.table) {
                t.notes.push(format!("the foreign key to {} is left out: it closes a circle", f.table));
                continue;
            }
            let cols: Vec<&Col> = t.columns.iter().filter(|c| f.columns.contains(&c.name)).collect();
            let needed: Vec<&&Col> = cols.iter().filter(|c| c.required || t.primary_key.contains(&c.name)).collect();
            for (e, reach) in Event::ALL.into_iter().zip(&mut paths) {
                if !f.known(e, k) {
                    continue;
                }
                let (act, says) = (f.act(e).to_owned(), e.says());
                let refused = k.on_delete_not_on.iter().any(|x| match x.as_str() {
                    "identity" => cols.iter().any(|c| c.identity),
                    "set-null: required" => act == "set null" && !needed.is_empty(),
                    _ => act == "set default" && needed.iter().any(|c| c.default.is_none() && !c.attrs.has("default-by")),
                });
                if refused {
                    t.notes.push(format!("no {says} {act} from {}: the database does not allow it for these columns", f.table));
                    f.drop_act(e);
                } else if k.one_cascade_path {
                    let below = reach.get(&t.name).cloned().unwrap_or_default();
                    if reach.values().any(|to| to.contains(&f.table) && !to.is_disjoint(&below)) {
                        t.notes.push(format!("no {says} {act} from {}: the database allows one path", f.table));
                        f.drop_act(e);
                    } else {
                        for to in reach.values_mut().filter(|to| to.contains(&f.table)) {
                            to.extend(below.iter().cloned());
                        }
                    }
                }
            }
            t.foreign_keys.push(f);
        }
        done.push(t);
    }
    done
}

#[derive(Default)]
struct Created {
    before: Vec<String>,
    after: Vec<String>,
    foreign_keys: Vec<String>,
    notes: Vec<String>,
}

fn create(t: &Tab, db: &str, rules: &Rules, tables: &HashMap<String, Tab>) -> Result<Created> {
    static LENGTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A(varchar|varbinary|char|binary)\((\d+)\)").expect("a regular expression"));
    static FRACTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\((\d)\)").expect("a regular expression"));
    let (k, comments) = (&rules.keys, &rules.comments);
    let mut out = Created { notes: t.notes.clone(), ..Created::default() };
    let (table, table_text) = (rules.full(&t.place)?, rules.text(&t.place.name));
    let schema_text = rules.text(t.place.schema.as_deref().or(rules.schemas.as_ref().map(|s| s.default.as_str())).unwrap_or_default());
    let mut taken = HashSet::new();
    if let Some(c) = t.columns.iter().find(|c| !taken.insert(&c.sql_name)) {
        return refuse(format!("{}: two columns are called {} in the database", t.name, c.sql_name));
    }
    if let Some(s) = t.schema.as_ref().filter(|_| t.place.schema.is_none()) {
        out.notes.push(format!("schema {s} is not used: the table goes where the connection points"));
    }
    let sets = t.unique.iter().chain(&t.index).chain(t.foreign_keys.iter().map(|f| &f.columns));
    let keyed: HashSet<&String> = t.primary_key.iter().chain(sets.flatten()).collect();
    let is_key = |c: &Col| keyed.contains(&c.name) || !c.choices.is_empty();
    let sql: HashMap<&str, String> =
        t.columns.iter().map(|c| Ok((c.name.as_str(), rules.sql_type(c, db, is_key(c), &mut Vec::new())?))).collect::<Result<_>>()?;
    let notes = &mut out.notes;
    let mut fits = |names: &[String]| {
        let types = || names.iter().filter_map(|n| sql.get(n.as_str()));
        if types().any(|s| matches_whole(k.not_in_keys.as_ref(), s)) {
            notes.push(format!("a key on {} is left out: its type cannot be in a key", names.join(",")));
            return false;
        }
        if let Some(max) = &k.max_bytes {
            let size = |s: &String| {
                LENGTH.captures(s).map_or(8, |m| m[2].parse::<u64>().unwrap_or(u64::MAX).saturating_mul(if m[1].ends_with("char") { max.character } else { 1 }))
            };
            if types().map(size).fold(0, u64::saturating_add) > max.total {
                notes.push(format!("a key on {} is left out: it is longer than {} bytes", names.join(","), max.total));
                return false;
            }
        }
        true
    };
    let pk: &[String] = if t.primary_key.is_empty() || fits(&t.primary_key) { &t.primary_key } else { &[] };
    let (mut unique, mut index): (Vec<&Vec<String>>, Vec<&Vec<String>>) = (Vec::new(), Vec::new());
    for u in t.unique.iter().filter(|u| fits(u)).filter(|u| u[..] != *pk) {
        push_new(&mut unique, u);
    }
    for x in t.index.iter().filter(|x| fits(x)) {
        if !k.one_index_per_columns {
            index.push(x);
        } else if x[..] != *pk && !unique.contains(&x) {
            push_new(&mut index, x);
        }
    }
    let foreign_keys: Vec<&Fk> = t.foreign_keys.iter().filter(|f| fits(&f.columns)).collect();

    let (mut lines, mut extra) = (Vec::new(), Vec::new());
    let mut pk_done = false;
    for c in &t.columns {
        let (n, name) = (&c.name, rules.quote(&c.sql_name)?);
        let mut ty = rules.sql_type(c, db, is_key(c), &mut out.notes)?;
        if c.identity {
            ty = rules.identity.types.get(&ty).cloned().unwrap_or(ty);
        }
        let needed = c.required || t.primary_key.contains(n);
        let plain = ty.clone();
        if let Some(x) = rules.not_null.as_ref().filter(|x| !needed && !ty.starts_with(&x.except)) {
            ty = x.nullable.replace("{type}", &ty);
        }
        let name_text = rules.text(&c.sql_name);
        let filled = [
            ("table", table.as_str()),
            ("name", &name),
            ("type", &plain),
            ("table_text", &table_text),
            ("name_text", &name_text),
            ("schema_text", &schema_text),
        ];
        let mut line = format!("{name} {ty}");
        if c.identity {
            let i = &rules.identity;
            match i.column.as_ref().filter(|_| !i.only_primary_key || *pk == [n.clone()]) {
                None => out.notes.push(format!("{n}: {}", i.note.as_deref().unwrap_or("no numbering of new records outside the primary key"))),
                Some(column) => {
                    let sequence = rules.full(&Place { name: short(format!("seq_{}_{n}", t.name)), ..t.place.clone() })?;
                    let sequence_text = rules.text(&sequence);
                    let filled = [&filled[..], &[("sequence", &sequence), ("sequence_text", &sequence_text)]].concat();
                    for x in &i.before {
                        let start = c.start.filter(|_| x.starts_with("create sequence")).map_or(String::new(), |n| format!(" start with {n}"));
                        out.before.push(fill(x, &filled) + &start);
                    }
                    line = fill(column, &filled);
                    pk_done |= i.only_primary_key;
                    out.after.extend(i.after_data.iter().filter(|x| !x.contains("identity_insert")).map(|x| fill(x, &filled)));
                    let leads = |key: &[String]| key.first() == Some(n);
                    if let Some(key) = i.key.as_ref().filter(|_| !leads(pk) && !unique.iter().any(|u| leads(u))) {
                        extra.push(fill(key, &filled));
                    }
                    if let Some(note) = i.note.as_ref().filter(|_| c.start.is_none()) {
                        out.notes.push(format!("{n}: {note}"));
                    }
                }
            }
        }
        if let Some(by) = c.attrs.get("default-by") {
            match rules.default_by.get(by) {
                None => out.notes.push(format!("{n}: no default for {by}")),
                Some(x) => {
                    let fraction = FRACTION.captures(&ty).map_or("0".to_owned(), |m| m[1].to_owned());
                    line += &format!(" default {}", x.replace("{fraction}", &fraction));
                }
            }
        } else if let Some(v) = &c.default {
            let x = rules.value(v, c, c.typ, db)?;
            let wrapped = rules.default_in_parentheses.as_ref().is_some_and(|p| Regex::new(&format!(r"\A(?:{p})")).is_ok_and(|r| r.is_match(&ty)));
            line += &if wrapped { format!(" default ({x})") } else { format!(" default {x}") };
        }
        if needed && rules.not_null.is_none() && !(pk_done && *pk == [n.clone()]) {
            line += " not null";
        }
        if let Some(d) = c.attrs.get("description").filter(|d| !d.is_empty()) {
            let text = rules.text(d);
            let filled = [&filled[..], &[("text", &text)]].concat();
            if let Some(x) = &comments.in_column {
                line += &fill(x, &filled);
            } else if let Some(x) = &comments.column {
                out.after.push(fill(x, &filled));
            } else {
                out.notes.extend(comments.note.clone());
            }
        }
        if let Some(condition) = check(t, c, db, &sql[n.as_str()], needed, rules, &mut out.notes)? {
            let own = || rules.quote(&short(format!("ck_{}_{n}", t.name)));
            if k.check != "in_table" {
                out.after.push(format!("alter table {table} add constraint {} check ({condition})", own()?));
            } else if k.check_named {
                line += &format!(" constraint {} check ({condition})", own()?);
            } else {
                line += &format!(" check ({condition})");
            }
        }
        lines.push(line);
    }
    lines.append(&mut extra);
    if !pk.is_empty() && k.primary_key == "none" {
        out.notes.push("the primary key is not checked".to_owned());
    } else if !pk.is_empty() && !pk_done {
        lines.push(format!("primary key ({})", rules.quote_all(&t.in_db(pk))?));
    }
    for (i, u) in unique.into_iter().enumerate() {
        let full = u.iter().all(|n| pk.contains(n) || t.columns.iter().any(|c| c.required && c.name == *n));
        let names = rules.quote_all(&t.in_db(u))?;
        if k.unique == "none" {
            out.notes.push("no unique keys".to_owned());
        } else if k.unique == "ok" || full {
            lines.push(format!("unique ({names})"));
        } else {
            // nulls would count as equal
            let some = t.in_db(u).iter().map(|n| Ok(format!("{} is not null", rules.quote(n)?))).collect::<Result<Vec<_>>>()?.join(" and ");
            out.after.push(format!("create unique index {} on {table} ({names}) where {some}", rules.quote(&short(format!("uq_{}_{i}", t.name)))?));
        }
    }
    for (i, x) in index.into_iter().enumerate() {
        if k.index == "none" {
            out.notes.push("no indexes".to_owned());
        } else {
            out.after.push(format!("create index {} on {table} ({})", rules.quote(&short(format!("ix_{}_{i}", t.name)))?, rules.quote_all(&t.in_db(x))?));
        }
    }
    for (i, f) in foreign_keys.into_iter().enumerate() {
        if k.foreign_key == "none" {
            out.notes.push("no foreign keys".to_owned());
            continue;
        }
        let to = &tables[&f.table];
        let (columns, target) = (rules.quote_all(&t.in_db(&f.columns))?, rules.quote_all(&to.in_db(&f.target))?);
        let mut q = format!("foreign key ({columns}) references {} ({target})", rules.full(&to.place)?);
        for e in Event::ALL {
            let (act, says) = (f.act(e), e.says());
            if matches!(act, "" | "no action") {
            } else if f.known(e, k) {
                q += &format!(" {says} {act}");
            } else {
                out.notes.push(format!("no {says} {act}"));
            }
        }
        if k.foreign_key.starts_with("in_table") {
            lines.push(q);
        } else if k.foreign_key_named {
            out.foreign_keys.push(format!("alter table {table} add constraint {} {q}", rules.quote(&short(format!("fk_{}_{i}", t.name)))?));
        } else {
            out.foreign_keys.push(format!("alter table {table} add {q}"));
        }
    }
    let key = if pk.is_empty() { "tuple()".to_owned() } else { format!("({})", rules.quote_all(&t.in_db(pk))?) };
    let mut end = rules.after_table.replace("{key}", &key);
    if let Some(d) = t.description.as_deref().filter(|d| !d.is_empty()) {
        let text = rules.text(d);
        let filled = [("table", table.as_str()), ("table_text", &table_text), ("schema_text", &schema_text), ("text", &text)];
        if let Some(x) = &comments.in_table {
            end += &fill(x, &filled);
        } else if let Some(x) = &comments.table {
            out.after.push(fill(x, &filled));
        } else {
            out.notes.extend(comments.note.clone());
        }
    }
    out.before.push(format!("create table {table} (\n  {}\n){end}", lines.join(",\n  ")));
    out.notes.sort();
    out.notes.dedup();
    Ok(out)
}

/// A table of a file, its columns in the order of the data.
fn table(t: &Table, name: &str, rules: &Rules, dialect: &str, schemas: bool) -> Tab {
    let string = Type::parse("string").expect("a type");
    let (mut columns, mut notes) = (Vec::new(), Vec::new());
    for c in &t.columns {
        let a = &c.attrs;
        let name = c.name().map_or_else(|| format!("column_{}", a.get("index").unwrap_or_default()), str::to_owned);
        let typ = c.typ().unwrap_or_else(|| {
            notes.push(format!("{name}: no type: taken for a text"));
            string
        });
        let numbers = || t.records.iter().filter_map(|r| r[c.position?].as_deref()?.parse::<i128>().ok());
        let last = if a.flag("identity") { numbers().max() } else { None };
        columns.push(Col {
            position: c.position.or(c.index).unwrap_or(usize::MAX),
            typ,
            default: a.get("default").map(|d| if a.get("escape") == Some("backslash") { unescape(d) } else { d.to_owned() }),
            choices: a.get("enum").map(|e| e.split('|').map(str::to_owned).collect()).unwrap_or_default(),
            required: a.flag("required"),
            unsigned: a.flag("unsigned"),
            identity: a.flag("identity"),
            own_type: own_type(a, dialect),
            start: t.read.then(|| last.unwrap_or(0).max(0) + 1),
            attrs: a.clone(),
            limits: c.limits.clone(),
            sql_name: a.get("sql-name").unwrap_or(&name).to_owned(),
            name,
        });
    }
    for p in (0..t.width.unwrap_or(0)).filter(|p| t.column_at(*p).is_none()) {
        let cell = t.header_cells.as_ref().map(|h| h[p].clone()).filter(|h| !h.is_empty());
        let name = cell.unwrap_or_else(|| format!("column_{p}"));
        notes.push(format!("{name}: not described: taken for a text"));
        columns.push(Col {
            sql_name: name.clone(),
            name,
            limits: IndexMap::new(),
            position: p,
            typ: string,
            attrs: Attrs::new(),
            default: None,
            choices: Vec::new(),
            required: false,
            unsigned: false,
            identity: false,
            own_type: None,
            start: None,
        });
    }
    columns.sort_by_key(|c| c.position);
    let single = columns.iter().filter(|c| c.attrs.flag("unique")).map(|c| vec![c.name.clone()]);
    Tab {
        name: name.to_owned(),
        place: Place {
            schema: t.keys.get("schema").filter(|_| schemas && rules.schemas.is_some()).map(str::to_owned),
            name: t.keys.get("sql-name").unwrap_or(name).to_owned(),
        },
        schema: t.keys.get("schema").map(str::to_owned),
        description: t.keys.get("description").map(str::to_owned),
        primary_key: t.primary_key.clone(),
        unique: t.unique.iter().cloned().chain(single).collect(),
        index: t.index.clone(),
        foreign_keys: (t.foreign_keys.iter())
            .map(|f| Fk {
                columns: f.columns.clone(),
                table: f.table.clone(),
                target: f.target.clone(),
                on_delete: f.on_delete.as_deref().unwrap_or_default().replace('-', " "),
                on_update: f.on_update.as_deref().unwrap_or_default().replace('-', " "),
            })
            .collect(),
        columns,
        notes,
    }
}

/// Is SQL written for this dialect meant for this target? `postgres-17` is for `postgres`, `postgres-17` and `postgres-17-1`.
pub fn matches(written: &str, target: &str) -> bool {
    written.split('-').zip(target.split('-')).all(|(a, b)| a == b)
}

/// The type a column has of its own in a database: the closest version counts, then the shortest, then the last.
fn own_type(a: &Attrs, target: &str) -> Option<String> {
    let parts = |d: &str| d.split('-').count();
    let dialects = a.keys().filter_map(|k| Some((k, CORE.dialect_of_type(k)?))).filter(|(_, d)| matches(d, target));
    let (key, _) = dialects.max_by_key(|(_, d)| (parts(d).min(parts(target)), Reverse(parts(d))))?;
    a.get(key).map(|t| t.trim_matches(' ').to_owned())
}

fn check_target(dialect: &str) -> Result<()> {
    if CORE.is_dialect(dialect) { Ok(()) } else { refuse(format!("{dialect} is no SQL dialect: write it like postgres or mysql-8-4")) }
}

/// The SQL written in the file for a database, in the order to run it: `sql-pre-data`, `sql-post-data`, then the queries
/// of `sql-dql`, which are no part of loading. `keyword`: only these lines. Scripts are read; nothing is run.
pub fn sql_for(doc: &Doc, dialect: &str, keyword: Option<&str>) -> Result<Vec<String>> {
    check_target(dialect)?;
    let all = ["sql-pre-data", "sql-post-data", "sql-dql"];
    let of = |kind: &str| doc.sql.iter().filter(move |s| s.keyword == kind && matches(&s.dialect, dialect)).collect::<Vec<_>>();
    all.iter().filter(|k| keyword.is_none_or(|only| only == **k)).flat_map(|k| of(k)).map(|s| statement(doc, s)).collect()
}

/// The SQL of a line, or of the script it names.
fn statement(doc: &Doc, s: &Sql) -> Result<String> {
    match &s.source {
        SqlSource::Statement(text) => Ok(text.clone()),
        SqlSource::Script(path) => {
            let why = |what| DdlError(format!("line {}: the script {path} {what}", s.line));
            let raw = doc.open(path).ok_or_else(|| why("cannot be read"))?;
            let text = std::str::from_utf8(raw.strip_prefix(BOM).unwrap_or(&raw)).map_err(|_| why("is not UTF-8"))?;
            Ok(text.trim().to_owned())
        }
    }
}

/// The name of a table of a script, in quotes, as the database knows it.
pub fn full_name(doc: &Doc, dialect: &str, script: &Script, name: &str) -> Result<String> {
    let Some(rules) = RULES.get(base_of(dialect)) else { return refuse(format!("no rules for {dialect}")) };
    doc.table(name).map_or_else(|| refuse(format!("no table {name}")), |t| rules.full(&table(t, name, rules, dialect, script.schemas).place))
}

/// Everything that makes the tables of a file in a database: `postgres`, `mysql`, or with a version, `postgres-17`.
/// The tables go where the connection points.
pub fn script(doc: &Doc, dialect: &str) -> Result<Script> {
    make(doc, dialect, false)
}

/// The same with each table in its `schema=`. It makes the schemas that are not there.
pub fn script_in_schemas(doc: &Doc, dialect: &str) -> Result<Script> {
    make(doc, dialect, true)
}

fn make(doc: &Doc, dialect: &str, schemas: bool) -> Result<Script> {
    static CREATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\Acreate\s+table\b").expect("a regular expression"));
    check_target(dialect)?;
    let db = base_of(dialect);
    let Some(rules) = RULES.get(db) else {
        return refuse(format!("no rules for {dialect}; there are rules for {}", dialects().collect::<Vec<_>>().join(", ")));
    };
    let mut out = Script { schemas, ..Script::default() };
    let (mut own, mut last): (IndexMap<usize, Vec<String>>, Vec<String>) = (IndexMap::new(), Vec::new());
    for s in doc.sql.iter().filter(|s| s.keyword != "sql-dql" && matches(&s.dialect, dialect)) {
        let sql = statement(doc, s)?.trim_end_matches([';', ' ', '\n']).to_owned();
        match s.table {
            _ if s.keyword == "sql-post-data" => last.push(sql),
            Some(t) if CREATE.is_match(&sql) => own.entry(t).or_default().push(sql),
            _ => out.before.push(sql),
        }
    }
    let mut all = Vec::new();
    for t in &doc.tables {
        match &t.name {
            Some(n) => all.push(table(t, n, rules, dialect, schemas)),
            None if own.contains_key(&t.position) => {}
            None => return refuse(format!("table {} has no name: write # table name=…", t.position)),
        }
    }
    let position = |name: &str| doc.table(name).map_or(usize::MAX, |t| t.position);
    let made: HashSet<String> = all.iter().filter(|t| own.contains_key(&position(&t.name))).map(|t| t.name.clone()).collect();
    let mut foreign_keys = Vec::new();
    let tables: HashMap<String, Tab> = all.iter().map(|t| (t.name.clone(), t.clone())).collect();
    let (mut there, mut made_schemas) = (HashSet::new(), HashSet::new());
    for t in ordered(all, rules, &made) {
        out.order.push(t.name.clone());
        if let Some(sql) = own.shift_remove(&position(&t.name)) {
            out.before.extend(sql);
            out.notes.push(format!("{}: made by the SQL in the file", t.name));
            continue;
        }
        if !there.insert(t.place.clone()) {
            let hint = if schemas || t.schema.is_none() { "" } else { "; they may be in different schemas: ask for schemas" };
            return refuse(format!("two tables are called {} in the database{hint}", t.place.name));
        }
        if let (Some(s), Some(rule)) = (&t.place.schema, &rules.schemas)
            && made_schemas.insert(s.clone())
        {
            if let Some(sql) = &rule.create {
                let name = rules.quote(s)?;
                out.before.push(fill(sql, &[("schema", &name), ("schema_text", &rules.text(s)), ("schema_name_text", &rules.text(&name))]));
            }
            out.notes.extend(rule.note.iter().map(|n| format!("{s}: {n}")));
        }
        let mut c = create(&t, db, rules, &tables)?;
        out.before.append(&mut c.before);
        out.after.append(&mut c.after);
        foreign_keys.append(&mut c.foreign_keys);
        out.notes.extend(c.notes.iter().map(|n| format!("{}: {n}", t.name)));
    }
    out.before.extend(own.into_values().flatten()); // tables without a name
    out.after.append(&mut foreign_keys);
    out.after.append(&mut last);
    out.notes.extend_from_slice(&rules.warnings);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialects_with_versions() {
        assert!(matches("postgres-17", "postgres-17-1") && matches("postgres-17-1", "postgres-17") && matches("postgres-17", "postgres"));
        assert!(!matches("postgres-1", "postgres-17") && !matches("postgres-17-2", "postgres-17-1") && !matches("mysql", "postgres"));
        let doc = crate::parse(b"# texttables=1\n# table name=t\na\n1\n");
        for dialect in ["mysql-8.4", "postgres-", "Postgres"] {
            assert!(script(&doc, dialect).is_err() && sql_for(&doc, dialect, None).is_err(), "{dialect}");
        }
    }

    #[test]
    fn fields_of_copy() {
        let field = |v: &str| {
            let mut out = String::new();
            copy_field(v, &mut out);
            out
        };
        assert_eq!(["1.50", "true", "''", "'it''s'", "''''", r"'\N'"].map(field), ["1.50", "true", "", "it's", "'", r"\\N"]);
        assert_eq!(field("'a\tb\nc\r'"), r"a\tb\nc\r");
        let text =
            "# texttables=1\n# table name=t\n# column name=a type=int\n# column name=b type=string null=-\n# column name=c type=binary\na;b;c\n1;-;AP8=\n;;\n";
        let doc = crate::parse(text.as_bytes());
        let script = script(&doc, "postgres").unwrap();
        let mut seen = Vec::new();
        steps::<DdlError>(&doc, "postgres", &script, |s| {
            if let Step::Data(d) = s {
                d.copy_into(&mut seen).unwrap();
                assert_eq!(d.copy().unwrap(), "copy \"t\" (\"a\", \"b\", \"c\") from stdin");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(String::from_utf8(seen).unwrap(), "1\t\\N\t\\\\x00ff\n\\N\t\t\\\\x\n");
    }
}
