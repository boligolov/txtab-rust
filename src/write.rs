//! Writing a new `.txtab` in the native form: `;`, quotes only where needed, nulls as empty fields.
//!
//! The records of a table are read twice, first to see what the data needs (a null marker, escapes, another type), then
//! to write them, so a table of any size takes no memory.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::archive;
use crate::attrs::Attrs;
use crate::model::Record;
use crate::parse::BOM;
use crate::types::Type;
use crate::vocab::{CORE, SQL_TYPE};

/// Why a file was not written.
#[derive(Debug)]
pub enum WriteError {
    /// Something in it cannot be written.
    Value(String),
    Io(io::Error),
    /// The records could not be read: an error of your [`Rows`].
    Rows(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(s) => f.write_str(s),
            Self::Io(e) => e.fmt(f),
            Self::Rows(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for WriteError {}

impl From<io::Error> for WriteError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

type Result<T> = std::result::Result<T, WriteError>;

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(WriteError::Value(why.into()))
}

/// The records of a new table. A `Vec` of records is one; a query of a database can be another.
pub trait Rows {
    /// Gives every record to `each`, from the first one, and stops at an error of it. It is called more than once, and
    /// has to give the same records each time. None is null.
    fn rows(&mut self, each: &mut dyn FnMut(&[Option<&str>]) -> Result<()>) -> Result<()>;

    /// Called with a value that does not fit the type of its column. Change the attributes of the column (and what
    /// `rows` gives, if it needs to) and return true; or return false, and the table is refused.
    fn downgrade(&mut self, _column: usize, _value: &str, _attrs: &mut Attrs) -> bool {
        false
    }
}

impl Rows for Vec<Record> {
    fn rows(&mut self, each: &mut dyn FnMut(&[Option<&str>]) -> Result<()>) -> Result<()> {
        self.iter().try_for_each(|r| each(&r.iter().map(Option::as_deref).collect::<Vec<_>>()))
    }
}

/// A table to write.
pub struct NewTable<'a> {
    pub name: String,
    /// Attributes of the `# column` lines, `name` among them. `null` and `escape` are chosen by the data. A default is
    /// given as it is meant: it is escaped here.
    pub columns: Vec<Attrs>,
    /// Keys of the `# table` line; `name` and `rows` are added, and those that say how the data is written are refused.
    pub keys: Attrs,
    /// System lines after the columns, without the `# `.
    pub lines: Vec<String>,
    pub rows: Box<dyn Rows + 'a>,
}

impl<'a> NewTable<'a> {
    pub fn new(name: impl Into<String>, columns: Vec<Attrs>, rows: impl Rows + 'a) -> Self {
        Self { name: name.into(), columns, keys: Attrs::new(), lines: Vec::new(), rows: Box::new(rows) }
    }
}

/// `key=value` of a system line.
pub(crate) fn token(key: &str, value: &str) -> Result<String> {
    if value.contains(['\n', '\r']) {
        return refuse(format!("{key}: a line break in {:?}", start(value)));
    }
    let quoted = value.is_empty() || value.contains(' ') || value.starts_with('"');
    Ok(if quoted { format!("{key}={}", quote(value, '"')) } else { format!("{key}={value}") })
}

/// The beginning of a value, for a message.
pub(crate) fn start(v: &str) -> String {
    v.chars().take(40).collect()
}

pub(crate) fn quote(v: &str, q: char) -> String {
    format!("{q}{}{q}", v.replace(q, &format!("{q}{q}")))
}

pub(crate) fn escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

/// A field by the core's rules for writers. `alone`: the only one of its record.
pub(crate) fn field(v: &str, alone: bool, delim: char, q: Option<char>) -> Result<String> {
    if v.contains(['\n', '\r']) {
        return refuse(format!("a line break in {:?}: the column needs escape=backslash", start(v)));
    }
    // the separators of ASCII count as spaces in some languages
    let space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let empty = alone && v.is_empty();
    if !(empty || v.contains([delim, '#']) || v.starts_with(space) || v.ends_with(space) || q.is_some_and(|q| v.starts_with(q))) {
        return Ok(v.to_owned());
    }
    match q {
        Some(q) => Ok(quote(v, q)),
        None if empty || v.contains(delim) || v.trim_start_matches([' ', '\t']).starts_with('#') => {
            refuse(format!("{:?} needs quotes, and the table has quote=none", start(v)))
        }
        None => Ok(v.to_owned()),
    }
}

/// What the data of a column needs.
#[derive(Clone, Default)]
struct Plan {
    nulls: bool,
    empty: bool,
    breaks: bool,
    /// Values that a null marker must not be.
    markers: HashSet<String>,
    null: String,
}

/// The number of records, and how each column is written. Changes the attributes of the columns.
fn look(t: &mut NewTable) -> Result<(usize, Vec<Plan>)> {
    loop {
        let mut plans = vec![Plan::default(); t.columns.len()];
        let types: Vec<Option<Type>> = t.columns.iter().map(|c| Type::of(c).filter(|_| c.get("type") != Some("string"))).collect();
        let (mut count, mut misfit) = (0, None);
        let (name, columns) = (&t.name, &t.columns);
        let label = |i: usize| format!("{name}.{}", columns[i].get("name").unwrap_or_default());
        let done = t.rows.rows(&mut |r| {
            count += 1;
            if r.len() != columns.len() {
                return refuse(format!("{name}: a record with {} values instead of {}", r.len(), columns.len()));
            }
            for (i, v) in r.iter().enumerate() {
                let p = &mut plans[i];
                let Some(v) = v else {
                    p.nulls = true;
                    continue;
                };
                p.empty |= v.is_empty();
                p.breaks |= v.contains(['\n', '\r']);
                if v.contains('\0') {
                    return refuse(format!("{}: a value with U+0000, which no text file can hold", label(i)));
                }
                if v.starts_with("\\N") && !p.markers.contains(*v) {
                    p.markers.insert((*v).to_owned());
                }
                if types[i].is_some_and(|t| !t.fits(&columns[i], v)) {
                    misfit = Some((i, (*v).to_owned()));
                    return refuse(format!("{}: {:?} is not a {}", label(i), start(v), columns[i].get("type").unwrap_or_default()));
                }
            }
            Ok(())
        });
        match (done, misfit) {
            (Err(e), Some((i, v))) => {
                if !t.rows.downgrade(i, &v, &mut t.columns[i]) {
                    return Err(e);
                }
                continue;
            }
            (done, _) => done?,
        }
        for (p, c) in plans.iter_mut().zip(&mut t.columns) {
            c.remove("null");
            if p.nulls && Type::of(c).is_none_or(|t| t.has_empty()) {
                if p.empty {
                    p.null = "\\N".to_owned();
                    while p.markers.contains(&p.null) {
                        p.null.push('N');
                    }
                }
                c.set("null", p.null.clone());
            }
            let default = c.get("default").map(str::to_owned);
            p.breaks |= c.get("escape") == Some("backslash") || default.as_ref().is_some_and(|d| d.contains(['\n', '\r']));
            if p.breaks {
                c.set("escape", "backslash");
                if let Some(d) = default {
                    c.set("default", escape(&d));
                }
            }
        }
        return Ok((count, plans));
    }
}

/// Attributes of a column line in the order they are written; the others follow as they are given.
const ORDER: [&str; 16] = [
    "name",
    "title",
    "sql-name",
    "type",
    "unsigned",
    "required",
    "unique",
    "null",
    "escape",
    "enum",
    "default",
    "default-by",
    "identity",
    SQL_TYPE,
    "unit",
    "description",
];

/// Keys that say how the data is written, which is up to the writer.
const OWN: [&str; 9] = ["name", "rows", "header", "delim", "quote", "null", "reference", "encoding", "storage"];

fn system(out: &mut dyn Write, s: &str) -> Result<()> {
    if s.contains(['\n', '\r']) {
        return refuse(format!("a line break in a system line: {:?}", start(s)));
    }
    Ok(writeln!(out, "# {s}")?)
}

fn line<'v>(out: &mut dyn Write, keyword: &str, keys: impl Iterator<Item = (&'v str, &'v String)>) -> Result<()> {
    let tokens = keys.map(|(k, v)| Ok(format!(" {}", token(k, v)?))).collect::<Result<String>>()?;
    system(out, &format!("{keyword}{tokens}"))
}

/// Writes a file; `lines` are system lines of the file block, without the `# `. Returns the number of records of each table.
pub fn write(out: &mut dyn Write, tables: &mut [NewTable], lines: &[&str]) -> Result<Vec<usize>> {
    head(out, lines)?;
    tables.iter_mut().map(|t| table(out, t)).collect()
}

fn head(out: &mut dyn Write, lines: &[&str]) -> Result<()> {
    out.write_all(b"# texttables=1\n")?;
    lines.iter().try_for_each(|s| system(out, s))
}

/// The lines of a table: the number of its records, and how each column is written.
fn block(out: &mut dyn Write, t: &mut NewTable, by_column: bool) -> Result<(usize, Vec<Plan>)> {
    if let Some(k) = OWN.iter().find(|k| t.keys.has(k)) {
        return refuse(format!("{}: {k}= is up to the writer", t.name));
    }
    let (count, plans) = look(t)?;
    let mut keys = Attrs::new().with("name", &t.name).with("rows", count.to_string());
    for (k, v) in t.keys.iter() {
        keys.set_all(k, v.to_vec());
    }
    if by_column {
        keys.set("reference", format!("{}/", t.name));
        keys.set("storage", "columns");
        // the values need none, but aggregates are written like a record
        keys.set("delim", "semicolon");
    }
    line(out, "table", keys.iter().flat_map(|(k, all)| all.iter().map(move |v| (k, v))))?;
    for c in &t.columns {
        let is_type = |k: &str| CORE.dialect_of_type(k).is_some();
        let others = c.keys().filter(|k| !ORDER.contains(k) && !is_type(k));
        let ordered = ORDER.into_iter().flat_map(|o| if o == SQL_TYPE { c.keys().filter(|k| is_type(k)).collect() } else { vec![o] });
        let flag = |k: &str| CORE.lines["column"].keys.get(k).is_some_and(|d| d.kind == "flag");
        let written = ordered.chain(others).flat_map(|k| c.all(k).iter().map(move |v| (k, v)));
        line(out, "column", written.filter(|(k, v)| !(flag(k) && *v == "0")))?;
    }
    for s in &t.lines {
        system(out, s)?;
    }
    Ok((count, plans))
}

/// Returns the number of records.
fn table(out: &mut dyn Write, t: &mut NewTable) -> Result<usize> {
    let (count, plans) = block(out, t, false)?;
    let alone = t.columns.len() == 1;
    let header = t.columns.iter().map(|c| {
        let cell = c.get("title").or(c.get("name")).unwrap_or_default();
        // the only cell with a comma in it would look like a forgotten delimiter
        if alone && cell.contains(&CORE.native.delim_suspects[..]) { Ok(quote(cell, '"')) } else { field(cell, alone, ';', Some('"')) }
    });
    writeln!(out, "{}", header.collect::<Result<Vec<_>>>()?.join(";"))?;
    let mut written = 0;
    t.rows.rows(&mut |r| {
        written += 1;
        for (i, (v, p)) in r.iter().zip(&plans).enumerate() {
            if i > 0 {
                out.write_all(b";")?;
            }
            let text = match v {
                None => field(&p.null, alone, ';', Some('"')),
                Some(v) if p.breaks => field(&escape(v), alone, ';', Some('"')),
                Some(v) => field(v, alone, ';', Some('"')),
            };
            out.write_all(text?.as_bytes())?;
        }
        Ok(out.write_all(b"\n")?)
    })?;
    if written != count {
        return refuse(format!("{}: the data changed while it was read", t.name));
    }
    Ok(count)
}

/// Threads that compress columns.
const THREADS: usize = 4;

fn broken(e: zip::result::ZipError) -> WriteError {
    WriteError::Io(e.into())
}

fn options(size: usize) -> SimpleFileOptions {
    SimpleFileOptions::default().large_file(size >= u32::MAX as usize)
}

/// Writes the lines of a table into `out` and its columns into `files`, each as a file. Returns the number of records.
fn table_by_column(out: &mut dyn Write, files: &mut ZipWriter<BufWriter<File>>, t: &mut NewTable) -> Result<usize> {
    let (count, plans) = block(out, t, true)?;
    let mut columns = vec![Vec::new(); t.columns.len()];
    let mut written = 0;
    t.rows.rows(&mut |r| {
        written += 1;
        for ((v, p), c) in r.iter().zip(&plans).zip(&mut columns) {
            let text = match v {
                None => Cow::Borrowed(&p.null[..]),
                Some(v) if p.breaks => Cow::Owned(escape(v)),
                Some(v) => Cow::Borrowed(*v),
            };
            if c.is_empty() && text.starts_with('\u{feff}') {
                c.extend_from_slice(BOM); // else the value would lose its own
            }
            c.extend_from_slice(text.as_bytes());
            c.push(b'\n');
        }
        Ok(())
    })?;
    if written != count {
        return refuse(format!("{}: the data changed while it was read", t.name));
    }
    let digits = columns.len().saturating_sub(1).to_string().len().max(2);
    let name = |i: usize| format!("{}/{i:0digits$}-{}.col", t.name, t.columns[i].get("name").unwrap_or_default());
    // each column is compressed into an archive of its own, and goes from there as it is
    let pack = |i: usize, data: &[u8]| -> Result<Vec<u8>> {
        let mut z = ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file(name(i), options(data.len())).map_err(broken)?;
        z.write_all(data)?;
        Ok(z.finish().map_err(broken)?.into_inner())
    };
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(THREADS).min(columns.len());
    let work = || {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(data) = columns.get(i) else { return done };
            done.push((i, pack(i, data)));
        }
    };
    let mut packed: Vec<(usize, Result<Vec<u8>>)> = std::thread::scope(|s| {
        let all: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        all.into_iter().flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    packed.sort_by_key(|p| p.0);
    for (_, one) in packed {
        let mut one = ZipArchive::new(Cursor::new(one?)).map_err(broken)?;
        files.raw_copy_file(one.by_index_raw(0).map_err(broken)?).map_err(broken)?;
    }
    Ok(count)
}

/// Writes a `.txtab`, or a `.txtab.zip`. The file appears when it is complete: a failure leaves what was there.
pub fn write_file(path: impl AsRef<Path>, tables: &mut [NewTable], lines: &[&str]) -> Result<Vec<usize>> {
    let mut file = Writer::new(path, lines)?;
    let counts = tables.iter_mut().map(|t| file.table(t)).collect::<Result<_>>()?;
    file.finish()?;
    Ok(counts)
}

/// Writes a file as [`write_file`] does, one table at a time, so that not all of them have to be in memory.
pub struct Writer {
    // closed before the file is removed
    out: BufWriter<File>,
    body: Temporary,
    path: PathBuf,
    /// The name of the main file in an archive.
    zipped: Option<String>,
    /// The files of the columns, until the main file is complete.
    columns: Option<(ZipWriter<BufWriter<File>>, Temporary)>,
}

impl Writer {
    /// `lines` are system lines of the file block, without the `# `.
    pub fn new(path: impl AsRef<Path>, lines: &[&str]) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let zipped = name.to_ascii_lowercase().ends_with(".zip");
        let main = if zipped { &name[..name.len() - 4] } else { name };
        if !main.to_ascii_lowercase().ends_with(".txtab") {
            return refuse(format!("{name}: the name has to end with .txtab or .txtab.zip"));
        }
        let zipped = zipped.then(|| main.to_owned());
        let body = Temporary::next_to(&path);
        let mut out = BufWriter::new(File::create_new(&body.0)?);
        head(&mut out, lines)?;
        Ok(Self { out, body, path, zipped, columns: None })
    }

    /// The next tables are stored by column, so that a reader of some columns opens only these. Only in a `.txtab.zip`.
    /// The data of a table has to fit in memory.
    pub fn by_column(mut self) -> Result<Self> {
        if self.zipped.is_none() {
            return refuse("tables are stored by column only in a .txtab.zip");
        }
        if self.columns.is_none() {
            let files = Temporary::next_to(&self.path);
            self.columns = Some((ZipWriter::new(BufWriter::new(File::create_new(&files.0)?)), files));
        }
        Ok(self)
    }

    /// Adds a table. Returns the number of its records. After an error the file cannot be finished.
    pub fn table(&mut self, t: &mut NewTable) -> Result<usize> {
        match &mut self.columns {
            // a table without columns has nothing to store
            Some((files, _)) if !t.columns.is_empty() => table_by_column(&mut self.out, files, t),
            _ => table(&mut self.out, t),
        }
    }

    /// The file appears. Without this call nothing is left.
    pub fn finish(self) -> Result<()> {
        let Self { out, body, path, zipped, columns } = self;
        out.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        let Some(main) = zipped else { return Ok(std::fs::rename(&body.0, path)?) };
        let packed = Temporary::next_to(&path);
        let data = std::fs::read(&body.0)?;
        let mut z = ZipWriter::new(BufWriter::new(File::create_new(&packed.0)?));
        z.start_file(main, options(data.len())).map_err(broken)?;
        z.write_all(&data)?;
        if let Some((files, place)) = columns {
            files.finish().map_err(broken)?.into_inner().map_err(io::IntoInnerError::into_error)?;
            let mut files = ZipArchive::new(BufReader::new(File::open(&place.0)?)).map_err(broken)?;
            for i in 0..files.len() {
                z.raw_copy_file(files.by_index_raw(i).map_err(broken)?).map_err(broken)?;
            }
        }
        z.set_raw_comment(archive::comment(&data, usize::from(u16::MAX)).into()).map_err(broken)?;
        z.finish().map_err(broken)?.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        Ok(std::fs::rename(&packed.0, path)?)
    }
}

/// A file that is gone when it is not needed any more.
struct Temporary(PathBuf);

impl Temporary {
    fn next_to(path: &Path) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(path.with_file_name(format!(".txtab-{}-{n}.tmp", std::process::id())))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
