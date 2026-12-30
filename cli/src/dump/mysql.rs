//! The catalogue of MySQL and MariaDB.

use std::sync::LazyLock;

use regex::Regex;
use txtab::{IndexMap, ddl};

use super::check;
use super::{Catalogue, Column, ForeignKey, Found, Names, Source, base64, from_hex};
use crate::error::Result;

fn regex(s: &str) -> Regex {
    Regex::new(s).expect("a regular expression")
}

/// Type, unsigned, and whether the type of the database has to be kept too.
fn type_of(t: &str) -> (String, bool, bool) {
    static WIDTH: LazyLock<Regex> = LazyLock::new(|| regex(r"\A((?:tiny|small|medium|big)?int)\(\d+\)\z"));
    static SIZED: LazyLock<Regex> = LazyLock::new(|| regex(r"\A(varchar|decimal|varbinary|datetime|time|timestamp|char|binary)(?:\((\d+)(?:,(\d+))?\))?\z"));
    let b = t.to_lowercase();
    let b = b.strip_suffix(" zerofill").unwrap_or(&b);
    let (b, unsigned) = b.strip_suffix(" unsigned").map_or((b, false), |b| (b, true));
    // the width is for showing only
    let b = if b == "tinyint(1)" && !unsigned { b.into() } else { WIDTH.replace(b, "$1") };
    let known = match &b[..] {
        "tinyint(1)" => "boolean",
        "tinyint" => "byte",
        "smallint" => "short",
        "int" => "int",
        "bigint" => "long",
        "double" | "float" if !unsigned => &b,
        "longtext" => "string",
        "longblob" => "binary",
        "date" | "json" | "uuid" => &b,
        _ => "",
    };
    if !known.is_empty() {
        return (known.into(), unsigned, false);
    }
    if let Some(m) = SIZED.captures(&b).filter(|_| !unsigned) {
        let n = m.get(2).map_or("0", |n| n.as_str());
        let (typ, kept) = match &m[1] {
            "varchar" => (format!("string({n})"), false),
            "decimal" => (format!("decimal({n},{})", m.get(3).map_or("0", |s| s.as_str())), false),
            "varbinary" => (format!("binary({n})"), false),
            "timestamp" => (format!("datetimetz({n})"), true),
            "char" => (format!("string({n})"), true),
            "binary" => (format!("binary({n})"), true),
            kind => (format!("{kind}({n})"), false),
        };
        return (typ, false, kept);
    }
    let typ = match &b[..] {
        "mediumint" => return ("int".into(), unsigned, true),
        b if b.starts_with("bit") => return ("long".into(), true, true),
        b if b.starts_with("decimal") => return (b.to_owned(), false, true),
        b if b.starts_with("double") => "double",
        b if b.starts_with("float") => "float",
        b if b.starts_with("year") => "short",
        b if b.contains("blob") => "binary",
        _ => "string",
    };
    (typ.into(), false, true)
}

struct Info {
    name: String,
    typ: String,
    nullable: bool,
    default: Option<String>,
    extra: String,
    about: Option<String>,
    /// Of its texts.
    collation: String,
}

struct Part {
    unique: bool,
    column: Option<String>,
    /// None of what the format cannot say.
    plain: bool,
}

struct Link {
    column: String,
    here: bool,
    table: String,
    target: String,
    on_delete: String,
    on_update: String,
}

pub struct MySql {
    dialect: &'static str,
    /// The tables and their comments.
    tables: IndexMap<String, Option<String>>,
    columns: IndexMap<String, Vec<Info>>,
    /// By table and name.
    indexes: IndexMap<String, IndexMap<String, Vec<Part>>>,
    links: IndexMap<String, IndexMap<String, Vec<Link>>>,
    checks: IndexMap<String, Vec<Option<Vec<check::Token>>>>,
}

pub fn read(s: &Source, dialect: &'static str) -> Result<MySql> {
    for set in ["set time_zone='+00:00'", "set transaction isolation level repeatable read", "start transaction with consistent snapshot, read only"] {
        s.execute(set)?;
    }
    for (what, table, column) in
        [("view", "views", "table"), ("trigger", "triggers", "trigger"), ("function or procedure", "routines", "routine"), ("event", "events", "event")]
    {
        s.no_of(what, &format!("select count(*) from information_schema.{table} where {column}_schema=database()"))?;
    }
    let mut out =
        MySql { dialect, tables: IndexMap::new(), columns: IndexMap::new(), indexes: IndexMap::new(), links: IndexMap::new(), checks: IndexMap::new() };
    for r in s.query(
        "select table_name, table_comment, create_options from information_schema.tables where table_schema=database() and table_type='BASE TABLE' order by 1",
    )? {
        s.no("partitioning of a table", usize::from(r[2].as_ref().is_some_and(|o| o.contains("partitioned"))));
        out.tables.insert(r[0].clone().unwrap_or_default(), r[1].clone());
    }
    for r in s.query(
        "select table_name, column_name, column_type, is_nullable, column_default, extra, column_comment, collation_name from information_schema.columns
         where table_schema=database() order by table_name, ordinal_position",
    )? {
        let get = |i: usize| r[i].clone().unwrap_or_default();
        let c = Info { name: get(1), typ: get(2), nullable: get(3) != "NO", default: r[4].clone(), extra: get(5), about: r[6].clone(), collation: get(7) };
        out.columns.entry(get(0)).or_default().push(c);
    }
    let expression = if dialect == "mysql" { "expression" } else { "null" };
    for r in s.query(&format!(
        "select table_name, index_name, non_unique, column_name, sub_part is null and index_type='BTREE' and {expression} is null and collation='A'
         from information_schema.statistics where table_schema=database() order by table_name, index_name, seq_in_index"
    ))? {
        let get = |i: usize| r[i].clone().unwrap_or_default();
        let p = Part { unique: get(2) == "0", column: r[3].clone(), plain: get(4) == "1" };
        out.indexes.entry(get(0)).or_default().entry(get(1)).or_default().push(p);
    }
    for r in s.query(
        "select k.table_name, k.constraint_name, k.column_name, k.referenced_table_schema=database(), k.referenced_table_name, k.referenced_column_name, r.delete_rule, r.update_rule
         from information_schema.key_column_usage k join information_schema.referential_constraints r on r.constraint_schema=k.table_schema and r.constraint_name=k.constraint_name and r.table_name=k.table_name
         where k.table_schema=database() and k.referenced_table_name is not null order by 1, 2, k.ordinal_position",
    )? {
        let get = |i: usize| r[i].clone().unwrap_or_default();
        let l = Link { column: get(2), here: get(3) == "1", table: get(4), target: get(5), on_delete: get(6), on_update: get(7) };
        out.links.entry(get(0)).or_default().entry(get(1)).or_default().push(l);
    }
    // old servers have no such table, and no CHECK
    if s.query("select 1 from information_schema.tables where table_schema='information_schema' and lower(table_name)='check_constraints'")?.is_empty() {
        return Ok(out);
    }
    let checks = if dialect == "mysql" {
        "select t.table_name, check_clause, t.enforced='YES' from information_schema.check_constraints c join information_schema.table_constraints t
         on t.constraint_schema=c.constraint_schema and t.constraint_name=c.constraint_name and t.constraint_type='CHECK' where t.table_schema=database() order by 1, c.constraint_name"
    } else {
        "select table_name, check_clause, 1 from information_schema.check_constraints where constraint_schema=database() order by 1, constraint_name"
    };
    for r in s.query(checks)? {
        let get = |i: usize| r[i].clone().unwrap_or_default();
        // MySQL shows 'x' as \'x\'
        let clause = if dialect == "mysql" { get(1).replace("\\'", "'") } else { get(1) };
        out.checks.entry(get(0)).or_default().push(check::tokens(&clause).filter(|_| get(2) == "1"));
    }
    Ok(out)
}

impl MySql {
    fn default(&self, s: &Source, c: &mut Column, d: &str, extra: &str) {
        static TEXT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)\A'((?:[^']|'')*)'\z"));
        static ESCAPE: LazyLock<Regex> = LazyLock::new(|| regex(r"\\(.)"));
        static NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"\A(?:-?[0-9.]+|b'[01]*')\z"));
        if d.to_lowercase().starts_with("current_timestamp") {
            return c.attrs.set("default-by", "now");
        }
        let (mut d, mut expression) = (d.to_owned(), extra.contains("DEFAULT_GENERATED"));
        if self.dialect == "mariadb" {
            // it shows defaults as SQL
            if d == "NULL" {
                return;
            }
            if let Some(m) = TEXT.captures(&d) {
                d = ESCAPE.replace_all(&m[1].replace("''", "'"), "$1").into_owned();
            } else if !NUMBER.is_match(&d) {
                expression = true;
            }
        }
        if expression {
            return match &d.to_lowercase()[..] {
                "curdate()" => c.attrs.set("default-by", "today"),
                "uuid()" => c.attrs.set("default-by", "uuid"),
                _ => s.no(format!("default {}", d.chars().take(60).collect::<String>()), 1),
            };
        }
        let bits = d.strip_prefix("b'").and_then(|b| b.strip_suffix('\'')).map(|b| u64::from_str_radix(b, 2).unwrap_or(0));
        let value = match (c.base(), bits) {
            ("boolean", _) if d == "0" => "false".into(),
            ("boolean", _) if d == "1" => "true".into(),
            (_, Some(b)) => b.to_string(),
            ("binary", _) => base64(&d.strip_prefix("0x").and_then(from_hex).unwrap_or_else(|| d.clone().into_bytes())),
            ("datetime", _) => d.replace(' ', "T"),
            ("datetimetz", _) => format!("{}Z", d.replace(' ', "T")),
            _ => d,
        };
        c.attrs.set("default", value);
    }
}

impl Catalogue for MySql {
    fn tables(&self) -> Vec<String> {
        self.tables.keys().cloned().collect()
    }

    fn columns(&self, table: &str) -> Vec<String> {
        self.columns.get(table).into_iter().flatten().map(|c| c.name.clone()).collect()
    }

    fn table(&self, s: &Source, names: &Names, table: &str) -> Result<Found> {
        static LABEL: LazyLock<Regex> = LazyLock::new(|| regex(r"'((?:[^']|'')*)'"));
        static SHAPE: LazyLock<Regex> = LazyLock::new(|| regex(r"\A(?:(?:multi)?(?:geometry|point|linestring|polygon)|geomcollection)"));
        let indexes = self.indexes.get(table);
        let primary = indexes.and_then(|i| i.get("PRIMARY"));
        let primary_key: Vec<String> = primary.into_iter().flatten().filter_map(|p| p.column.clone()).collect();
        let mut columns = Vec::new();
        for i in self.columns.get(table).into_iter().flatten() {
            let (typ, unsigned, keep) = type_of(&i.typ);
            let mut c = Column::new(&i.name, &i.typ, &typ);
            let labels: Option<Vec<String>> = i.typ.starts_with("enum(").then(|| LABEL.captures_iter(&i.typ).map(|m| m[1].replace("''", "'")).collect());
            c.exact = i.collation.is_empty() || i.collation.ends_with("_bin");
            c.flag("unsigned", unsigned);
            c.flag("required", !i.nullable && !primary_key.contains(&i.name));
            c.set("enum", s.labels(labels.as_ref()));
            c.set("description", s.one_line(i.about.as_deref()));
            c.flag("identity", i.extra.contains("auto_increment"));
            if keep {
                c.keep_native(self.dialect);
            }
            let q = ddl::quote("mysql", &i.name)?;
            if i.typ.starts_with("bit") {
                c.expr = Some(format!("cast({q}+0 as char)"));
            } else if SHAPE.is_match(&i.typ) {
                c.expr = Some(format!("st_astext({q})"));
                c.attrs.remove(&format!("sql-type-{}", self.dialect));
                s.no("type of a geometry, kept as its text", 1);
            } else {
                c.expr = match c.base() {
                    "boolean" => {
                        c.fallback = Some("byte");
                        Some(format!("case {q} when 0 then 'false' when 1 then 'true' else cast({q} as char) end"))
                    }
                    "binary" => Some(format!("replace(to_base64({q}),'\\n','')")),
                    "float" => Some(format!("cast(cast({q} as double) as char)")),
                    "datetimetz" => Some(format!("concat(replace(cast({q} as char),' ','T'),'Z')")),
                    "datetime" => Some(format!("replace(cast({q} as char),' ','T')")),
                    _ => None,
                };
            }
            if i.extra.contains("GENERATED") && !i.extra.contains("DEFAULT_GENERATED") {
                s.no("expression of a generated column", 1);
            } else if let Some(d) = &i.default {
                self.default(s, &mut c, d, &i.extra);
            }
            s.no("ON UPDATE current_timestamp", usize::from(i.extra.to_lowercase().contains("on update")));
            columns.push(c);
        }
        let mut lines = Vec::new();
        let mut links: Vec<&Vec<Link>> = self.links.get(table).into_iter().flat_map(|l| l.values()).collect();
        links.sort_by(|a, b| {
            let key = |l: &&Vec<Link>| l.iter().map(|x| (x.column.clone(), x.here, x.table.clone(), x.target.clone())).collect::<Vec<_>>();
            key(a).cmp(&key(b))
        });
        for l in links {
            // a table made with lower case names is written so in the keys
            let target = self.tables.keys().find(|n| l[0].here && n.to_lowercase() == l[0].table.to_lowercase()).map_or("", |n| n);
            let key = ForeignKey {
                columns: l.iter().map(|x| x.column.clone()).collect(),
                target,
                target_columns: l.iter().map(|x| x.target.clone()).collect(),
                on_delete: &l[0].on_delete.to_lowercase().replace(' ', "-"),
                // here RESTRICT is another name of NO ACTION
                on_update: &if l[0].on_update == "RESTRICT" { String::new() } else { l[0].on_update.to_lowercase().replace(' ', "-") },
            };
            lines.extend(names.foreign_key(s, table, &key));
        }
        let mut found = Vec::new();
        for (_, parts) in indexes.into_iter().flatten().filter(|(n, _)| *n != "PRIMARY") {
            let columns: Vec<String> = parts.iter().map(|p| p.column.clone().unwrap_or_default()).collect();
            found.push((!parts[0].unique, columns, parts.iter().all(|p| p.plain)));
        }
        found.sort();
        for (index, columns, plain) in found {
            if plain {
                lines.push(format!("{} columns={}", if index { "index" } else { "unique" }, names.list(table, &columns)));
            } else {
                s.no("index of another kind", 1);
            }
        }
        Ok(Found {
            columns,
            primary_key,
            description: s.one_line(self.tables[table].as_deref()),
            lines,
            checks: self.checks.get(table).cloned().unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        let of = |t, typ: &str, unsigned, kept| assert_eq!(type_of(t), (typ.to_owned(), unsigned, kept), "{t}");
        of("tinyint(1)", "boolean", false, false);
        of("tinyint(1) unsigned", "byte", true, false);
        of("int(11)", "int", false, false);
        of("bigint(20) unsigned zerofill", "long", true, false);
        of("decimal(10,2)", "decimal(10,2)", false, false);
        of("decimal(10,2) unsigned", "decimal(10,2)", false, true);
        of("double unsigned", "double", false, true);
        of("timestamp", "datetimetz(0)", false, true);
        of("bit(8)", "long", true, true);
        of("enum('a','b')", "string", false, true);
        of("mediumblob", "binary", false, true);
    }
}
