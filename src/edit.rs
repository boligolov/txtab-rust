//! Changing a file and keeping everything else in it: comments, notes, unknown lines, the way values are written.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::attrs::Attrs;
use crate::error::Diagnostic;
use crate::ext::link_line;
use crate::files::{Directory, Files, NoFiles};
use crate::model::{FieldReader, Record, Table};
use crate::parse::{BOM, index, note_of};
use crate::reader::Reader;
use crate::write::{WriteError, escape, field, start, token};

/// Why a change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditError(String);

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EditError {}

impl From<WriteError> for EditError {
    fn from(e: WriteError) -> Self {
        Self(e.to_string())
    }
}

impl From<Diagnostic> for EditError {
    fn from(e: Diagnostic) -> Self {
        Self(e.to_string())
    }
}

type Result<T> = std::result::Result<T, EditError>;

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(EditError(why.into()))
}

/// Keys to change on a line: no values take the key out, several repeat it.
pub type Changes<'a> = [(&'a str, &'a [&'a str])];

/// What a file claims about its data, and what goes when it is not true any more.
const CLAIMS: [&str; 3] = ["agg-mismatch", "order-mismatch", "max-value-length-mismatch"];

/// A file to change.
///
/// ```
/// let mut e = txtab::Editor::new(b"# texttables=1\n# table name=t rows=2\n# column name=amount type=decimal\n# -- keep me\nid;amount\n2;5.0\n1;\n")?;
/// let t = e.table("t").unwrap();
/// t.rows.sort_by(|a, b| a.values[0].cmp(&b.values[0]));
/// t.set_value(0, "amount", Some("7.50"))?;
/// t.add(&[("id", Some("3"))], None)?;
/// t.set_column("amount", &[("unit", &["USD"])])?;
/// assert_eq!(e.bytes()?, b"# texttables=1\n# table name=t rows=3\n# column name=amount type=decimal unit=USD\n# -- keep me\nid;amount\n1;7.50\n2;5.0\n3;\n");
/// # Ok::<(), txtab::EditError>(())
/// ```
///
/// A comment between the records moves with the record above it, and goes only with it; a note or a link goes with the
/// record it is about. What the file claims about its data (`rows=`, aggregates, `order=`, sizes) is corrected or
/// dropped. A file that is not changed comes out byte for byte the same.
pub struct Editor {
    pub tables: Vec<EditTable>,
    data: Vec<u8>,
    files: Arc<dyn Files>,
    newline: &'static str,
    /// The lines of the file block.
    head: Vec<String>,
}

/// A table to change.
pub struct EditTable {
    /// The table as it was read.
    pub table: Table,
    /// The records. Sort them, remove them, change their values; new ones come from [`EditTable::add`].
    pub rows: Vec<Row>,
    /// The system lines and comments above the data.
    head: Vec<String>,
    /// The header row, and what stands between it and the first record.
    top: Vec<String>,
    /// Notes below each record that was read.
    notes: HashMap<usize, Vec<String>>,
}

/// A record.
#[derive(Debug)]
pub struct Row {
    /// In the order of the data; None is null.
    pub values: Record,
    /// Which record it was: the table, its index there, and the line.
    was: Option<(usize, usize, String)>,
    /// The lines below it.
    lines: Vec<String>,
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#" *([^ =]+)=("(?:[^"]|"")*"|[^ ]*)"#).expect("a regular expression"));

/// A system line with `key=value` tokens changed in place, added at the end, or taken out.
fn with_keys(line: &str, changes: &Changes) -> Result<String> {
    let end = line[2..].find(' ').map_or(line.len(), |i| i + 2);
    let (head, rest) = line.split_at(end);
    let (mut out, mut done) = (vec![head.to_owned()], HashSet::new());
    let add = |out: &mut Vec<String>, (k, all): &(&str, &[&str])| -> Result<()> {
        for v in *all {
            out.push(token(k, v)?);
        }
        Ok(())
    };
    for m in TOKEN.captures_iter(rest) {
        match changes.iter().find(|(k, _)| *k == &m[1]) {
            None => out.push(m[0].trim_matches(' ').to_owned()),
            Some(c) if done.insert(c.0) => add(&mut out, c)?,
            Some(_) => {}
        }
    }
    for c in changes.iter().filter(|c| !done.contains(c.0)) {
        add(&mut out, c)?;
    }
    Ok(out.join(" "))
}

/// The fields of a record that was read, with their quotes.
fn raw_fields(line: &str, delim: char, quote: Option<char>) -> Vec<&str> {
    let (mut out, mut from) = (Vec::new(), 0);
    loop {
        let mut end = from;
        if let Some(q) = quote.filter(|q| line[from..].starts_with(*q)) {
            // to the closing quote: a doubled one is followed by another
            end += q.len_utf8();
            while let Some(i) = line[end..].find(q) {
                end += i + q.len_utf8();
                if !line[end..].starts_with(q) {
                    break;
                }
                end += q.len_utf8();
            }
        }
        match line[end..].find(delim) {
            None => {
                out.push(&line[from..]);
                return out;
            }
            Some(i) => {
                out.push(&line[from..end + i]);
                from = end + i + delim.len_utf8();
            }
        }
    }
}

fn is_comment(s: &str) -> bool {
    s == "#" || s.starts_with("# --")
}

fn is_table(s: &str) -> bool {
    s == "# table" || s.starts_with("# table ")
}

fn is_page(s: &str) -> bool {
    s == "# page" || s.starts_with("# page ") || s.starts_with("# header ")
}

impl EditTable {
    fn refuse<T>(&self, why: impl fmt::Display) -> Result<T> {
        refuse(format!("{}: {why}", self.table.label()))
    }

    fn at(&self, column: &str) -> Result<usize> {
        self.table.position_of(column).map_or_else(|| self.refuse(format!("no column {column} in the data")), Ok)
    }

    /// The value of a column in the record at an index of [`EditTable::rows`].
    pub fn value(&self, row: usize, column: &str) -> Option<&str> {
        self.rows.get(row)?.values.get(self.table.position_of(column)?)?.as_deref()
    }

    /// Changes one value; None is null.
    pub fn set_value(&mut self, row: usize, column: &str, value: Option<&str>) -> Result<()> {
        let p = self.at(column)?;
        match self.rows.get_mut(row).and_then(|r| r.values.get_mut(p)) {
            Some(v) => *v = value.map(str::to_owned),
            None => return self.refuse(format!("no record {row}")),
        }
        Ok(())
    }

    /// A new record, at an index or at the end; columns that are not given are null.
    pub fn add(&mut self, values: &[(&str, Option<&str>)], at: Option<usize>) -> Result<&mut Row> {
        if let Some(r) = &self.table.reference {
            return self.refuse(format!("the data is in {r}"));
        }
        let Some(width) = self.table.width else { return self.refuse("no header row") };
        let mut r = Row { values: vec![None; width], was: None, lines: Vec::new() };
        for (c, v) in values {
            r.values[self.at(c)?] = v.map(str::to_owned);
        }
        let at = at.unwrap_or(self.rows.len()).min(self.rows.len());
        self.rows.insert(at, r);
        Ok(&mut self.rows[at])
    }

    /// Changes keys of the `# table` line.
    pub fn set(&mut self, changes: &Changes) -> Result<()> {
        match self.head.iter_mut().find(|s| is_table(s)) {
            Some(s) => *s = with_keys(s, changes)?,
            None => return refuse("the file has no # table line"),
        }
        Ok(())
    }

    /// Changes the `# column` line of a column, or adds one.
    pub fn set_column(&mut self, name: &str, changes: &Changes) -> Result<()> {
        let is_column = |s: &str| s.starts_with("# column ");
        let named = |s: &str| TOKEN.captures_iter(&s[8..]).filter(|m| &m[1] == "name").last().is_some_and(|m| m[2].trim_matches('"') == name);
        if let Some(s) = self.head.iter_mut().find(|s| is_column(s) && named(s)) {
            *s = with_keys(s, changes)?;
            return Ok(());
        }
        let after = self.head.iter().rposition(|s| is_column(s));
        let after = after.or_else(|| self.head.iter().position(|s| is_table(s) || s.starts_with("# texttables=")));
        let name = [name];
        let all: Vec<(&str, &[&str])> = [("name", &name[..])].into_iter().chain(changes.iter().copied()).collect();
        self.head.insert(after.map_or(self.head.len(), |i| i + 1), with_keys("# column", &all)?);
        Ok(())
    }

    /// The record of the file that a row was, when it is one of this table.
    fn was<'r>(&self, r: &'r Row) -> Option<(usize, &'r str)> {
        r.was.as_ref().filter(|(t, ..)| *t == self.table.position).map(|(_, i, line)| (*i, line.as_str()))
    }

    fn is_changed(&self) -> bool {
        let records = &self.table.records;
        self.rows.len() != records.len() || self.rows.iter().enumerate().any(|(i, r)| self.was(r).is_none_or(|w| w.0 != i) || r.values != records[i])
    }

    /// The line of a record: as it was when no value changed.
    fn record(&self, r: &Row) -> Result<String> {
        let t = &self.table;
        if t.width != Some(r.values.len()) {
            return self.refuse(format!("a record with {} values", r.values.len()));
        }
        let was = self.was(r).map(|(i, line)| (&t.records[i], line));
        if let Some((_, line)) = was.filter(|(values, _)| **values == r.values) {
            return Ok(line.to_owned());
        }
        let was = was.map(|(values, line)| (values, raw_fields(line, t.delim, t.quote)));
        let alone = r.values.len() == 1;
        let fields = r.values.iter().enumerate().map(|(i, v)| match &was {
            Some((values, raw)) if values[i] == *v => Ok(raw[i].to_owned()),
            _ => Ok(field(&self.text(i, v.as_deref())?, alone, t.delim, t.quote)?),
        });
        Ok(fields.collect::<Result<Vec<_>>>()?.join(&t.delim.to_string()))
    }

    /// The text of a field, before quotes.
    fn text(&self, i: usize, v: Option<&str>) -> Result<String> {
        let t = &self.table;
        let (none, plain) = (Attrs::new(), FieldReader::default());
        let (a, reader) = (t.column_at(i).map_or(&none, |c| &c.attrs), t.readers.get(i).unwrap_or(&plain));
        let name = a.get("name").map_or_else(|| i.to_string(), str::to_owned);
        let Some(v) = v else {
            let mut markers = t.markers.clone();
            markers.sort();
            let all = std::iter::once("").chain(a.all("null").iter().chain(&markers).map(String::as_str));
            let found = all.into_iter().find(|m| reader.read(m).is_none());
            return found.map_or_else(|| self.refuse(format!("column {name}: no marker for a null; set null= first")), |m| Ok(m.to_owned()));
        };
        let s = if a.get("escape") == Some("backslash") { escape(v) } else { v.to_owned() };
        if reader.read(&s).as_deref() != Some(v) {
            return self.refuse(format!("column {name}: {:?} would be read as a null", start(v)));
        }
        Ok(s)
    }

    /// The lines of the table.
    fn text_lines(&self) -> Result<Vec<String>> {
        if self.is_changed() {
            return Changed::new(self).lines();
        }
        let mut out = [&self.head[..], &self.top].concat();
        for r in &self.rows {
            out.push(self.record(r)?);
            out.extend_from_slice(&r.lines);
        }
        Ok(out)
    }
}

/// A table whose records are others now, or in another order.
struct Changed<'a> {
    t: &'a EditTable,
    /// Index of a record in the file → its index now.
    at: HashMap<usize, usize>,
    /// Positions of the primary key; empty when there is none.
    key: Vec<usize>,
    keys: HashMap<Vec<&'a str>, usize>,
    new_keys: HashSet<Vec<&'a str>>,
}

fn key_of<'r>(at: &[usize], r: &'r Record) -> Option<Vec<&'r str>> {
    at.iter().map(|p| r.get(*p)?.as_deref()).collect()
}

impl<'a> Changed<'a> {
    fn new(t: &'a EditTable) -> Self {
        let key = t.table.positions(&t.table.primary_key).unwrap_or_default();
        let at = t.rows.iter().enumerate().filter_map(|(i, r)| Some((t.was(r)?.0, i))).collect();
        let (mut keys, mut new_keys) = (HashMap::new(), HashSet::new());
        if !key.is_empty() {
            for (i, r) in t.table.records.iter().enumerate() {
                if let Some(k) = key_of(&key, r) {
                    keys.entry(k).or_insert(i);
                }
            }
            new_keys = t.rows.iter().filter_map(|r| key_of(&key, &r.values)).collect();
        }
        Self { t, at, key, keys, new_keys }
    }

    /// The record that a line is about, by its index in the file; None: it names no record, or one that is not there.
    fn target(&self, address: &Attrs) -> Option<usize> {
        if let Some(r) = address.get("row") {
            return index(r, self.t.table.records.len());
        }
        let key: Vec<&str> = address.all("key").iter().map(String::as_str).collect();
        self.keys.get(&key).copied()
    }

    /// A `# note` or `# link` line with its address corrected; None when its record is gone.
    fn moved(&self, s: &str) -> Result<Option<String>> {
        static ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(" row=[0-9]+").expect("a regular expression"));
        static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#" key=("(?:[^"]|"")*"|[^ ]*)"#).expect("a regular expression"));
        let payload = &s[7..];
        let address = if s.starts_with("# note ") { note_of(payload).0 } else { link_line(payload).0 };
        let Some(old) = self.target(&address) else { return Ok(Some(s.to_owned())) };
        let now = self.at.get(&old);
        if address.has("row") {
            return Ok(now.map(|i| ROW.replace(s, format!(" row={i}")).into_owned()));
        }
        let key: Vec<&str> = address.all("key").iter().map(String::as_str).collect();
        if self.new_keys.contains(&key) {
            return Ok(Some(s.to_owned()));
        }
        let Some(i) = now else { return Ok(None) };
        // its key was changed
        let Some(key) = key_of(&self.key, &self.t.rows[*i].values) else { return self.t.refuse("a null in the primary key") };
        let tokens = key.iter().map(|v| token("key", v)).collect::<std::result::Result<Vec<_>, _>>()?;
        let mut tokens = tokens.iter();
        let text = KEY.replacen(s, key.len(), |m: &regex::Captures| tokens.next().map_or_else(|| m[0].to_owned(), |t| format!(" {t}")));
        Ok(Some(text.into_owned()))
    }

    /// Lines between the records, without pages: these count the records.
    fn attached(&self, lines: &[String], out: &mut Vec<String>) -> Result<()> {
        for s in lines.iter().filter(|s| !is_page(s)) {
            if s.starts_with("# note ") { out.extend(self.moved(s)?) } else { out.push(s.clone()) }
        }
        Ok(())
    }

    fn lines(&self) -> Result<Vec<String>> {
        let t = self.t;
        let mut before: Vec<&Record> = t.table.records.iter().collect();
        let mut now: Vec<&Record> = t.rows.iter().map(|r| &r.values).collect();
        before.sort_unstable();
        now.sort_unstable();
        let same_records = before == now;
        let mut out: Vec<String> = Vec::new();
        for s in &t.head {
            let s = if s.starts_with("# table ") && t.table.rows.is_some() {
                Some(with_keys(s, &[("rows", &[&t.rows.len().to_string()])])?)
            } else if s.starts_with("# agg-") && !same_records {
                None
            } else if s.starts_with("# note ") || s.starts_with("# link ") {
                self.moved(s)?
            } else {
                Some(s.clone())
            };
            if s.is_none() {
                while out.last().is_some_and(|s| is_comment(s)) {
                    out.pop(); // a comment goes with its line
                }
            }
            out.extend(s);
        }
        self.attached(&t.top, &mut out)?;
        // notes below a record that is gone, but about another one
        let mut orphans: HashMap<usize, Vec<String>> = HashMap::new();
        for i in (0..t.table.records.len()).filter(|i| !self.at.contains_key(i)) {
            for s in t.notes.get(&i).into_iter().flatten() {
                if let Some(now) = self.target(&note_of(&s[7..]).0).and_then(|old| self.at.get(&old)) {
                    orphans.entry(*now).or_default().push(s.clone());
                }
            }
        }
        for (i, r) in t.rows.iter().enumerate() {
            out.push(t.record(r)?);
            self.attached(&r.lines, &mut out)?;
            self.attached(orphans.get(&i).map_or(&[], Vec::as_slice), &mut out)?;
        }
        Ok(out)
    }
}

/// Where the next line belongs.
#[derive(Clone, Copy)]
enum Place {
    File,
    Head(usize),
    Top(usize),
    Record(usize),
}

impl Editor {
    /// The bytes of a `.txtab`. The files it refers to are not read, and so not checked: see [`Editor::load`].
    pub fn new(data: &[u8]) -> Result<Self> {
        Self::with_files(data, NoFiles)
    }

    /// Reads a `.txtab` from a disk.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|e| EditError(format!("{}: {e}", path.display())))?;
        Self::with_files(&data, Directory(path.parent().unwrap_or(Path::new("")).to_owned()))
    }

    pub fn with_files(data: &[u8], files: impl Files + 'static) -> Result<Self> {
        let files: Arc<dyn Files> = Arc::new(files);
        let mut doc = Reader::new().shared_files(Arc::clone(&files)).parse(data);
        if let Some(e) = doc.error.take() {
            return Err(e.into());
        }
        if !doc.recognized {
            return refuse("not a Text Tables file");
        }
        let text = text_of(data)?;
        let newline = if text.split('\n').next().is_some_and(|s| s.ends_with('\r')) { "\r\n" } else { "\n" };
        let tables = doc.tables.into_iter().map(|t| EditTable { table: t, rows: Vec::new(), head: Vec::new(), top: Vec::new(), notes: HashMap::new() });
        let mut e = Self { tables: tables.collect(), data: data.to_vec(), files, newline, head: Vec::new() };
        e.split(text);
        Ok(e)
    }

    /// The table of this name.
    pub fn table(&mut self, name: &str) -> Option<&mut EditTable> {
        self.tables.iter_mut().find(|t| t.table.name.as_deref() == Some(name))
    }

    fn lines_at(&mut self, place: Place) -> &mut Vec<String> {
        match place {
            Place::File => &mut self.head,
            Place::Head(t) => &mut self.tables[t].head,
            Place::Top(t) => &mut self.tables[t].top,
            Place::Record(t) => &mut self.tables[t].rows.last_mut().expect("a record").lines,
        }
    }

    fn split(&mut self, text: &str) {
        let (mut place, mut next) = (Place::File, 0);
        for s in lines(text) {
            if is_table(s) {
                // comments right above the line belong to it
                let mut own = Vec::new();
                if matches!(place, Place::File | Place::Head(_)) {
                    let block = self.lines_at(place);
                    let from = block.iter().rposition(|s| !is_comment(s)).map_or(0, |i| i + 1);
                    own = block.split_off(from);
                }
                place = Place::Head(next);
                next += 1;
                own.push(s.to_owned());
                self.lines_at(place).extend(own);
                continue;
            }
            let data = matches!(place, Place::Top(_) | Place::Record(_));
            if s == "#" || s.starts_with("# ") || s.is_empty() && !data {
                if let Place::Record(t) = place
                    && s.starts_with("# note ")
                {
                    let t = &mut self.tables[t];
                    t.notes.entry(t.rows.len() - 1).or_default().push(s.to_owned());
                }
                self.lines_at(place).push(s.to_owned());
                continue;
            }
            let t = match place {
                Place::File => {
                    // the first record of a file without # table lines
                    self.tables[0].head = std::mem::take(&mut self.head);
                    0
                }
                Place::Head(t) | Place::Top(t) | Place::Record(t) => t,
            };
            let table = &mut self.tables[t];
            if table.table.header && !data {
                table.top.push(s.to_owned());
                place = Place::Top(t);
            } else {
                let i = table.rows.len();
                table.rows.push(Row { values: table.table.records[i].clone(), was: Some((t, i, s.to_owned())), lines: Vec::new() });
                place = Place::Record(t);
            }
        }
    }

    /// The file with the changes. An error when they do not make a readable file.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        let mut out = self.head.clone();
        let mut changed = false;
        for t in &self.tables {
            if let Some(r) = t.table.reference.as_ref().filter(|_| !t.rows.is_empty()) {
                return t.refuse(format!("the data is in {r}"));
            }
            let refers = t.table.reference.is_some();
            changed |= !refers && t.is_changed();
            out.extend(if refers { [&t.head[..], &t.top].concat() } else { t.text_lines()? });
        }
        if out.iter().eq(lines(text_of(&self.data)?)) {
            return Ok(self.data.clone()); // also when its lines end in different ways
        }
        let read = |data: &[u8]| Reader::new().shared_files(Arc::clone(&self.files)).parse(data);
        let mut data = self.join(&out);
        let mut doc = read(&data);
        let mut wrong: Vec<(usize, &str)> = doc.diagnostics.iter().filter(|d| changed && CLAIMS.contains(&d.code)).map(|d| (d.line, d.code)).collect();
        if doc.ok() && !wrong.is_empty() {
            wrong.sort_unstable();
            wrong.dedup();
            for (line, code) in wrong.into_iter().rev() {
                let s = &mut out[line - 1];
                match code {
                    "agg-mismatch" => {
                        out.remove(line - 1);
                    }
                    "order-mismatch" => *s = with_keys(s, &[("order", &[])])?,
                    _ => *s = with_keys(s, &[("max-value-length", &[])])?,
                }
            }
            data = self.join(&out);
            doc = read(&data);
        }
        match doc.error {
            Some(e) => Err(e.into()),
            None => Ok(data),
        }
    }

    fn join(&self, lines: &[String]) -> Vec<u8> {
        let mut out = if self.data.starts_with(BOM) { BOM.to_vec() } else { Vec::new() };
        out.extend_from_slice(lines.join(self.newline).as_bytes());
        if self.data.ends_with(b"\n") {
            out.extend_from_slice(self.newline.as_bytes());
        }
        out
    }
}

fn text_of(data: &[u8]) -> Result<&str> {
    std::str::from_utf8(data.strip_prefix(BOM).unwrap_or(data)).map_err(|e| EditError(e.to_string()))
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.strip_suffix('\n').unwrap_or(text).split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s))
}
