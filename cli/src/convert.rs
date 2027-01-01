//! CSV files into a `.txtab` with their data, and back.

use std::collections::HashSet;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use regex::Regex;
use txtab::{Directory, Doc, IndexMap, Reader, Table, Writer};

use crate::error::{Fail, Result, fail};
use crate::sums::base;
use crate::{at, opened, sums};

/// What a directory is asked for.
const CSV: [&str; 2] = ["csv", "tsv"];

fn has_extension(path: &Path, some: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| some.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn files_in(directory: &Path, keep: impl Fn(&Path) -> bool) -> Result<Vec<PathBuf>> {
    let shown = if directory.as_os_str().is_empty() { Path::new(".") } else { directory };
    let mut out = Vec::new();
    for e in std::fs::read_dir(shown).map_err(|e| at(shown, e))? {
        let path = directory.join(e?.file_name());
        if path.is_file() && keep(&path) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// The files that are meant: a directory stands for its CSV files, and `*` and `?` in a file name work where the shell
/// does not know them.
pub fn expand(asked: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    for path in asked {
        let name = base(path);
        let found = if path.is_dir() {
            let found = files_in(path, |p| has_extension(p, &CSV))?;
            if found.is_empty() {
                return Err(at(path, "no .csv or .tsv files in it"));
            }
            found
        } else if name.contains(['*', '?']) && !path.exists() {
            let pattern = regex::escape(&name).replace(r"\*", ".*").replace(r"\?", ".");
            let pattern = Regex::new(&format!("{}^{pattern}$", if cfg!(windows) { "(?si)" } else { "(?s)" })).map_err(|e| at(path, e))?;
            let found = files_in(path.parent().unwrap_or(Path::new("")), |p| pattern.is_match(&base(p)))?;
            if found.is_empty() {
                return Err(at(path, "no such files"));
            }
            found
        } else {
            vec![path.clone()]
        };
        for f in found {
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    Ok(out)
}

/// The `.txtab` next to a CSV file, when it describes this file and no other.
fn description_of(csv: &Path) -> Option<PathBuf> {
    let path = csv.with_extension("txtab");
    let doc = Reader::new().without_data().load(&path).ok()?;
    (doc.ok() && doc.tables.len() == 1 && doc.references() == [base(csv)]).then_some(path)
}

fn stem(path: &Path) -> String {
    let name = base(path);
    let name = if has_extension(path, &["zip"]) { &name[..name.len() - 4] } else { &name };
    name.rsplit_once('.').map_or(name, |(s, _)| s).to_owned()
}

enum Input {
    Csv(PathBuf),
    /// A Text Tables file, read without the data.
    Tables(PathBuf, Box<Doc>),
}

fn inputs(files: &[PathBuf]) -> Result<Vec<Input>> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for path in expand(files)? {
        let tables = if has_extension(&path, &["txtab", "zip"]) { Some(path.clone()) } else { description_of(&path) };
        if !seen.insert(tables.clone().unwrap_or_else(|| path.clone())) {
            continue; // the CSV file and its description were both given
        }
        out.push(match tables {
            None => Input::Csv(path),
            Some(path) => {
                let doc = Reader::new().without_data().load(&path).map_err(|e| at(&path, e))?;
                match &doc.error {
                    Some(e) => return Err(at(&path, e)),
                    None if !doc.recognized => return Err(at(&path, "not a Text Tables file")),
                    None => Input::Tables(path, Box::new(doc)),
                }
            }
        });
    }
    Ok(out)
}

/// A key may lead to a table of another file.
const ELSEWHERE: &str = "references-unresolved";

/// A file that has to be right: what is wrong with it would be copied.
fn checked(path: &Path) -> Result<Doc> {
    let doc = opened(path)?;
    let wrong = doc.diagnostics.iter().find(|d| d.fails_verify() && d.code != ELSEWHERE).map(ToString::to_string);
    match wrong.or_else(|| sums::check(path, &doc).1.into_iter().next()) {
        Some(w) => fail(format!("{}: {w}; see txtab verify", path.display())),
        None => Ok(doc),
    }
}

/// What was written.
pub struct Packed {
    pub tables: usize,
    pub records: usize,
    pub left_out: Vec<String>,
    /// Keys that lead to a table in none of the files.
    pub unresolved: Vec<String>,
    sources: Vec<Source>,
}

/// A file that was packed, as it was before it was read.
struct Source {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

impl Source {
    fn new(path: PathBuf) -> Result<Self> {
        let m = std::fs::metadata(&path).map_err(|e| at(&path, e))?;
        Ok(Self { size: m.len(), modified: m.modified().ok(), path })
    }

    fn changed(&self) -> bool {
        Self::new(self.path.clone()).map_or(true, |now| (now.size, now.modified) != (self.size, self.modified))
    }
}

/// The files that the tables come from: the CSV files, their descriptions, and the checksum files of those.
fn sources(inputs: &[Input]) -> Result<Vec<Source>> {
    let mut out = IndexMap::new();
    for i in inputs {
        let (path, doc) = match i {
            Input::Csv(path) => (path, None),
            Input::Tables(path, doc) => (path, Some(doc)),
        };
        out.insert(path.clone(), ());
        let Some(doc) = doc else { continue };
        out.extend(sums::files(path).into_iter().map(|f| (path.with_file_name(f), ())));
        // what an archive refers to is inside it
        if !has_extension(path, &["zip"]) {
            // also a script, but it is left out of the new file, and then nothing is deleted
            out.extend(doc.references().into_iter().map(|r| (path.with_file_name(r), ())));
        }
    }
    out.into_keys().map(Source::new).collect()
}

/// Deletes the files that were packed, if the new file has everything that was in them. Returns their paths.
pub fn delete_sources(done: &Packed, output: &Path) -> Result<Vec<PathBuf>> {
    let keep = |why: String| fail(format!("the sources were not deleted: {why}"));
    if !done.left_out.is_empty() {
        return keep("not all of them is in the new file".to_owned());
    }
    if !done.unresolved.is_empty() {
        return keep("a key leads to a table that is in none of them".to_owned());
    }
    // from the disk, with the checksums
    let doc = match checked(output) {
        Ok(doc) => doc,
        Err(e) => return keep(e.0),
    };
    let records: usize = doc.tables.iter().map(|t| t.records.len()).sum();
    if (doc.tables.len(), records) != (done.tables, done.records) {
        return keep(format!("{} has {} tables and {records} records", output.display(), doc.tables.len()));
    }
    drop(doc);
    // the new file may have the name of one of them
    let same = |p: &Path| std::fs::canonicalize(p).ok();
    let mut new = vec![same(output)];
    new.extend(sums::files(output).into_iter().map(|f| same(&output.with_file_name(f))));
    let old: Vec<&Source> = done.sources.iter().filter(|s| !new.contains(&same(&s.path))).collect();
    if let Some(s) = old.iter().find(|s| s.changed()) {
        return keep(format!("{} has changed since it was read", s.path.display()));
    }
    let mut deleted = Vec::new();
    for s in old {
        if let Err(e) = std::fs::remove_file(&s.path) {
            return fail(format!("{}: not deleted: {e}; {} files before it were", s.path.display(), deleted.len()));
        }
        deleted.push(s.path.clone());
    }
    Ok(deleted)
}

/// Writes all tables of the files into one.
pub fn pack(files: &[PathBuf], output: &Path, encoding: Option<&str>, delim: Option<&str>, by_column: bool) -> Result<Packed> {
    let inputs = inputs(files)?;
    let sources = sources(&inputs)?;
    let mut left_out = Vec::new();
    let (mut names, mut head, mut keys) = (HashSet::new(), Vec::<String>::new(), HashSet::new());
    for i in &inputs {
        let Input::Tables(path, doc) = i else { continue };
        for name in doc.tables.iter().filter_map(|t| t.name.as_ref()) {
            if !names.insert(name.clone()) {
                return Err(at(path, format!("there is a table {name} in another file too")));
            }
        }
        if !in_table(doc, inputs.len()) {
            let found = doc.file_lines()?;
            left_out.extend(found.left_out.into_iter().map(|s| format!("{}: {s}", path.display())));
            for s in found.lines {
                let key = s.split(' ').next().filter(|k| k.starts_with("meta-")).map(str::to_owned);
                if head.contains(&s) {
                } else if key.is_some_and(|k| !keys.insert(k)) {
                    left_out.push(format!("{}: {s}", path.display()));
                } else {
                    head.push(s);
                }
            }
        }
    }
    let mut file = Writer::new(output, &head.iter().map(String::as_str).collect::<Vec<_>>())?;
    if by_column {
        file = file.by_column()?;
    }
    let (mut tables, mut records) = (0, 0);
    for i in &inputs {
        let (path, doc) = match i {
            Input::Csv(path) => {
                let data = std::fs::read(path).map_err(|e| at(path, e))?;
                let text = txtab::describe_table(&data, &base(path), encoding, delim, &mut names).map_err(|e| at(path, e))?;
                drop(data);
                let directory = Directory(path.parent().unwrap_or(Path::new("")).to_owned());
                let doc = Reader::new().files(directory).parse(format!("# texttables=1\n{text}").as_bytes());
                if !doc.verified() {
                    let why = doc.diagnostics.iter().map(ToString::to_string).next().unwrap_or_default();
                    return Err(at(path, why));
                }
                (path, doc)
            }
            Input::Tables(path, _) => (path, checked(path)?),
        };
        let own = if in_table(&doc, inputs.len()) { doc.file_lines()? } else { Default::default() };
        let mut left = own.left_out;
        for (mut t, more) in doc.into_tables(&stem(path), &mut names).map_err(|e| at(path, e))? {
            left.extend(more);
            let key = |s: &str| s.split(' ').next().filter(|k| k.starts_with("meta-")).map(str::to_owned);
            let there: HashSet<String> = t.lines.iter().filter_map(|s| key(s)).collect();
            t.lines.extend(own.lines.iter().filter(|s| key(s).is_none_or(|k| !there.contains(&k))).cloned());
            records += file.table(&mut t).map_err(|e| at(path, e))?;
            tables += 1;
        }
        left_out.extend(left.into_iter().map(|s| format!("{}: {s}", path.display())));
    }
    file.finish()?;
    let mut unresolved = Vec::new();
    if inputs.iter().any(|i| matches!(i, Input::Tables(_, d) if d.diagnostics.iter().any(|d| d.code == ELSEWHERE))) {
        let doc = Reader::new().without_data().load(output).map_err(|e| at(output, e))?;
        unresolved.extend(doc.diagnostics.iter().filter(|d| d.code == ELSEWHERE).map(ToString::to_string));
    }
    Ok(Packed { tables, records, left_out, unresolved, sources })
}

/// Does what a file says of itself go to its only table? Else it would be said of the tables of the other files.
fn in_table(doc: &Doc, files: usize) -> bool {
    files > 1 && doc.tables.len() == 1
}

/// A field of RFC 4180. `quoted`: also when it does not need it.
fn field(v: &str, delim: char, quoted: bool) -> String {
    if quoted || v.contains([delim, '"', '\n', '\r']) { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_owned() }
}

fn write_csv(out: &mut dyn Write, t: &Table, delim: char) -> std::io::Result<()> {
    let width = t.width.unwrap_or(0);
    // where there are nulls, an empty text has quotes
    let nulls: Vec<bool> = (0..width).map(|p| t.records.iter().any(|r| r[p].is_none())).collect();
    let mut line = |cells: &mut dyn Iterator<Item = String>| {
        for (i, c) in cells.enumerate() {
            if i > 0 {
                write!(out, "{delim}")?;
            }
            out.write_all(c.as_bytes())?;
        }
        out.write_all(b"\n")
    };
    if let Some(h) = &t.header_cells {
        // in a table stored by column the names are in the place of the header row, which is in title=
        let by_column = t.keys.get("storage") == Some("columns");
        let title = |p: usize| t.column_at(p).filter(|_| by_column)?.attrs.get("title");
        line(&mut h.iter().enumerate().map(|(p, c)| title(p).unwrap_or(c)).map(|c| field(c, delim, width == 1 && c.is_empty())))?;
    }
    for r in &t.records {
        line(&mut r.iter().zip(&nulls).map(|(v, nulls)| match v {
            Some(v) => field(v, delim, v.is_empty() && (*nulls || width == 1)),
            // an empty line is no record for many programs
            None => field("", delim, width == 1),
        }))?;
    }
    Ok(())
}

/// Positions of tables, and of their columns when not all.
pub type Choice = IndexMap<usize, Option<Vec<usize>>>;

/// What `-t` and `-c` ask for; `doc` needs no data. A column is `name`, or `table.name`.
pub fn choose(doc: &Doc, tables: &[String], columns: &[String]) -> Result<Choice> {
    let table = |n: &str| doc.table(n).map(|t| t.position);
    let mut out = Choice::new();
    for n in tables {
        out.insert(table(n).ok_or_else(|| Fail(format!("no table {n}")))?, None);
    }
    let only = match (&out.keys().collect::<Vec<_>>()[..], &doc.tables[..]) {
        ([one], _) => Some(**one),
        ([], [one]) => Some(one.position),
        _ => None,
    };
    for c in columns {
        let find = |t: usize, name: &str| doc.tables[t].position_of(name).map(|p| (t, p));
        let found = only.and_then(|t| find(t, c)).or_else(|| c.split_once('.').and_then(|(t, name)| find(table(t)?, name)));
        let Some((t, p)) = found else {
            return fail(match (only, c.split_once('.')) {
                (_, Some((t, name))) if table(t).is_some() => format!("no column {name} in {t}"),
                (Some(t), _) => format!("no column {c} in {}", doc.tables[t].label()),
                (None, Some((t, _))) => format!("no table {t}"),
                (None, None) => format!("{c}: name its table too, as in {}.{c}", doc.tables.first().map_or_else(|| "table".to_owned(), Table::label)),
            });
        };
        let some = out.entry(t).or_default().get_or_insert_default();
        if !some.contains(&p) {
            some.push(p);
        }
    }
    Ok(out)
}

/// Writes each table as a CSV file into a directory; `choice`: only these. Returns their paths and numbers of records.
pub fn extract(doc: &Doc, directory: &Path, choice: &Choice, delim: char, force: bool) -> Result<Vec<(PathBuf, usize)>> {
    let (mut jobs, mut used) = (Vec::new(), HashSet::new());
    for t in doc.tables.iter().filter(|t| choice.is_empty() || choice.contains_key(&t.position)) {
        if !t.read {
            return fail(format!("{}: its data was not read", t.label()));
        }
        let name = t.name.clone().unwrap_or_else(|| format!("table_{}", t.position));
        // names that differ only in case are one file on many disks
        let (mut file, mut i) = (name.clone(), 2);
        while !used.insert(file.to_lowercase()) {
            file = format!("{name}_{i}");
            i += 1;
        }
        let path = directory.join(format!("{file}.{}", if delim == '\t' { "tsv" } else { "csv" }));
        if path.exists() && !force {
            return fail(format!("{} is there already; --force replaces it", path.display()));
        }
        jobs.push((t, path));
    }
    std::fs::create_dir_all(directory).map_err(|e| at(directory, e))?;
    let mut done = Vec::new();
    for (t, path) in jobs {
        let part = path.with_extension(format!("{}.tmp", std::process::id()));
        let written = std::fs::File::create(&part).and_then(|f| {
            let mut out = BufWriter::new(f);
            write_csv(&mut out, t, delim)?;
            out.flush()?;
            drop(out);
            std::fs::rename(&part, &path)
        });
        if let Err(e) = written {
            let _ = std::fs::remove_file(&part);
            return Err(at(&path, e));
        }
        done.push((path, t.records.len()));
    }
    Ok(done)
}

/// The delimiter of an option: a character or its name.
pub fn delimiter(name: &str) -> Result<char> {
    let mut all = name.chars();
    Ok(match (name, all.next(), all.next()) {
        ("comma", ..) => ',',
        ("semicolon", ..) => ';',
        ("tab" | "\\t", ..) => '\t',
        ("pipe", ..) => '|',
        (_, Some(c), None) if !matches!(c, '"' | '\n' | '\r') => c,
        _ => return Err(Fail(format!("{name} is no delimiter"))),
    })
}

/// Where `extract` writes when it is not told: `shop` for `shop.txtab.zip`.
pub fn directory_for(path: &Path) -> PathBuf {
    PathBuf::from(stem(path))
}

/// The description of several files of one directory as one text.
pub fn describe(files: &[PathBuf], encoding: Option<&str>, delim: Option<&str>) -> Result<String> {
    let (mut out, mut used) = ("# texttables=1\n".to_owned(), HashSet::new());
    for path in files {
        let data = std::fs::read(path).map_err(|e| at(path, e))?;
        out += &txtab::describe_table(&data, &base(path), encoding, delim, &mut used).map_err(|e| at(path, e))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_that_has_changed_stays() {
        let dir = std::env::temp_dir().join(format!("txtab-convert-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (a, b, new) = (dir.join("a.csv"), dir.join("b.csv"), dir.join("all.txtab"));
        std::fs::write(&a, "id\n1\n").unwrap();
        std::fs::write(&b, "id\n1\n").unwrap();
        let done = pack(&[a.clone(), b.clone()], &new, None, None, false).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&b, "id\n1\n2\n").unwrap();
        let why = delete_sources(&done, &new).err().map(|e| e.to_string()).unwrap_or_default();
        let there = a.exists() && b.exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(why.contains("b.csv has changed") && there, "{why}");
    }
}
