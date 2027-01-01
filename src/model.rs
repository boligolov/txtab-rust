//! What a reader gives: a document, its tables, notes and SQL.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::attrs::Attrs;
use crate::error::{Diagnostic, Severity};
use crate::files::{Files, NoFiles};
use crate::types::Type;

/// The values of one record in the order of the data; None is null.
pub type Record = Vec<Option<String>>;

/// A file that was read. Start with [`Doc::ok`].
#[derive(Clone)]
pub struct Doc {
    /// Is it a Text Tables file at all: does it start with `# texttables=`?
    pub recognized: bool,
    /// What ended the reading.
    pub error: Option<Diagnostic>,
    /// Everything reported, the error included, and what only a validator reports.
    pub diagnostics: Vec<Diagnostic>,
    pub version: String,
    /// `delim`, `quote`, `null` and `tables` of the first line.
    pub first_line: Attrs,
    /// `# meta-…` of the file, without `meta-`.
    pub meta: IndexMap<String, String>,
    pub tables: Vec<Table>,
    pub notes: Vec<Note>,
    /// The `# sql-…` lines. Nothing here runs them.
    pub sql: Vec<Sql>,
    pub(crate) files: Arc<dyn Files>,
    pub(crate) ext_lines: Vec<ExtLine>,
    /// The lines of the file block as written, without the `# `, and their numbers.
    pub(crate) lines: Vec<(usize, String)>,
}

impl Default for Doc {
    fn default() -> Self {
        Self {
            recognized: false,
            error: None,
            diagnostics: Vec::new(),
            version: String::new(),
            first_line: Attrs::new(),
            meta: IndexMap::new(),
            tables: Vec::new(),
            notes: Vec::new(),
            sql: Vec::new(),
            files: Arc::new(NoFiles),
            ext_lines: Vec::new(),
            lines: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Doc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Doc").field("diagnostics", &self.diagnostics).field("tables", &self.tables).finish_non_exhaustive()
    }
}

impl Doc {
    /// Was the file read to its end?
    pub fn ok(&self) -> bool {
        self.recognized && self.error.is_none()
    }

    /// What `txtab verify` says: readable, and nothing that fails a validator.
    pub fn verified(&self) -> bool {
        self.ok() && !self.diagnostics.iter().any(Diagnostic::fails_verify)
    }

    /// What is wrong, though the file is readable; without the findings of a validator.
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.severity() == Severity::Warn)
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|t| t.name.as_deref() == Some(name))
    }

    pub(crate) fn report(&mut self, code: &'static str, line: usize, detail: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(code, line, detail));
    }

    /// The files the document refers to, each once: data, column files, SQL scripts.
    pub fn references(&self) -> Vec<String> {
        let mut out = indexmap::IndexSet::new();
        for t in &self.tables {
            let Some(r) = &t.reference else { continue };
            let path = crate::files::resolve(r);
            if crate::archive::storage(&t.keys).columns {
                let all = self.files.list(&path).into_iter().filter(|n| n.ends_with(".col"));
                out.extend(all.map(|n| if path.is_empty() { n } else { format!("{path}/{n}") }));
            } else {
                out.insert(path);
            }
        }
        out.extend(self.sql.iter().filter_map(|s| match &s.source {
            SqlSource::Script(path) => Some(crate::files::resolve(path)),
            SqlSource::Statement(_) => None,
        }));
        out.into_iter().collect()
    }

    /// Reads a file the document refers to: a script of a `# sql-…` line. None when it cannot be read.
    pub fn open(&self, reference: &str) -> Option<Vec<u8>> {
        crate::files::open(&*self.files, reference)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Table {
    pub name: Option<String>,
    /// The keys of the `# table` line.
    pub keys: Attrs,
    /// Line of the file.
    pub line: usize,
    /// Its place among the tables, from 0.
    pub position: usize,
    /// A file without `# table` lines has one implicit table.
    pub implicit: bool,
    /// `rows=`: the number of records the file claims.
    pub rows: Option<usize>,
    /// Is the first record the header row?
    pub header: bool,
    /// The file that holds the data.
    pub reference: Option<String>,
    pub delim: char,
    pub quote: Option<char>,
    pub meta: IndexMap<String, String>,
    /// The described columns, in the order of their lines.
    pub columns: Vec<Column>,
    pub header_cells: Option<Vec<String>>,
    pub records: Vec<Record>,
    /// False: the data is in another file, and it could not be read.
    pub read: bool,
    /// Fields in a record.
    pub width: Option<usize>,
    pub primary_key: Vec<String>,
    pub unique: Vec<Vec<String>>,
    pub index: Vec<Vec<String>>,
    pub foreign_keys: Vec<ForeignKey>,
    /// What values mean: column → value → label.
    pub labels: IndexMap<String, IndexMap<String, String>>,
    /// The `# agg-…` lines that make sense: name → a value per column of the data.
    pub aggregates: IndexMap<String, Vec<String>>,
    /// The URL of each cell of the columns that have links, by name, or by position when there is no name.
    pub links: IndexMap<String, Vec<Option<String>>>,

    pub(crate) by_name: bool,
    /// The reader was asked for less than all of the data.
    pub(crate) partial: bool,
    pub(crate) markers: Vec<String>,
    pub(crate) readers: Vec<FieldReader>,
    pub(crate) ext_lines: Vec<ExtLine>,
    /// Comments, and the lines of its block without columns and notes, as in [`Doc`].
    pub(crate) lines: Vec<(usize, String)>,
    /// Lines of the `# unique` lines in `unique`.
    pub(crate) set_lines: HashMap<Vec<String>, usize>,
}

/// A `# column` line.
#[derive(Debug, Clone, Default)]
pub struct Column {
    pub attrs: Attrs,
    /// Line of the file.
    pub line: usize,
    /// Position in the data; None: described, but not in the data.
    pub position: Option<usize>,
    /// With `parse-as` or `separator`: the values in core notation, one for each record.
    pub parsed: Vec<Option<Parsed>>,
    /// Its constraints that make sense: `min`, `max`, `len-min`, `len-max`, `pattern`, as written.
    pub limits: IndexMap<String, String>,
    /// `index=` of a table without a header row.
    pub(crate) index: Option<usize>,
}

/// A text that was read by the formats extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    One(String),
    /// The parts of a field with `separator`; None: a part that is empty or cannot be read.
    Parts(Vec<Option<String>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub table: String,
    /// Columns of that table, as many as `columns`.
    pub target: Vec<String>,
    /// `cascade`, `set-null`…, when it is written.
    pub on_delete: Option<String>,
    /// The same for a change of the key it refers to.
    pub on_update: Option<String>,
}

/// A `# note` line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Note {
    /// Position of the table; None: about the file.
    pub table: Option<usize>,
    /// Index of the record it is about.
    pub row: Option<usize>,
    /// `col`, `row`, `key`, `author`, `created` as written.
    pub keys: Attrs,
    pub text: String,
    pub line: usize,
}

impl Note {
    pub fn col(&self) -> Option<&str> {
        self.keys.get("col")
    }
}

/// A `# sql-…` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sql {
    /// Position of the table whose block it stands in.
    pub table: Option<usize>,
    /// `sql-pre-data`, `sql-post-data` or `sql-dql`.
    pub keyword: String,
    /// `postgres`, `mysql-8-4`…
    pub dialect: String,
    pub source: SqlSource,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlSource {
    Statement(String),
    /// The path of a script: see [`Doc::open`].
    Script(String),
}

/// A line of an extension.
#[derive(Debug, Clone)]
pub(crate) struct ExtLine {
    pub keyword: String,
    pub payload: String,
    pub line: usize,
}

/// How a field of one column becomes its value.
#[derive(Debug, Clone, Default)]
pub(crate) struct FieldReader {
    pub nulls: Vec<String>,
    pub escaped: bool,
}

impl FieldReader {
    pub fn read(&self, field: &str) -> Option<String> {
        if self.nulls.iter().any(|n| n == field) {
            None
        } else if self.escaped {
            Some(crate::parse::unescape(field))
        } else {
            Some(field.to_owned())
        }
    }
}

impl Table {
    /// Its name, or "table 0".
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("table {}", self.position))
    }

    /// The description of a column.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name() == Some(name))
    }

    /// The description of the column at a position of the data.
    pub fn column_at(&self, position: usize) -> Option<&Column> {
        self.columns.iter().find(|c| c.position == Some(position))
    }

    /// Where a column is in the records: by its name, else by the text of the header cell.
    pub fn position_of(&self, name: &str) -> Option<usize> {
        self.column(name).and_then(|c| c.position).or_else(|| self.header_cells.as_ref()?.iter().position(|h| h == name))
    }

    /// The values of a column.
    pub fn values(&self, name: &str) -> Option<impl Iterator<Item = Option<&str>>> {
        let p = self.position_of(name)?;
        Some(self.records.iter().map(move |r| r[p].as_deref()))
    }

    /// Positions of described columns; None when one of them is not in the data.
    pub(crate) fn positions(&self, names: &[String]) -> Option<Vec<usize>> {
        names.iter().map(|n| self.column(n)?.position).collect()
    }

    pub(crate) fn describes(&self, names: &[String]) -> bool {
        names.iter().all(|n| self.column(n).is_some())
    }

    /// Index of the first record with this primary key.
    pub(crate) fn find(&self, key: &[String]) -> Option<usize> {
        let at = self.positions(&self.primary_key).filter(|p| !p.is_empty() && p.len() == key.len())?;
        self.records.iter().position(|r| at.iter().zip(key).all(|(p, k)| r[*p].as_ref() == Some(k)))
    }
}

impl Column {
    pub fn name(&self) -> Option<&str> {
        self.attrs.get("name")
    }

    /// None when it has no type, or an unknown one.
    pub fn typ(&self) -> Option<Type> {
        Type::of(&self.attrs)
    }

    /// For messages.
    pub(crate) fn label(&self) -> String {
        self.name().map_or_else(|| format!("column {}", self.attrs.get("index").unwrap_or_default()), str::to_owned)
    }
}
