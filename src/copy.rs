//! The tables of a file that was read, to write them into another one.

use std::collections::HashSet;
use std::mem::take;

use crate::attrs::Attrs;
use crate::describe::identifier;
use crate::model::{Column, Doc, Note, SqlSource, Table};
use crate::parse::{note_of, split_line, unescape};
use crate::write::{NewTable, WriteError, field, token};

type Result<T> = std::result::Result<T, WriteError>;

/// Keys of a `# table` line that say how the data was written.
const STORED: [&str; 9] = ["name", "rows", "header", "delim", "quote", "null", "reference", "encoding", "storage"];

/// System lines without the `# `.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopiedLines {
    pub lines: Vec<String>,
    /// Lines that would say something else in another file: SQL in a script next to this one.
    pub left_out: Vec<String>,
}

impl Doc {
    /// The lines of the file block for [`Writer::new`](crate::Writer::new). Those of a file without `# table` lines
    /// belong to its table.
    pub fn file_lines(&self) -> Result<CopiedLines> {
        let mut out = self.copied(&self.lines);
        out.lines.extend(self.notes.iter().filter(|n| n.table.is_none()).map(|n| note(n, None)).collect::<Result<Vec<_>>>()?);
        Ok(out)
    }

    /// The tables with their data, each with the lines of its block that were left out. Comments and other lines come
    /// after the columns, and notes among the records before them. A table without a name gets one from `stem`, not one
    /// of `used`.
    pub fn into_tables(mut self, stem: &str, used: &mut HashSet<String>) -> Result<Vec<(NewTable<'static>, Vec<String>)>> {
        let tables = take(&mut self.tables);
        tables.into_iter().map(|t| self.new_table(t, stem, used)).collect()
    }

    fn copied(&self, lines: &[(usize, String)]) -> CopiedLines {
        let scripts: HashSet<usize> = self.sql.iter().filter(|s| matches!(s.source, SqlSource::Script(_))).map(|s| s.line).collect();
        let (left_out, lines): (Vec<_>, Vec<_>) = lines.iter().partition(|(n, _)| scripts.contains(n));
        let text = |all: Vec<&(usize, String)>| all.into_iter().map(|(_, s)| s.clone()).collect();
        CopiedLines { lines: text(lines), left_out: text(left_out) }
    }

    fn new_table(&self, mut t: Table, stem: &str, used: &mut HashSet<String>) -> Result<(NewTable<'static>, Vec<String>)> {
        if !t.read {
            return Err(WriteError::Value(format!("{}: its data was not read", t.label())));
        }
        let CopiedLines { lines, mut left_out } = self.copied(&t.lines);
        let columns = columns(&t);
        let mut out = Vec::new();
        for s in lines {
            out.push(match s.split_once(' ') {
                Some((kw, payload)) if kw.starts_with("agg-") => match record(payload, &t) {
                    Some(r) => format!("{kw} {r}"),
                    None => s,
                },
                _ => s,
            });
        }
        for n in self.notes.iter().filter(|n| n.table == Some(t.position)) {
            out.push(note(n, (!t.header).then_some(&columns))?);
        }
        left_out.extend(t.columns.iter().filter(|c| c.position.is_none()).map(|c| format!("column {}, which is not in the data", c.label())));
        let name = t.name.take().unwrap_or_else(|| identifier(stem, used));
        let mut new = NewTable::new(name, columns, take(&mut t.records));
        for (k, all) in t.keys.iter().filter(|(k, _)| !STORED.contains(k) && *k != "section-size") {
            new.keys.set_all(k, all.to_vec());
        }
        new.lines = out;
        Ok((new, left_out))
    }
}

/// The attributes of every column of the data, described or not.
fn columns(t: &Table) -> Vec<Attrs> {
    let mut used: HashSet<String> = t.columns.iter().filter_map(Column::name).map(str::to_owned).collect();
    let mut column = |p: usize| {
        let cell = t.header_cells.as_ref().map(|h| h[p].as_str());
        let mut a = t.column_at(p).map(|c| c.attrs.clone()).unwrap_or_default();
        a.remove("index");
        if !a.has("name") {
            let name = identifier(cell.unwrap_or(&format!("column_{p}")), &mut used);
            if let Some(h) = cell.filter(|h| *h != name) {
                a.set("title", h);
            }
            a.set("name", name);
        }
        if a.get("escape") == Some("backslash")
            && let Some(d) = a.get("default").map(unescape)
        {
            a.set("default", d);
        }
        a
    };
    (0..t.width.unwrap_or(0)).map(&mut column).collect()
}

/// A record of a system line in the form that is written. None: it is no record.
fn record(payload: &str, t: &Table) -> Option<String> {
    let cells = split_line(payload, t.delim, t.quote, 0).ok()?;
    Some(cells.iter().map(|c| field(c, false, ';', Some('"'))).collect::<Result<Vec<_>>>().ok()?.join(";"))
}

/// A note with the address of its record. `columns`: where it may name a column by its number.
fn note(n: &Note, columns: Option<&Vec<Attrs>>) -> Result<String> {
    let mut out = "note".to_owned();
    if let Some(r) = n.row.filter(|_| !n.keys.has("row") && !n.keys.has("key")) {
        out += &format!(" row={r}");
    }
    for (k, all) in n.keys.iter() {
        for v in all {
            let named = columns.filter(|all| k == "col" && !all.iter().any(|a| a.get("name") == Some(v)));
            let name = named.and_then(|all| all.get(v.parse::<usize>().ok()?)?.get("name"));
            out += &format!(" {}", token(k, name.unwrap_or(v))?);
        }
    }
    let plain = note_of(&n.text);
    let sep = if plain.0.is_empty() && plain.1 == n.text { "" } else { "-- " };
    Ok(format!("{out} {sep}{}", n.text).trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(text: &str) -> (String, Vec<String>) {
        let doc = crate::parse(text.as_bytes());
        assert!(doc.verified(), "{:?}", doc.diagnostics);
        let file = doc.file_lines().unwrap();
        let (mut tables, mut left_out) = (Vec::new(), file.left_out);
        for (t, left) in doc.into_tables("a b", &mut HashSet::new()).unwrap() {
            tables.push(t);
            left_out.extend(left);
        }
        let mut out = Vec::new();
        crate::write(&mut out, &mut tables, &file.lines.iter().map(String::as_str).collect::<Vec<_>>()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(crate::parse(out.as_bytes()).verified(), "{out}");
        (out, left_out)
    }

    #[test]
    fn everything_comes_along() {
        let text = "# texttables=1
# meta-source crm
# note of the file
# table name=t delim=comma null=NA primary-key=id description=\"A table\"
# -- a comment
# column name=id type=int
# column name=x title=\"The x\" type=string default=a\\nb escape=backslash
# unique columns=x
# value col=x \"p;q\" Both
# agg-count-nonnull 2,1,
# sql-dql postgres select 1
# sql-post-data postgres reference=b.sql
# note col=x author=ann key=value is no key here
id,The x,Other one
1,p;q,
# -- of the record above
# note attached
2,NA,z
# -- of the next table
# table name=u
# column name=a
a
";
        let (out, left_out) = copy(text);
        assert_eq!(
            out,
            "# texttables=1
# meta-source crm
# note of the file
# table name=t rows=2 primary-key=id description=\"A table\"
# column name=id type=int
# column name=x title=\"The x\" type=string null=\"\" escape=backslash default=a\\nb
# column name=Other_one title=\"Other one\"
# -- a comment
# unique columns=x
# value col=x \"p;q\" Both
# agg-count-nonnull 2;1;
# sql-dql postgres select 1
# -- of the record above
# note col=x author=ann key=value is no key here
# note row=0 attached
id;The x;Other one
1;\"p;q\";
2;;z
# table name=u rows=0
# column name=a
# -- of the next table
a
"
        );
        assert_eq!(left_out, ["sql-post-data postgres reference=b.sql"]);
    }

    #[test]
    fn a_table_without_lines_and_header() {
        assert_eq!(
            copy("# texttables=1\n# meta-a b\n# note n\nx;y\n1;2\n").0,
            "# texttables=1\n# note n\n# table name=a_b rows=1\n# column name=x\n# column name=y\n# meta-a b\nx;y\n1;2\n"
        );
        let (out, _) = copy("# texttables=1\n# table name=t header=0\n# column index=1 type=int\n# note col=0 row=0 n\na;1\n");
        assert_eq!(
            out,
            "# texttables=1\n# table name=t rows=1\n# column name=column_0\n# column name=column_1 type=int\n# note col=column_0 row=0 n\ncolumn_0;column_1\na;1\n"
        );
    }
}
