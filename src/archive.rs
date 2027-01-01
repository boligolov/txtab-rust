//! The archive extension: `.txtab.zip`, its comment, and tables stored by column.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::Mutex;

use zip::ZipArchive;
use zip::result::{ZipError, ZipResult};

use crate::attrs::Attrs;
use crate::error::Diagnostic;
use crate::files::{Files, resolve};
use crate::model::{Doc, Table};
use crate::parse::{BOM, decode};
use crate::vocab::{fits_ext, uint};

/// Bytes an archive may unpack to; more is taken for a trap.
const LIMIT: u64 = 1 << 32;
const FLAG: &str = "# meta-comment-truncated";

/// The entries of an opened `.txtab.zip`.
pub(crate) struct Archive {
    inner: Mutex<Inner>,
    /// Entries by name, the first of each.
    names: HashMap<String, usize>,
}

struct Inner {
    zip: ZipArchive<Cursor<Vec<u8>>>,
    left: u64,
}

impl Inner {
    fn read(&mut self, index: usize) -> ZipResult<Vec<u8>> {
        let mut out = Vec::new();
        // counts what is really unpacked
        self.zip.by_index(index)?.take(self.left + 1).read_to_end(&mut out)?;
        self.left = self.left.checked_sub(out.len() as u64).ok_or(ZipError::InvalidArchive("more data than the limit".into()))?;
        Ok(out)
    }
}

/// An archive, its main file and its comment.
pub(crate) fn open(data: Vec<u8>) -> Result<(Archive, Vec<u8>, Vec<u8>), Diagnostic> {
    let fail = |why: String| Diagnostic::new("archive-unreadable", 0, why);
    let zip = ZipArchive::new(Cursor::new(data)).map_err(|e| fail(e.to_string()))?;
    let mut names = HashMap::new();
    let mut first = None;
    for i in 0..zip.len() {
        let Some(Ok(name)) = zip.name_for_index(i) else { continue };
        if i == 0 {
            first = Some(name.clone().into_owned());
        }
        if !name.ends_with('/') {
            names.entry(name.into_owned()).or_insert(i);
        }
    }
    let first = first.ok_or_else(|| fail("no files in it".to_owned()))?;
    if !fits_ext("archive", "main-file", &first) {
        return Err(fail(format!("the first entry is {first}")));
    }
    let comment = zip.comment().to_vec();
    let mut inner = Inner { zip, left: LIMIT };
    let main = inner.read(0).map_err(|e| fail(e.to_string()))?;
    Ok((Archive { inner: Mutex::new(inner), names }, main, comment))
}

impl Files for Archive {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let index = *self.names.get(path)?;
        self.inner.lock().ok()?.read(index).ok()
    }

    fn start(&self, path: &str, length: usize) -> Option<Vec<u8>> {
        let index = *self.names.get(path)?;
        let (mut inner, mut out) = (self.inner.lock().ok()?, Vec::new());
        inner.zip.by_index(index).ok()?.take(length as u64).read_to_end(&mut out).ok()?;
        Some(out)
    }

    fn list(&self, directory: &str) -> Vec<String> {
        let prefix = if directory.is_empty() { String::new() } else { format!("{directory}/") };
        let mut out: Vec<String> = self.names.keys().filter_map(|n| n.strip_prefix(&prefix)).map(str::to_owned).collect();
        out.sort();
        out
    }
}

/// Lines of the main file that belong in the ZIP comment.
pub(crate) fn description(main: &str) -> Vec<&str> {
    let mut lines = main.split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s));
    let mut out: Vec<&str> = lines.next().into_iter().collect();
    let mut data = false;
    for s in lines {
        if is_table(s) {
            data = false;
        } else if s.is_empty() || s.trim_matches(' ') == "#" || s == "# --" || s.starts_with("# -- ") {
            continue;
        } else if !s.starts_with("# ") || s.starts_with("# page ") {
            data = true;
        }
        if !data {
            out.push(s);
        }
    }
    out
}

fn is_table(s: &str) -> bool {
    s == "# table" || s.starts_with("# table ")
}

/// Which lines go first when the comment is too long for all.
fn level(s: &str) -> usize {
    match s[2..].split(' ').next().unwrap_or_default() {
        k if k.starts_with("meta-") => 0,
        "column" => 1,
        "value" | "foreign-key" | "unique" | "index" => 2,
        k if k.starts_with("agg-") => 3,
        "sql-pre-data" | "sql-post-data" => 4,
        "sql-dql" => 5,
        _ => 6,
    }
}

pub(crate) fn text(main: &[u8]) -> Option<&str> {
    std::str::from_utf8(main.strip_prefix(BOM).unwrap_or(main)).ok()
}

/// The ZIP comment that a writer puts into the archive; empty when it does not fit at all.
pub(crate) fn comment(main: &[u8], limit: usize) -> Vec<u8> {
    let lines = text(main).map(description).unwrap_or_default();
    let join = |some: &mut dyn Iterator<Item = &str>| some.flat_map(|s| [s, "\n"]).collect::<String>().into_bytes();
    let all = join(&mut lines.iter().copied());
    if all.len() <= limit {
        return all;
    }
    let mut best = Vec::new();
    for n in 0..=6 {
        let rest = lines[1..].iter().copied().filter(|s| is_table(s) || level(s) < n);
        let next = join(&mut [lines[0], FLAG].into_iter().chain(rest));
        if next.len() > limit {
            break;
        }
        best = next;
    }
    best
}

/// Is the ZIP comment the description of the main file?
pub(crate) fn comment_fits(comment: &[u8], main: &[u8]) -> bool {
    let (Ok(comment), Some(main)) = (std::str::from_utf8(comment), text(main)) else { return false };
    let mut got: Vec<&str> = comment.strip_suffix('\n').unwrap_or(comment).split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).collect();
    let want = description(main);
    if got.get(1) != Some(&FLAG) {
        return got == want;
    }
    got.remove(1);
    let mut rest = want.iter();
    let tables = |all: &[&str]| all.iter().filter(|s| is_table(s)).map(|s| (*s).to_owned()).collect::<Vec<_>>();
    got[0] == want[0] && got.iter().all(|s| rest.any(|x| x == s)) && tables(&got) == tables(&want)
}

/// `storage` and `section-size` of a table line.
pub(crate) struct Storage {
    pub columns: bool,
    section: Option<usize>,
    /// How many of the two keys make no sense.
    pub wrong: usize,
}

pub(crate) fn storage(keys: &Attrs) -> Storage {
    let mut out = Storage { columns: false, section: None, wrong: 0 };
    if let Some(s) = keys.get("storage") {
        out.columns = s == "columns" && keys.get("reference").is_some_and(|r| r.ends_with('/'));
        out.wrong += usize::from(!out.columns && s != "rows");
    }
    if let Some(n) = keys.get("section-size") {
        if out.columns && fits_ext("archive", "section-size", n) { out.section = Some(uint(n)) } else { out.wrong += 1 }
    }
    out
}

/// Files of a column by their first record.
type Sections = Vec<(usize, String)>;

/// The records of a table that is stored by column, the header row first. None: it is stored by row. `pick`: only these
/// columns, in this order; the files of others are not opened. Without `data`: the header row only.
pub(crate) fn columns(files: &dyn Files, t: &mut Table, doc: &mut Doc, data: bool, pick: Option<&[usize]>) -> Result<Option<Vec<Vec<String>>>, Diagnostic> {
    let Storage { columns: true, section, .. } = storage(&t.keys) else { return Ok(None) };
    let reference = t.reference.clone().unwrap_or_default();
    let directory = resolve(&reference);
    (t.by_name, t.read) = (true, false);
    // name of a column file, without .col → its sections by their first record
    let mut found: BTreeMap<String, Sections> = BTreeMap::new();
    for path in files.list(&directory) {
        let parts: Vec<&str> = path.split('/').collect();
        let (name, start) = match (section, &parts[..]) {
            (None, [file]) if fits_ext("archive", "column-file", file) => (file.trim_end_matches(".col"), 0),
            (Some(_), [dir, file]) if fits_ext("archive", "column-file", &format!("{dir}.col")) && fits_ext("archive", "section-file", file) => {
                (*dir, uint(file.trim_end_matches(".col")))
            }
            _ => continue,
        };
        found.entry(name.to_owned()).or_default().push((start, path.clone()));
    }
    if found.is_empty() {
        doc.report("reference-not-found", t.line, reference);
        return Ok(Some(Vec::new()));
    }
    let mut names: Vec<(usize, String, Sections)> = Vec::new();
    for (name, sections) in found {
        let (index, name) = name.split_once('-').unwrap_or((&name, ""));
        names.push((uint(index), name.to_owned(), sections));
    }
    names.sort_by_key(|c| c.0);
    if names.iter().enumerate().any(|(i, c)| c.0 != i) {
        doc.report("storage-mismatch", t.line, reference);
        return Ok(Some(Vec::new()));
    }
    if !data {
        // without a header row, a record that is not kept tells the width
        return Ok(Some(vec![names.into_iter().map(|c| c.1).collect()]));
    }
    if let Some(pick) = pick {
        names = pick.iter().filter_map(|p| names.get(*p).cloned()).collect();
    }
    let mut columns: Vec<(String, Vec<String>)> = Vec::new();
    let mut fits = true;
    for (_, name, mut sections) in names {
        sections.sort();
        let mut values: Vec<String> = Vec::new();
        for (k, (start, path)) in sections.into_iter().enumerate() {
            let path = if directory.is_empty() { path } else { format!("{directory}/{path}") };
            let Some(raw) = files.read(&path) else {
                doc.report("reference-not-found", t.line, path);
                return Ok(Some(Vec::new()));
            };
            let Some(body) = decode(t, &raw)? else {
                doc.report("encoding-unsupported", t.line, t.keys.get("encoding").unwrap_or_default());
                return Ok(Some(Vec::new()));
            };
            let before = values.len();
            if !body.is_empty() {
                let body = body.strip_suffix('\n').unwrap_or(&body);
                values.extend(body.split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s).to_owned()));
            }
            if let Some(n) = section {
                fits &= k.checked_mul(n) == Some(start) && before == start && values.len() - before <= n;
            }
        }
        columns.push((name, values));
    }
    let rows = columns.first().map_or(0, |c| c.1.len());
    if !fits || columns.iter().any(|c| c.1.len() != rows) {
        doc.report("storage-mismatch", t.line, reference);
        return Ok(Some(Vec::new()));
    }
    t.read = true;
    let header = t.header.then(|| columns.iter().map(|c| c.0.clone()).collect());
    let mut values: Vec<_> = columns.into_iter().map(|c| c.1.into_iter()).collect();
    let records = (0..rows).map(|_| values.iter_mut().filter_map(Iterator::next).collect());
    Ok(Some(header.into_iter().chain(records).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_comment_is_cut_by_levels() {
        let main = b"# texttables=1\n# meta-a 1\n# -- no\n# table name=t\n# column name=a\n# note x\na\n1\n# table name=u\n# column name=b\n";
        let cut = |n| String::from_utf8(comment(main, n)).unwrap();
        assert_eq!(cut(1000), "# texttables=1\n# meta-a 1\n# table name=t\n# column name=a\n# note x\n# table name=u\n# column name=b\n");
        assert_eq!(cut(95), "# texttables=1\n# meta-comment-truncated\n# meta-a 1\n# table name=t\n# table name=u\n");
        assert_eq!(cut(20), "");
        for n in [1000, 95] {
            assert!(comment_fits(&comment(main, n), main));
        }
        assert!(!comment_fits(b"# texttables=1\n", main));
    }
}
