//! A `.txtab` → the tables in a database, with their data. It makes new tables; it never drops or changes any.

use txtab::ddl::{self, matches};
use txtab::{Doc, Sql, SqlSource};

use crate::connect::Database;
use crate::error::{Fail, Result, fail, one_line};

/// The `sql-` lines of the file that a restore would run.
pub fn own_sql<'d>(doc: &'d Doc, dialect: &str) -> Vec<&'d Sql> {
    doc.sql.iter().filter(|s| s.keyword != "sql-dql" && matches(&s.dialect, dialect)).collect()
}

/// What stands in such a line, to show it.
pub fn shown(s: &Sql) -> String {
    match &s.source {
        SqlSource::Statement(q) => q.clone(),
        SqlSource::Script(path) => format!("the script {path}"),
    }
}

pub struct Restored {
    /// Records per table.
    pub counts: Vec<(String, usize)>,
    /// What the database cannot do.
    pub notes: Vec<String>,
}

/// Makes the tables of `doc` in `db`; with `schemas` each in its schema. The SQL written in the file runs too: ask for it before, see [`own_sql`].
///
/// A failure leaves the database as it was, but for MySQL and MariaDB, which cannot take back a CREATE TABLE.
pub fn restore(doc: &Doc, db: &mut Database, schemas: bool) -> Result<Restored> {
    let script = if schemas { ddl::script_in_schemas } else { ddl::script }(doc, db.dialect)?;
    let mut done = false;
    db.begin()?;
    match fill(doc, db, &script, &mut done).and_then(|counts| db.commit().map(|()| counts)) {
        Ok(counts) => Ok(Restored { counts, notes: script.notes }),
        Err(e) => {
            let _ = db.rollback(); // the connection may be gone; the first error is the one to tell
            let partly = done && matches!(db.dialect, "mysql" | "mariadb");
            fail(format!("{e}. {}", if partly { "Tables made before it are still there." } else { "Nothing was changed." }))
        }
    }
}

fn fill(doc: &Doc, db: &mut Database, script: &ddl::Script, done: &mut bool) -> Result<Vec<(String, usize)>> {
    let dialect = db.dialect;
    ddl::statements::<Fail>(doc, dialect, script, |q| {
        db.execute(q).map_err(|e| Fail(format!("{e} in: {}", one_line(q).chars().take(120).collect::<String>())))?;
        *done = true;
        Ok(())
    })?;
    let mut counts = Vec::new();
    for n in &script.order {
        let expected = doc.table(n).map_or(0, |t| t.records.len());
        let count = db.one(&format!("select count(*) from {}", ddl::full_name(doc, dialect, script, n)?))?.and_then(|c| c.parse().ok()).unwrap_or(0);
        if count != expected {
            return fail(format!("{n} has {count} records instead of {expected}"));
        }
        counts.push((n.clone(), count));
    }
    if dialect == "sqlite" {
        let lost = db.query("select \"table\" from pragma_foreign_key_check")?;
        if let Some(first) = lost.first() {
            return fail(format!("{} records refer to nothing, the first in {}", lost.len(), first[0].as_deref().unwrap_or_default()));
        }
    }
    Ok(counts)
}
