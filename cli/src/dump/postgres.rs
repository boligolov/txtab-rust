//! The catalogue of PostgreSQL.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use txtab::{IndexMap, ddl};

use super::check;
use super::{Catalogue, Column, ForeignKey, Found, Names, Source};
use crate::error::{Result, fail, one_line};

const DIALECT: &str = "postgres";

/// Type, and whether the type of the database has to be kept too.
fn type_of(f: &str, enumeration: bool) -> (String, bool) {
    static SIZED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(character varying|numeric|character|timestamp|time)\((\d+)(?:,(-?\d+))?\)( with(?:out)? time zone)?\z").expect("a regular expression")
    });
    let (b, array) = f.strip_suffix("[]").map_or((f, ""), |b| (b, "[]"));
    if enumeration {
        return (format!("string{array}"), true);
    }
    let known = match b {
        "integer" => "int",
        "bigint" => "long",
        "smallint" => "short",
        "text" => "string",
        "double precision" => "double",
        "real" => "float",
        "boolean" | "date" | "uuid" => b,
        "json" | "jsonb" => "json",
        "bytea" => "binary",
        "numeric" => "decimal",
        "time without time zone" => "time",
        "timestamp without time zone" => "datetime",
        "timestamp with time zone" => "datetimetz",
        _ => "",
    };
    if !known.is_empty() {
        return (format!("{known}{array}"), b == "json");
    }
    let Some(m) = SIZED.captures(b) else { return (format!("string{array}"), true) };
    let size = &m[2];
    let zoned = m.get(4).is_some_and(|z| z.as_str() == " with time zone");
    match &m[1] {
        "numeric" => {
            let (p, s): (i64, i64) = (size.parse().unwrap_or(0), m.get(3).and_then(|s| s.as_str().parse().ok()).unwrap_or(0));
            if s < 0 || s > p { (format!("decimal{array}"), true) } else { (format!("decimal({p},{s}){array}"), false) }
        }
        "timestamp" => (format!("datetime{}({size}){array}", if zoned { "tz" } else { "" }), false),
        "time" if zoned => (format!("string{array}"), true),
        "time" => (format!("time({size}){array}"), false),
        kind => (format!("string({size}){array}"), kind == "character"),
    }
}

struct Attribute {
    name: String,
    typ: String,
    needed: bool,
    default: Option<String>,
    identity: bool,
    generated: bool,
    about: Option<String>,
}

struct Constraint {
    kind: String,
    columns: Vec<String>,
    target: String,
    target_columns: Vec<String>,
    on_delete: &'static str,
    on_update: &'static str,
    /// Of a CHECK.
    condition: Option<Vec<check::Token>>,
}

struct Index {
    unique: bool,
    columns: Vec<String>,
    /// None of what the format cannot say.
    plain: bool,
}

struct Table {
    schema: String,
    name: String,
    oid: String,
    partitioned: bool,
    about: Option<String>,
}

#[derive(Default)]
pub struct Postgres {
    /// By name; with several schemas, by both names.
    tables: IndexMap<String, Table>,
    /// By the oid of the table, and the number of the column in it.
    attributes: HashMap<String, IndexMap<String, Attribute>>,
    constraints: HashMap<String, Vec<Constraint>>,
    indexes: HashMap<String, Vec<Index>>,
    /// The values of the enumerations.
    labels: HashMap<String, Vec<String>>,
}

/// `{1,2}` or `1 2`.
fn numbers(v: Option<&String>) -> Vec<String> {
    v.map(|v| v.split(['{', '}', ',', ' ']).filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

/// What happens to a foreign key.
fn act(code: &str) -> &'static str {
    match code {
        "r" => "restrict",
        "c" => "cascade",
        "n" => "set-null",
        "d" => "set-default",
        _ => "",
    }
}

/// Without schemas: public.
pub fn read(s: &Source, schemas: &[String], lines: &mut Vec<String>) -> Result<Postgres> {
    let (quote, text) = (|n: &str| ddl::quote(DIALECT, n), |t: &str| ddl::text(DIALECT, t));
    s.execute("begin isolation level repeatable read, read only")?;
    let public = ["public".to_owned()];
    let schemas = if schemas.is_empty() { &public } else { schemas };
    let path = schemas.iter().map(|n| quote(n)).collect::<std::result::Result<Vec<_>, _>>()?.join(",");
    let path = format!("search_path={path}");
    for set in ["timezone='UTC'", "datestyle='ISO'", "intervalstyle='iso_8601'", "extra_float_digits=1", "bytea_output='hex'", &path] {
        s.execute(&format!("set local {set}"))?;
    }
    let mut found = Vec::new();
    for n in schemas {
        let Some(oid) = s.query(&format!("select oid from pg_namespace where nspname={}", text(n)?))?.into_iter().find_map(|mut r| r.remove(0)) else {
            return fail(format!("no schema {n}"));
        };
        found.push(oid);
    }
    let ns = format!("({})", found.join(","));
    let own = |x: &str| format!("not exists(select 1 from pg_depend d where d.objid={x}.oid and d.deptype='e')");
    for (what, kind) in [("view", "v"), ("materialized view", "m"), ("foreign table", "f")] {
        s.no_of(what, &format!("select count(*) from pg_class where relkind='{kind}' and relnamespace in {ns}"))?;
    }
    // a type that another one hides is written with its schema
    let hidden = format!(
        "select distinct nspname from pg_type t join pg_namespace n on n.oid=typnamespace where typtype in ('e','d') and typnamespace in {ns} and not pg_type_is_visible(t.oid) and {} order by 1",
        own("t")
    );
    let hidden = s.query(&hidden)?;
    s.no_of("trigger", &format!("select count(*) from pg_trigger t join pg_class c on c.oid=tgrelid where not tgisinternal and relnamespace in {ns}"))?;
    s.no_of("function", &format!("select count(*) from pg_proc p where pronamespace in {ns} and {}", own("p")))?;
    s.no_of("row security policy", &format!("select count(*) from pg_policy join pg_class c on c.oid=polrelid where relnamespace in {ns}"))?;
    s.no_of(
        "table in another schema",
        &format!(
            "select count(*) from pg_class c join pg_namespace n on n.oid=relnamespace where relkind in ('r','p') and not relispartition
             and nspname not in ('pg_catalog','information_schema') and nspname !~ '^pg_' and n.oid not in {ns}"
        ),
    )?;

    let mut out = Postgres::default();
    for r in s.query("select t.oid::regtype::text, enumlabel::text from pg_enum join pg_type t on t.oid=enumtypid order by 1, enumsortorder")? {
        if let [Some(t), Some(label)] = &r[..] {
            out.labels.entry(t.clone()).or_default().push(label.clone());
        }
    }
    for r in s.query("select extname from pg_extension where extname<>'plpgsql' order by 1")? {
        lines.push(format!("sql-pre-data postgres CREATE EXTENSION IF NOT EXISTS {}", quote(r[0].as_deref().unwrap_or_default())?));
    }
    for r in hidden {
        lines.push(format!("sql-pre-data postgres CREATE SCHEMA IF NOT EXISTS {}", quote(r[0].as_deref().unwrap_or_default())?));
    }
    let own = format!("typnamespace in {ns} and {}", own("t"));
    for r in s.query(&format!("select t.oid::regtype::text from pg_type t where typtype='e' and {own} order by 1"))? {
        let n = r[0].as_deref().unwrap_or_default();
        let labels = out.labels.get(n).into_iter().flatten().map(|x| text(x)).collect::<std::result::Result<Vec<_>, _>>()?;
        lines.push(one_line(&format!("sql-pre-data postgres CREATE TYPE {n} AS ENUM ({})", labels.join(", "))));
    }
    for r in s.query(&format!(
        "select t.oid::regtype::text, format_type(typbasetype,typtypmod), typnotnull, typdefault,
         (select string_agg(pg_get_constraintdef(c.oid), ' ' order by conname) from pg_constraint c where contypid=t.oid and contype='c')
         from pg_type t where typtype='d' and {own} order by t.oid"
    ))? {
        let get = |i: usize| r[i].as_deref().unwrap_or_default();
        let default = r[3].as_ref().map_or(String::new(), |d| format!(" DEFAULT {d}"));
        let needed = if get(2) == "t" { " NOT NULL" } else { "" };
        lines.push(one_line(&format!("sql-pre-data postgres CREATE DOMAIN {} AS {}{default}{needed} {}", get(0), get(1), get(4))));
    }
    for r in s.query(&format!("select t.oid::regtype::text from pg_type t left join pg_class c on c.oid=typrelid where (typtype='r' or typtype='c' and c.relkind='c') and {own} order by 1"))? {
        s.no(format!("type {}", r[0].as_deref().unwrap_or_default()), 1);
    }

    for r in s.query(&format!(
        "select relname::text, c.oid, relkind::text, obj_description(c.oid,'pg_class'), relnamespace from pg_class c where relkind in ('r','p') and not relispartition
         and relnamespace in {ns} and not exists(select 1 from pg_depend d where d.objid=c.oid and d.deptype='e') order by array_position(array[{}]::oid[], relnamespace), relname",
        found.join(",")
    ))? {
        let Ok::<[_; 5], _>([Some(name), Some(oid), kind, about, Some(at)]) = r.try_into() else { continue };
        let schema = schemas[found.iter().position(|o| *o == at).unwrap_or(0)].clone();
        let key = if schemas.len() > 1 { format!("{}.{}", quote(&schema)?, quote(&name)?) } else { name.clone() };
        out.tables.insert(key, Table { schema, name, oid, partitioned: kind.as_deref() == Some("p"), about });
    }
    for r in s.query(&format!(
        "select attrelid, attnum, attname::text, format_type(atttypid,atttypmod), attnotnull, pg_get_expr(adbin,adrelid), attidentity::text, attgenerated::text,
         col_description(attrelid,attnum) from pg_attribute join pg_class c on c.oid=attrelid and relkind in ('r','p') and relnamespace in {ns}
         left join pg_attrdef on adrelid=attrelid and adnum=attnum where attnum>0 and not attisdropped order by attrelid, attnum"
    ))? {
        let get = |i: usize| r[i].clone().unwrap_or_default();
        let a = Attribute {
            name: get(2),
            typ: get(3),
            needed: get(4) == "t",
            default: r[5].clone(),
            identity: !get(6).is_empty(),
            generated: !get(7).is_empty(),
            about: r[8].clone(),
        };
        out.attributes.entry(get(0)).or_default().insert(get(1), a);
    }
    let by_oid: HashMap<&str, &str> = out.tables.iter().map(|(n, t)| (&t.oid[..], &n[..])).collect();
    let named = |oid: &str, columns: Option<&String>| -> Vec<String> {
        let known = out.attributes.get(oid);
        numbers(columns).iter().filter_map(|n| Some(known?.get(n)?.name.clone())).collect()
    };
    for r in s.query(
        "select conrelid, contype::text, conkey::text, confrelid, confkey::text, confdeltype::text, confupdtype::text,
         case when contype='c' then pg_get_constraintdef(oid) end from pg_constraint
         where contype in ('p','f','c','x') and conrelid<>0 order by conrelid, contype, pg_constraint.conkey, confrelid::regclass::text, pg_constraint.confkey",
    )? {
        let get = |i: usize| r[i].as_deref().unwrap_or_default();
        let c = Constraint {
            kind: get(1).to_owned(),
            columns: named(get(0), r[2].as_ref()),
            target: by_oid.get(get(3)).copied().unwrap_or_default().to_owned(),
            target_columns: named(get(3), r[4].as_ref()),
            on_delete: act(get(5)),
            on_update: act(get(6)),
            condition: get(7).strip_prefix("CHECK ").and_then(check::tokens),
        };
        out.constraints.entry(get(0).to_owned()).or_default().push(c);
    }
    for r in s.query(
        "select indrelid, indisunique, indkey::text, indpred is null and indexprs is null and indnatts=indnkeyatts
         and coalesce(to_jsonb(i)->>'indnullsnotdistinct','false')='false'
         and (select amname from pg_am a join pg_class x on x.relam=a.oid where x.oid=indexrelid)='btree' and not exists(select 1 from unnest(indoption) o where o<>0)
         and not exists(select 1 from unnest(indclass) o join pg_opclass p on p.oid=o where not opcdefault) from pg_index i where not indisprimary
         order by indrelid, indisunique desc, indkey::text, indexrelid",
    )? {
        let get = |i: usize| r[i].as_deref().unwrap_or_default();
        let i = Index { unique: get(1) == "t", columns: named(get(0), r[2].as_ref()), plain: get(3) == "t" };
        out.indexes.entry(get(0).to_owned()).or_default().push(i);
    }
    Ok(out)
}

fn default(s: &Source, c: &mut Column, d: &str) -> Result<()> {
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A\(?('([^']|'')*'::[a-z_.\" \[\]]+(\(\d+(,\d+)?\))?|-?[0-9.]+|true|false|ARRAY\[\].*)\)?(::[a-z_. \[\]]+)?\z"#)
            .expect("a regular expression")
    });
    static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").expect("a regular expression"));
    match d {
        "now()" | "CURRENT_TIMESTAMP" => c.attrs.set("default-by", "now"),
        "CURRENT_DATE" => c.attrs.set("default-by", "today"),
        "gen_random_uuid()" => c.attrs.set("default-by", "uuid"),
        _ if d.starts_with("NULL::") => {}
        _ if LITERAL.is_match(d) => {
            let sql = if c.typ() == "binary" {
                format!("select replace(encode({d},'base64'),E'\\n','')")
            } else {
                format!("select to_jsonb({d}::{})#>>'{{}}'", c.native)
            };
            let value = s.db.borrow_mut().one(&sql)?;
            c.set("default", value);
        }
        _ => s.no(format!("default {}", NUMBERS.replace_all(&one_line(d), "N").chars().take(60).collect::<String>()), 1),
    }
    Ok(())
}

impl Catalogue for Postgres {
    fn tables(&self) -> Vec<String> {
        self.tables.keys().cloned().collect()
    }

    fn place<'a>(&'a self, table: &'a str) -> (Option<&'a str>, &'a str) {
        let t = &self.tables[table];
        (Some(&t.schema), &t.name)
    }

    fn columns(&self, table: &str) -> Vec<String> {
        self.attributes.get(&self.tables[table].oid).into_iter().flat_map(|a| a.values()).map(|a| a.name.clone()).collect()
    }

    fn table(&self, s: &Source, names: &Names, table: &str) -> Result<Found> {
        let Table { oid, partitioned, about, .. } = &self.tables[table];
        let constraints = self.constraints.get(oid).map_or(&[][..], |c| c);
        let primary_key = constraints.iter().find(|c| c.kind == "p").map(|c| c.columns.clone()).unwrap_or_default();
        s.no("partitioning of a table", usize::from(*partitioned));
        let mut columns = Vec::new();
        for a in self.attributes.get(oid).into_iter().flat_map(|a| a.values()) {
            let labels = self.labels.get(a.typ.strip_suffix("[]").unwrap_or(&a.typ));
            let (typ, keep) = type_of(&a.typ, labels.is_some());
            let mut c = Column::new(&a.name, &a.typ, &typ);
            c.flag("required", a.needed && !primary_key.contains(&a.name));
            c.set("enum", s.labels(labels));
            c.set("description", s.one_line(a.about.as_deref()));
            let identity = a.identity || a.default.as_ref().is_some_and(|d| d.starts_with("nextval"));
            c.flag("identity", identity);
            if keep {
                c.keep_native(DIALECT);
            }
            let q = ddl::quote(DIALECT, &a.name)?;
            c.expr = if typ.ends_with("[]") {
                Some(format!("to_jsonb({q})::text"))
            } else if typ == "binary" {
                Some(format!("replace(encode({q},'base64'),E'\\n','')"))
            } else if typ.starts_with("datetimetz") {
                Some(format!("replace(replace({q}::text,' ','T'),'+00','Z')"))
            } else if typ.starts_with("datetime") {
                Some(format!("replace({q}::text,' ','T')"))
            } else {
                None
            };
            if a.generated {
                s.no("expression of a generated column", 1);
            } else if let Some(d) = a.default.as_ref().filter(|_| !identity) {
                default(s, &mut c, d)?;
            }
            columns.push(c);
        }
        let (mut lines, mut checks) = (Vec::new(), Vec::new());
        for c in constraints {
            match &c.kind[..] {
                "c" => checks.push(c.condition.clone()),
                "x" => s.no("EXCLUDE", 1),
                "f" => {
                    let key = ForeignKey {
                        columns: c.columns.clone(),
                        target: &c.target,
                        target_columns: c.target_columns.clone(),
                        on_delete: c.on_delete,
                        on_update: c.on_update,
                    };
                    lines.extend(names.foreign_key(s, table, &key));
                }
                _ => {}
            }
        }
        for i in self.indexes.get(oid).into_iter().flatten() {
            if i.plain {
                lines.push(format!("{} columns={}", if i.unique { "unique" } else { "index" }, names.list(table, &i.columns)));
            } else {
                s.no(if i.unique { "unique index on a part of the records or an expression" } else { "index of another kind" }, 1);
            }
        }
        Ok(Found { columns, primary_key, description: s.one_line(about.as_deref()), lines, checks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        let of = |f| type_of(f, false);
        assert_eq!(of("numeric(10,2)[]"), ("decimal(10,2)[]".into(), false));
        assert_eq!(of("numeric(2,-3)"), ("decimal".into(), true));
        assert_eq!(of("timestamp(3) with time zone"), ("datetimetz(3)".into(), false));
        assert_eq!(of("time(3) with time zone"), ("string".into(), true));
        assert_eq!(of("character(3)"), ("string(3)".into(), true));
        assert_eq!(of("inet"), ("string".into(), true));
        assert_eq!(type_of("mood[]", true), ("string[]".into(), true));
    }
}
