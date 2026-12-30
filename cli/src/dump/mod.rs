//! A database → `.txtab`: the tables, their description, their data.
//!
//! The database is only read, in one transaction, so all tables are from the same moment. What the format cannot say is
//! counted in [`Dump::left_out`].

mod check;
mod mysql;
mod postgres;
mod sqlite;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use txtab::{Attrs, IndexMap, NewTable, Rows, WriteError, ddl, identifier};

use crate::connect::{Connection, Database};
use crate::error::{Fail, Result, fail, one_line};

pub struct Dump<'d> {
    /// System lines of the file block.
    pub lines: Vec<String>,
    pub tables: Vec<NewTable<'d>>,
}

/// What a dump works with. It has to live as long as the tables: their data is read when they are written.
pub struct Source {
    db: RefCell<Database>,
    /// What is in the database and not in the file. Complete when the tables are written.
    left_out: RefCell<BTreeMap<String, usize>>,
}

impl Source {
    pub fn new(db: Database) -> Self {
        Self { db: RefCell::new(db), left_out: RefCell::default() }
    }

    pub fn left_out(&self) -> BTreeMap<String, usize> {
        self.left_out.borrow().clone()
    }

    /// Counts something that is not in the file.
    fn no(&self, what: impl Into<String>, count: usize) {
        if count > 0 {
            *self.left_out.borrow_mut().entry(what.into()).or_default() += count;
        }
    }

    fn query(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
        self.db.borrow_mut().query(sql)
    }

    /// Counts what a query counts.
    fn no_of(&self, what: &str, sql: &str) -> Result<()> {
        let n = self.db.borrow_mut().one(sql)?;
        self.no(what, n.and_then(|n| n.parse().ok()).unwrap_or(0));
        Ok(())
    }

    fn execute(&self, sql: &str) -> Result<()> {
        self.db.borrow_mut().execute(sql)
    }

    /// A description stands on one line.
    fn one_line(&self, s: Option<&str>) -> Option<String> {
        let s = s.filter(|s| !s.is_empty())?;
        if !s.contains(['\r', '\n']) {
            return Some(s.to_owned());
        }
        self.no("line breaks in a description", 1);
        Some(one_line(s)).filter(|s| !s.is_empty())
    }

    /// The value of `sql-name=`.
    fn name(&self, name: &str) -> Option<String> {
        let fits = !name.contains(['\r', '\n']);
        self.no("name with a line break", usize::from(!fits));
        fits.then(|| name.to_owned())
    }

    /// The value of `enum=`.
    fn labels(&self, labels: Option<&Vec<String>>) -> Option<String> {
        let labels = labels?;
        if labels.iter().any(|x| x.contains(['|', '\r', '\n'])) {
            self.no("list of values with | or a line break", 1);
            return None;
        }
        Some(labels.join("|"))
    }
}

/// A column while it is read. `attrs` has the type and whatever else the file says.
struct Column {
    /// The name in the database.
    name: String,
    /// The type there.
    native: String,
    attrs: Attrs,
    /// How a query asks for its values, when not simply as text.
    expr: Option<String>,
    /// The type for a column with a value that does not fit its type.
    fallback: Option<&'static str>,
    /// Texts are equal only when all their characters are.
    exact: bool,
}

impl Column {
    fn new(name: &str, native: &str, typ: &str) -> Self {
        Self { name: name.to_owned(), native: native.to_owned(), attrs: Attrs::new().with("type", typ), expr: None, fallback: Some("string"), exact: true }
    }

    fn flag(&mut self, key: &str, on: bool) {
        if on {
            self.attrs.set(key, "1");
        }
    }

    fn set(&mut self, key: &str, value: Option<String>) {
        if let Some(v) = value {
            self.attrs.set(key, v);
        }
    }

    fn typ(&self) -> &str {
        self.attrs.get("type").unwrap_or_default()
    }

    /// The type without its sizes.
    fn base(&self) -> &str {
        self.typ().split('(').next().unwrap_or_default()
    }

    fn keep_native(&mut self, dialect: &str) {
        if !self.native.is_empty() {
            self.attrs.set("sql-type", format!("{dialect} {}", self.native));
        }
    }
}

struct ForeignKey<'a> {
    columns: Vec<String>,
    target: &'a str,
    /// Empty: its primary key is not known.
    target_columns: Vec<String>,
    on_delete: &'a str,
    on_update: &'a str,
}

/// The chosen tables and the names they and their columns have in the file.
struct Names {
    tables: IndexMap<String, String>,
    columns: HashMap<String, IndexMap<String, String>>,
}

impl Names {
    /// The value of `columns=`.
    fn list<'a>(&self, table: &str, columns: impl IntoIterator<Item = &'a String>) -> String {
        let known = self.columns.get(table);
        columns.into_iter().map(|c| known.and_then(|k| k.get(c)).unwrap_or(c).as_str()).collect::<Vec<_>>().join(",")
    }

    fn foreign_key(&self, s: &Source, table: &str, k: &ForeignKey) -> Option<String> {
        let Some(target) = self.tables.get(k.target) else {
            s.no("foreign key to a table that is not in the file", 1);
            return None;
        };
        let act = |key: &str, act: &str| if matches!(act, "" | "no-action") { String::new() } else { format!(" {key}={act}") };
        let end = act("on-delete", k.on_delete) + &act("on-update", k.on_update);
        Some(format!("foreign-key columns={} references={target}.{}{end}", self.list(table, &k.columns), self.list(k.target, &k.target_columns)))
    }
}

/// What was read about a table.
struct Found {
    columns: Vec<Column>,
    primary_key: Vec<String>,
    description: Option<String>,
    lines: Vec<String>,
    /// The conditions of its CHECKs; None: one that cannot be read.
    checks: Vec<Option<Vec<check::Token>>>,
}

/// The catalogue of a database.
trait Catalogue {
    /// The tables, each by a name that no other has.
    fn tables(&self) -> Vec<String>;
    /// The schema, when there are such, and the name.
    fn place<'a>(&'a self, table: &'a str) -> (Option<&'a str>, &'a str) {
        (None, table)
    }
    fn columns(&self, table: &str) -> Vec<String>;
    fn table(&self, s: &Source, names: &Names, table: &str) -> Result<Found>;
}

/// Reads the catalogue; the data is read when the tables are written.
pub fn dump<'s>(source: &'s Source, only: &[String], schemas: &[String], data: bool) -> Result<Dump<'s>> {
    let (dialect, title) = {
        let db = source.db.borrow();
        (db.dialect, db.title.clone())
    };
    if !schemas.is_empty() && dialect != "postgres" {
        return fail("a schema is for PostgreSQL; elsewhere the address names the database");
    }
    let mut lines = vec![format!("meta-source {dialect} {}", one_line(&title)), format!("meta-exported {}", now()), "meta-tool txtab".to_owned()];
    let catalogue: Box<dyn Catalogue> = match dialect {
        "postgres" => Box::new(postgres::read(source, schemas, &mut lines)?),
        "sqlite" => Box::new(sqlite::read(source, data)?),
        _ => Box::new(mysql::read(source, dialect)?),
    };
    let there = catalogue.tables();
    let is = |n: &str, asked: &str| {
        let (schema, name) = catalogue.place(n);
        asked == name || schema.is_some_and(|s| asked == format!("{s}.{name}"))
    };
    let missing: Vec<&str> = only.iter().filter(|o| !there.iter().any(|n| is(n, o))).map(String::as_str).collect();
    if !missing.is_empty() {
        return fail(format!("no table {}", missing.join(", ")));
    }
    let (mut used, mut names) = (HashSet::new(), Names { tables: IndexMap::new(), columns: HashMap::new() });
    for n in there.into_iter().filter(|n| only.is_empty() || only.iter().any(|o| is(n, o))) {
        let mut taken = HashSet::new();
        let columns = catalogue.columns(&n).into_iter().map(|c| (c.clone(), identifier(&c, &mut taken))).collect();
        names.columns.insert(n.clone(), columns);
        let name = identifier(catalogue.place(&n).1, &mut used);
        names.tables.insert(n, name);
    }
    let tables = names.tables.iter().map(|(n, name)| {
        let mut t = catalogue.table(source, &names, n)?;
        for c in &mut t.columns {
            let name = &names.columns[n][&c.name];
            c.attrs.set("name", name.clone());
            if *name != c.name {
                c.set("sql-name", source.name(&c.name));
            }
        }
        for condition in &t.checks {
            let kept = condition.as_ref().is_some_and(|c| check::apply(dialect, &mut t.columns, c));
            source.no("CHECK", usize::from(!kept));
        }
        let mut keys = Attrs::new();
        let (schema, own) = catalogue.place(n);
        if own != name
            && let Some(own) = source.name(own)
        {
            keys.set("sql-name", own);
        }
        // public is where a connection points when nothing else is said
        if let Some(s) = schema.filter(|s| *s != "public") {
            if identifier(s, &mut HashSet::new()) == s {
                keys.set("schema", s);
            } else {
                source.no(format!("schema {s:?}, which is no identifier"), 1);
            }
        }
        if !t.primary_key.is_empty() {
            keys.set("primary-key", names.list(n, &t.primary_key));
        }
        if let Some(d) = t.description {
            keys.set("description", d);
        }
        let attrs = t.columns.iter().map(|c| c.attrs.clone()).collect();
        let rows =
            Data { source, table: n.clone(), place: (schema.map(str::to_owned), own.to_owned()), columns: t.columns, order: t.primary_key, dialect, data };
        Ok(NewTable { name: name.clone(), columns: attrs, keys, lines: t.lines, rows: Box::new(rows) })
    });
    let tables = tables.collect::<Result<_>>()?;
    Ok(Dump { lines, tables })
}

/// The records of a table in the order of its primary key.
struct Data<'s> {
    source: &'s Source,
    table: String,
    place: (Option<String>, String),
    columns: Vec<Column>,
    order: Vec<String>,
    dialect: &'static str,
    data: bool,
}

impl Data<'_> {
    fn sql(&self) -> Result<String> {
        let name = |n: &str| ddl::quote(self.dialect, n).map_err(Fail::from);
        let what = |c: &Column| match (&c.expr, self.dialect) {
            (Some(e), _) => Ok(e.clone()),
            (None, "sqlite") => name(&c.name),
            (None, "postgres") => Ok(format!("{}::text", name(&c.name)?)),
            (None, _) => Ok(format!("cast({} as char)", name(&c.name)?)),
        };
        let what = self.columns.iter().map(what).collect::<Result<Vec<_>>>()?.join(", ");
        // a bare name would be the text that is selected, and 10 would come before 2
        let schema = self.place.0.as_ref().map_or(Ok(String::new()), |s| Ok::<_, Fail>(name(s)? + "."))?;
        let table = schema + &name(&self.place.1)?;
        let order = self.order.iter().map(|c| Ok(format!("{table}.{}", name(c)?))).collect::<Result<Vec<_>>>()?.join(", ");
        Ok(format!("select {what} from {table}{}{order}", if order.is_empty() { "" } else { " order by " }))
    }
}

impl Rows for Data<'_> {
    fn rows(&mut self, each: &mut dyn FnMut(&[Option<&str>]) -> std::result::Result<(), WriteError>) -> std::result::Result<(), WriteError> {
        if !self.data {
            return Ok(());
        }
        let sql = self.sql()?;
        let mut db = self.source.db.borrow_mut();
        if let Connection::Sqlite(c) = &db.connection {
            return sqlite::rows(c, &sql, &self.table, &self.columns, each);
        }
        db.stream(&sql, each)
    }

    fn downgrade(&mut self, column: usize, value: &str, attrs: &mut Attrs) -> bool {
        let c = &mut self.columns[column];
        let Some(typ) = c.fallback.take() else { return false };
        let shown: String = value.chars().take(30).collect();
        self.source.no(format!("{}.{}: a value is no {} ({shown:?}), kept as the database shows it", self.table, c.name, c.typ()), 1);
        c.expr = None;
        c.attrs = attrs.clone();
        c.attrs.set("type", typ);
        c.attrs.remove("unsigned");
        if typ != "string" {
            c.attrs.remove("enum");
        }
        let bounds = ["min", "max"].map(|k| c.attrs.remove(k));
        if bounds.contains(&true) {
            self.source.no("CHECK", 1);
        }
        c.keep_native(self.dialect);
        *attrs = c.attrs.clone();
        true
    }
}

/// This moment in UTC.
fn now() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, s) = (s / 86400, s % 86400);
    // the calendar from a count of days, with years that begin in March
    let z = days + 719_468;
    let (era, of_era) = (z / 146_097, z % 146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let m = (5 * of_year + 2) / 153;
    let (day, month) = (of_year - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// Base64, as the format writes binary values.
fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for part in data.chunks(3) {
        let n = part.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - part.len()));
        for i in 0..4 {
            out.push(if i <= part.len() { char::from(LETTERS[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = s.chars().map(|c| c.to_digit(16).and_then(|d| d.try_into().ok())).collect();
    digits.filter(|d| d.len() % 2 == 0).map(|d| d.chunks(2).map(|p| p[0] << 4 | p[1]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        let all = ["", "f", "fo", "foo", "foob"].map(|s| base64(s.as_bytes()));
        assert_eq!(all, ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
        assert_eq!(from_hex("00fF"), Some(vec![0, 255]));
        assert_eq!((from_hex("0"), from_hex("zz")), (None, None));
    }
}
