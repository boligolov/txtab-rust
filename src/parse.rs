//! The core of Text Tables 1: bytes of a `.txtab` → [`Doc`].
//!
//! The rules come from data/core.json. Values stay as written: only nulls become None, and escapes are decoded where a
//! column asks for it. The first FAIL ends the reading.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use encoding_rs::{Encoding, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE};
use indexmap::IndexMap;
use regex::Regex;

use crate::attrs::Attrs;
use crate::error::{Diagnostic, Severity};
use crate::files::Files;
use crate::model::{Column, Doc, ExtLine, FieldReader, Note, Sql, SqlSource, Table};
use crate::types::tokens as boolean_tokens;
use crate::vocab::{CORE, EXTENSIONS, fits, range, regex, uint};
use crate::{archive, check};

type Result<T> = std::result::Result<T, Diagnostic>;

pub(crate) const BOM: &[u8] = b"\xef\xbb\xbf";

fn fail<T>(code: &'static str, line: usize, detail: impl Into<String>) -> Result<T> {
    Err(Diagnostic::new(code, line, detail))
}

/// `key=value` tokens of a system line.
pub(crate) fn tokens(payload: &str, line: usize) -> Result<Vec<(&str, String)>> {
    let (mut out, mut rest) = (Vec::new(), payload.trim_start_matches(' '));
    while !rest.is_empty() {
        let end = rest.find([' ', '=']).unwrap_or(rest.len());
        let key = &rest[..end];
        let Some(after) = rest[end..].strip_prefix('=') else {
            return fail("kv-malformed", line, format!("token without '=': {key}"));
        };
        if key.is_empty() {
            return fail("kv-malformed", line, "token without a key");
        }
        let value;
        if let Some(quoted) = after.strip_prefix('"') {
            let Some((v, left)) = unquote(quoted, '"') else {
                return fail("kv-malformed", line, "unterminated quote");
            };
            if !left.is_empty() && !left.starts_with(' ') {
                return fail("kv-malformed", line, "text after a closing quote");
            }
            (value, rest) = (v.into_owned(), left);
        } else {
            let end = after.find(' ').unwrap_or(after.len());
            (value, rest) = (after[..end].to_owned(), &after[end..]);
        }
        out.push((key, value));
        rest = rest.trim_start_matches(' ');
    }
    Ok(out)
}

/// The text up to the closing quote, a doubled one being one, and what follows. `s` starts after the opening quote.
fn unquote(s: &str, quote: char) -> Option<(Cow<'_, str>, &str)> {
    let (mut from, n) = (0, quote.len_utf8());
    let mut doubled = false;
    loop {
        let end = from + s[from..].find(quote)?;
        if !s[end + n..].starts_with(quote) {
            let (text, q) = (&s[..end], quote.to_string());
            let text = if doubled { Cow::Owned(text.replace(&q.repeat(2), &q)) } else { Cow::Borrowed(text) };
            return Some((text, &s[end + n..]));
        }
        doubled = true;
        from = end + 2 * n;
    }
}

/// The `key=value` tokens at the start of a note or a link, while `known` says so; the text after them; and how many keys are repeated.
pub(crate) fn leading(payload: &str, known: impl Fn(&str) -> bool, is_list: impl Fn(&str) -> bool) -> (Attrs, &str, usize) {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\A([a-z][a-z0-9-]*)=("(?:[^"]|"")*"|[^" ][^ ]*|)(?: +|\z)"#).expect("a regular expression"));
    let (mut keys, mut again, mut s) = (Attrs::new(), 0, payload.trim_matches(' '));
    while let Some(m) = TOKEN.captures(s) {
        let (all, [k, v]) = m.extract();
        if !known(k) && !CORE.is_custom(k) {
            break;
        }
        let v = match v.strip_prefix('"') {
            Some(q) => q[..q.len() - 1].replace("\"\"", "\""),
            None => v.to_owned(),
        };
        if is_list(k) {
            keys.push(k, v);
        } else {
            again += usize::from(keys.has(k) && !CORE.is_custom(k));
            keys.set(k, v);
        }
        s = &s[all.len()..];
    }
    (keys, s, again)
}

/// Keys, text and the number of repeated keys of a note. Never fails.
pub(crate) fn note_of(payload: &str) -> (Attrs, &str, usize) {
    let (keys, s, again) = leading(payload, |k| CORE.lines["note"].keys.contains_key(k), |k| CORE.is_list("note", k));
    let text = if s == "--" { "" } else { s.strip_prefix("-- ").unwrap_or(s) };
    (keys, text.trim_matches(' '), again)
}

/// Fields of one line (RFC 4180 within the line).
pub(crate) fn split_line(s: &str, delim: char, quote: Option<char>, line: usize) -> Result<Vec<Cow<'_, str>>> {
    let (mut out, mut rest) = (Vec::new(), s);
    loop {
        if let Some((q, quoted)) = quote.and_then(|q| Some((q, rest.strip_prefix(q)?))) {
            let Some((v, left)) = unquote(quoted, q) else {
                return fail("quote-malformed", line, "no closing quote on the line");
            };
            out.push(v);
            if left.is_empty() {
                return Ok(out);
            }
            let Some(next) = left.strip_prefix(delim) else {
                return fail("quote-malformed", line, "text after a closing quote");
            };
            rest = next;
            continue;
        }
        let Some((v, next)) = rest.split_once(delim) else {
            out.push(Cow::Borrowed(rest));
            return Ok(out);
        };
        out.push(Cow::Borrowed(v));
        rest = next;
    }
}

/// RFC 4180 records of another file; quoted fields may span lines. `each` gets the line and the fields.
pub(crate) fn csv_records<'a>(text: &'a str, delim: char, quote: Option<char>, mut each: impl FnMut(usize, Vec<Cow<'a, str>>) -> Result<()>) -> Result<()> {
    let (mut rest, mut line) = (text, 1);
    while !rest.is_empty() {
        let (start, mut fields) = (line, Vec::new());
        loop {
            if let Some((q, quoted)) = quote.and_then(|q| Some((q, rest.strip_prefix(q)?))) {
                let Some((v, left)) = unquote(quoted, q) else {
                    return fail("quote-malformed", start, "no closing quote");
                };
                line += v.matches('\n').count();
                fields.push(v);
                if let Some(next) = left.strip_prefix(delim) {
                    rest = next;
                    continue;
                }
                let next = left.strip_prefix('\n').or_else(|| left.strip_prefix("\r\n"));
                if next.is_none() && !left.is_empty() {
                    return fail("quote-malformed", start, "text after a closing quote");
                }
                rest = next.unwrap_or(left);
                line += 1;
                break;
            }
            let end = rest.find([delim, '\n']).unwrap_or(rest.len());
            let v = &rest[..end];
            if let Some(next) = rest[end..].strip_prefix(delim) {
                fields.push(Cow::Borrowed(v));
                rest = next;
                continue;
            }
            fields.push(Cow::Borrowed(v.strip_suffix('\r').unwrap_or(v)));
            rest = rest[end..].strip_prefix('\n').unwrap_or("");
            line += 1;
            break;
        }
        each(start, fields)?;
    }
    Ok(())
}

pub(crate) fn unescape(v: &str) -> String {
    let names = &CORE.names.escape["backslash"];
    let (mut out, mut rest) = (String::with_capacity(v.len()), v);
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let two = rest[at..].char_indices().nth(2).map_or(rest.len(), |(i, _)| at + i);
        match names.get(&rest[at..two]) {
            Some(x) => {
                out.push_str(x);
                rest = &rest[two..];
            }
            None => {
                out.push('\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out + rest
}

/// Does a path lead out of the directory of the file?
pub(crate) fn unsafe_path(path: &str) -> bool {
    if CORE.kinds["path"].unsafe_patterns.iter().any(|p| regex(p).is_match(path)) {
        return true;
    }
    let mut depth = 0;
    for s in path.split('/') {
        match s {
            ".." if depth == 0 => return true,
            ".." => depth -= 1,
            "" | "." => {}
            _ => depth += 1,
        }
    }
    false
}

/// Bytes of a file that were read in an encoding.
pub(crate) struct Decoded {
    /// None: the bytes are not valid in it, or there is a U+0000.
    pub text: Option<String>,
    /// A byte order mark said what the encoding is.
    pub marked: bool,
}

/// Reads bytes in the encoding their byte order mark tells, else in that of a label; None when the label is not known.
pub(crate) fn decode_as(raw: &[u8], label: &str) -> Option<Decoded> {
    let marks = [(BOM, UTF_8), (&b"\xff\xfe"[..], UTF_16LE), (b"\xfe\xff", UTF_16BE)];
    let mark = marks.iter().find_map(|(mark, e)| Some((raw.strip_prefix(*mark)?, *e)));
    let marked = mark.is_some();
    let (raw, encoding) = match mark {
        Some(x) => x,
        None => (raw, Encoding::for_label(label.as_bytes()).filter(|e| *e != REPLACEMENT)?),
    };
    let text = encoding.decode_without_bom_handling_and_without_replacement(raw).filter(|t| !t.contains('\0'));
    Some(Decoded { text: text.map(Cow::into_owned), marked })
}

/// The text of a file of a table; None when its encoding is not known.
pub(crate) fn decode(t: &Table, raw: &[u8]) -> Result<Option<String>> {
    match decode_as(raw, t.keys.get("encoding").unwrap_or("utf-8")) {
        None => Ok(None),
        Some(Decoded { text: None, .. }) => fail("encoding-invalid-bytes", t.line, t.reference.clone().unwrap_or_default()),
        Some(d) => Ok(d.text),
    }
}

/// What a set of extensions adds to the core.
fn known(extensions: &[&'static str], line: &str, key: &str) -> bool {
    extensions.iter().map(|x| &EXTENSIONS[*x]).any(|x| match line {
        "table" => x.table.contains_key(key),
        "column" => x.column.contains_key(key),
        _ => false,
    })
}

fn known_line(extensions: &[&'static str], keyword: &str) -> bool {
    extensions.iter().flat_map(|x| EXTENSIONS[*x].lines.keys()).any(|k| match k.strip_suffix('*') {
        Some(prefix) => keyword.starts_with(prefix),
        None => keyword == k,
    })
}

/// A key set of a `# unique` or `# index` line.
struct Set {
    index: bool,
    line: usize,
    columns: Option<Vec<String>>,
}

struct ForeignKeyLine {
    line: usize,
    columns: Option<Vec<String>>,
    references: Option<String>,
    on_delete: Option<String>,
    on_update: Option<String>,
}

struct Label {
    line: usize,
    column: String,
    value: String,
    label: String,
}

/// Lines of a block that wait until the whole file is read.
#[derive(Default)]
pub(crate) struct Block {
    columns: Vec<Column>,
    foreign_keys: Vec<ForeignKeyLine>,
    sets: Vec<Set>,
    labels: Vec<Label>,
    meta: IndexMap<String, String>,
    ext_lines: Vec<ExtLine>,
}

/// The table that is being read.
struct Open {
    table: Table,
    block: Block,
    delim_written: bool,
    bound: bool,
    /// First and last record of the open page, and its line.
    page: Option<(usize, usize, usize)>,
    after_page: bool,
    /// Records so far, those that are not kept too.
    count: usize,
    /// False: only the description and the header row are read.
    data: bool,
    /// The columns to read, when not all.
    pick: Option<Vec<usize>>,
    /// The records come with the picked columns only.
    picked: bool,
    /// Fields in a record of the file.
    fields: Option<usize>,
}

/// What a reader is asked for.
#[derive(Clone)]
pub(crate) enum Wanted {
    All,
    Nothing,
    /// Positions of tables, and of their columns when not all.
    Some(HashMap<usize, Option<Vec<usize>>>),
}

struct Reading<'a> {
    doc: Doc,
    extensions: &'a [&'static str],
    /// The first line.
    first: Attrs,
    file: Block,
    /// Tables that are finished.
    blocks: Vec<Block>,
    names: HashSet<String>,
    /// Record above each note, while its address is not resolved.
    above: Vec<Option<usize>>,
    /// Comments among the records: of the table above when a record follows, else of the next one.
    comments: Vec<(usize, String)>,
    wanted: &'a Wanted,
}

/// Bytes at the start of a file that should have its header row.
const START: usize = 1 << 16;

/// Reads the core, with the keys and lines of `extensions` not reported as unknown.
pub(crate) fn parse_core(data: &[u8], files: Arc<dyn Files>, extensions: &[&'static str], wanted: &Wanted) -> Doc {
    let mut r = Reading {
        doc: Doc { files, ..Doc::default() },
        extensions,
        first: Attrs::new(),
        file: Block::default(),
        blocks: Vec::new(),
        names: HashSet::new(),
        above: Vec::new(),
        comments: Vec::new(),
        wanted,
    };
    let data = data.strip_prefix(BOM).unwrap_or(data);
    let first = data.split(|b| *b == b'\n').next().unwrap_or_default();
    let first = first.strip_suffix(b"\r").unwrap_or(first);
    if !first.starts_with(CORE.file.recognized_by.as_bytes()) {
        return r.doc;
    }
    r.doc.recognized = true;
    if let Err(e) = r.read(data, first) {
        r.doc.error = Some(e.clone());
        r.doc.diagnostics.push(e);
    }
    r.doc
}

fn is_system(s: &str) -> bool {
    s == "#" || s.starts_with("# ")
}

/// Keyword and payload of a system line.
fn keyword(s: &str) -> (&str, &str) {
    let s = s.get(2..).unwrap_or_default();
    s.split_once(' ').unwrap_or((s, ""))
}

fn list(v: &str) -> Vec<String> {
    v.split(',').map(str::to_owned).collect()
}

impl Reading<'_> {
    fn warn(&mut self, code: &'static str, line: usize, detail: impl Into<String>) {
        self.doc.report(code, line, detail);
    }

    fn read(&mut self, data: &[u8], first: &[u8]) -> Result<()> {
        if !first.is_ascii() {
            return fail("first-line-not-ascii", 1, "");
        }
        let line_at = |at: usize| data[..at].iter().filter(|b| **b == b'\n').count() + 1;
        let text = match std::str::from_utf8(data) {
            Ok(t) => t,
            Err(e) => return fail("encoding-invalid-bytes", line_at(e.valid_up_to()), ""),
        };
        if let Some(at) = text.find('\0') {
            return fail("encoding-invalid-bytes", line_at(at), "U+0000");
        }
        self.first_line(&text[2..first.len()])?;
        let mut cur: Option<Open> = None;
        let mut in_data = false;
        let text = text.strip_suffix('\n').unwrap_or(text);
        for (i, s) in text.split('\n').enumerate().skip(1) {
            let (s, line) = (s.strip_suffix('\r').unwrap_or(s), i + 1);
            if is_system(s) {
                self.system_line(s, line, &mut cur, &mut in_data)?;
                continue;
            }
            if s.is_empty() && !in_data {
                continue;
            }
            let t = match &mut cur {
                Some(t) => t,
                None => cur.insert(self.implicit(line)?),
            };
            if t.table.reference.is_some() {
                return fail("data-in-reference-table", line, "");
            }
            let quoted = t.table.quote.is_some_and(|q| s.starts_with(q));
            if t.table.width.is_none() && !t.delim_written && !quoted && !s.contains(t.table.delim) && s.contains(&CORE.native.delim_suspects[..]) {
                self.warn("delim-missing", line, "");
            }
            in_data = true;
            t.after_page = false;
            t.table.lines.append(&mut self.comments);
            if !t.data && t.bound {
                t.count += 1;
                continue;
            }
            let fields = split_line(s, t.table.delim, t.table.quote, line)?;
            self.record(t, fields, line)?;
        }
        if let Some(mut t) = cur {
            t.table.lines.append(&mut self.comments);
            self.finish(t)?;
        }
        self.doc.meta = std::mem::take(&mut self.file.meta);
        self.doc.ext_lines = std::mem::take(&mut self.file.ext_lines);
        if let Some(claim) = self.first.get("tables").map(uint) {
            let n = self.doc.tables.len();
            if claim != n {
                self.warn("tables-mismatch", 1, format!("tables={claim}, found {n}"));
            }
        }
        let blocks = std::mem::take(&mut self.blocks);
        resolve_keys(&mut self.doc, &blocks);
        check::primary_keys(&mut self.doc);
        check::values(&mut self.doc);
        self.resolve_notes();
        Ok(())
    }

    fn first_line(&mut self, payload: &str) -> Result<()> {
        let first = self.kv("first line", payload, 1)?;
        self.doc.version = first.get("texttables").unwrap_or_default().to_owned();
        if self.doc.version != "1" {
            self.warn("version-unknown", 1, self.doc.version.clone());
        }
        self.first = self.check_keys("first line", first, 1)?;
        for (k, v) in self.first.iter() {
            if k != "texttables" && CORE.lines["first line"].keys.contains_key(k) {
                self.doc.first_line.set_all(k, v.to_vec());
            }
        }
        Ok(())
    }

    /// Tokens of a line as keys and values; a repeated key is reported.
    fn kv(&mut self, kind: &str, payload: &str, line: usize) -> Result<Attrs> {
        let mut out = Attrs::new();
        for (k, v) in tokens(payload, line)? {
            if CORE.is_list(kind, k) {
                out.push(k, v);
                continue;
            }
            if out.has(k) && !CORE.is_custom(k) {
                self.warn("key-duplicate", line, k);
            }
            out.set(k, v);
        }
        Ok(out)
    }

    /// The keys that count.
    fn check_keys(&mut self, kind: &str, attrs: Attrs, line: usize) -> Result<Attrs> {
        let (spec, mut out) = (&CORE.lines[kind], Attrs::new());
        for (k, all) in attrs.iter() {
            if CORE.is_custom(k) {
                out.set_all(k, all.to_vec());
                continue;
            }
            if spec.misplaced_keys.iter().any(|x| x == k) {
                self.warn("key-misplaced", line, k);
                continue;
            }
            let Some(d) = CORE.key(kind, k) else {
                if !known(self.extensions, kind, k) {
                    self.warn(spec.unknown_key.as_deref().unwrap_or("key-unknown"), line, k);
                }
                out.set_all(k, all.to_vec());
                continue;
            };
            let mut good = all.to_vec();
            good.retain(|v| fits(&d.kind, v));
            if good.len() < all.len() {
                let (code, what) = (d.invalid.as_deref().unwrap_or("value-invalid"), format!("{k}={}", all.join(", ")));
                if Diagnostic::new(code, 0, "").severity() == Severity::Fail {
                    return fail(code, line, what);
                }
                self.warn(code, line, what);
                if !d.list {
                    good = all.to_vec(); // kept as written
                }
            }
            if let Some(code) = d.unsafe_path.as_deref().filter(|_| unsafe_path(&all[0])) {
                return fail(code, line, &all[0]);
            }
            if d.only_with.as_deref().is_some_and(|other| !attrs.has(other)) {
                self.warn("key-misplaced", line, k);
                continue;
            }
            out.set_all(k, good);
        }
        Ok(out)
    }

    fn system_line(&mut self, s: &str, line: usize, cur: &mut Option<Open>, in_data: &mut bool) -> Result<()> {
        let (kw, payload) = if s.trim_matches(' ') == "#" { ("--", "") } else { keyword(s) };
        if kw == "--" || CORE.is_custom(kw) {
            if s.trim_matches(' ') != "#" {
                let lines = match cur {
                    _ if *in_data => &mut self.comments,
                    Some(t) => &mut t.table.lines,
                    None => &mut self.doc.lines,
                };
                lines.push((line, s[2..].to_owned()));
            }
            return Ok(());
        }
        if kw == "table" {
            if *in_data && cur.as_ref().is_some_and(|t| t.table.implicit) {
                return fail("data-in-file-block", line, "");
            }
            let f = &self.file;
            if cur.is_none() && !(f.columns.is_empty() && f.foreign_keys.is_empty() && f.sets.is_empty() && f.labels.is_empty()) {
                return fail("column-in-file-block", line, "");
            }
            if let Some(t) = cur.take() {
                self.finish(t)?;
            }
            let mut next = self.new_table(payload, line)?;
            next.table.lines.append(&mut self.comments);
            *cur = Some(next);
            *in_data = false;
            return Ok(());
        }
        let Some(t) = cur else {
            return self.directive(kw, payload, line, None);
        };
        // without a header row a page may start before the first record
        if kw == "page" && (*in_data || (!t.table.header && t.table.reference.is_none())) {
            *in_data = true;
            return self.page(t, payload, line);
        }
        if *in_data && kw == "note" {
            let above = t.count.checked_sub(1);
            self.note(payload, line, Some(t.table.position), above);
            return Ok(());
        }
        let after_page = std::mem::take(&mut t.after_page);
        if *in_data && kw == "header" {
            let cells = split_line(payload, t.table.delim, t.table.quote, line)?;
            let same = t.pick.is_some() || t.table.header_cells.as_ref().is_some_and(|h| cells.iter().eq(h.iter()));
            if !after_page || !t.table.header || !same {
                self.warn("page-mismatch", line, "");
            }
            return Ok(());
        }
        if *in_data {
            return fail("directive-after-data", line, kw);
        }
        self.directive(kw, payload, line, Some(t))
    }

    /// A line of the file block, or of the block of a table.
    fn directive(&mut self, kw: &str, payload: &str, line: usize, mut t: Option<&mut Open>) -> Result<()> {
        if !regex(&CORE.file.keyword_pattern).is_match(kw) {
            return fail("keyword-malformed", line, kw);
        }
        let position = t.as_ref().map(|t| t.table.position);
        let header = t.as_ref().is_none_or(|t| t.table.header);
        if !matches!(kw, "column" | "note" | "page" | "header") {
            let lines = t.as_mut().map_or(&mut self.doc.lines, |t| &mut t.table.lines);
            lines.push((line, format!("{kw} {payload}").trim_end().to_owned()));
        }
        // the file block may turn out to be that of the only table
        let mut file = std::mem::take(&mut self.file);
        let done = self.block_line(kw, payload, line, position, header, t.map_or(&mut file, |t| &mut t.block));
        self.file = file;
        done
    }

    fn block_line(&mut self, kw: &str, payload: &str, line: usize, position: Option<usize>, header: bool, block: &mut Block) -> Result<()> {
        match kw {
            "column" => {
                let attrs = self.kv(kw, payload, line)?;
                self.column(attrs, line, header, &mut block.columns)?;
            }
            "foreign-key" => {
                let a = self.kv(kw, payload, line)?;
                let a = self.check_keys(kw, a, line)?;
                let own = |k: &str| a.get(k).map(str::to_owned);
                block.foreign_keys.push(ForeignKeyLine {
                    line,
                    columns: a.get("columns").map(list),
                    references: own("references"),
                    on_delete: own("on-delete"),
                    on_update: own("on-update"),
                });
            }
            "unique" | "index" => {
                let a = self.kv(kw, payload, line)?;
                let a = self.check_keys(kw, a, line)?;
                block.sets.push(Set { index: kw == "index", line, columns: a.get("columns").map(list) });
            }
            "value" => {
                static LABEL: LazyLock<Regex> =
                    LazyLock::new(|| Regex::new(r#"\A *col=([^ ]+) +("(?:[^"]|"")*"|[^" ][^ ]*) +([^ ].*)\z"#).expect("a regular expression"));
                let Some((_, [column, v, label])) =
                    LABEL.captures(payload.trim_end_matches(' ')).map(|m| m.extract()).filter(|(_, [c, _, _])| fits("identifier", c))
                else {
                    self.warn("label-malformed", line, "");
                    return Ok(());
                };
                let value = v.strip_prefix('"').map_or_else(|| v.to_owned(), |q| q[..q.len() - 1].replace("\"\"", "\""));
                block.labels.push(Label { line, column: column.to_owned(), value, label: label.to_owned() });
            }
            "note" => self.note(payload, line, position, None),
            "page" | "header" => self.warn("page-mismatch", line, ""),
            _ if kw.starts_with("sql-") && CORE.lines.contains_key(kw) => self.sql(kw, payload, line, position)?,
            _ if kw.starts_with("meta-") => {
                let key = &kw[5..];
                if block.meta.insert(key.to_owned(), payload.trim_matches([' ', '\t']).to_owned()).is_some() {
                    self.warn("meta-duplicate", line, key);
                }
            }
            _ if known_line(self.extensions, kw) => {
                block.ext_lines.push(ExtLine { keyword: kw.to_owned(), payload: payload.to_owned(), line });
            }
            _ => self.warn("keyword-unknown", line, kw),
        }
        Ok(())
    }

    fn column(&mut self, attrs: Attrs, line: usize, header: bool, columns: &mut Vec<Column>) -> Result<()> {
        let attrs = self.check_keys("column", attrs, line)?;
        if header && !attrs.has("name") {
            return fail("column-missing-name", line, "");
        }
        if !header && !attrs.has("index") {
            return fail("column-missing-index", line, "");
        }
        let boolean = &CORE.types["boolean"];
        let no = boolean_tokens(&attrs, "false", &boolean.no);
        if attrs.get("type") == Some("boolean") && boolean_tokens(&attrs, "true", &boolean.yes).iter().any(|x| no.contains(x)) {
            return fail("value-invalid", line, "true and false have a token in common");
        }
        let keys = &CORE.lines["column"].keys;
        let written = |k: &str| attrs.has(k) && !(attrs.get(k) == Some("0") && keys.get(k).is_some_and(|d| d.kind == "flag"));
        if let Some(k) = attrs.keys().find(|k| written(k) && keys.get(*k).is_some_and(|d| d.excludes.iter().any(|x| written(x)))) {
            return fail("value-invalid", line, format!("{k} with another default"));
        }
        for k in attrs.keys() {
            if CORE.dialect_of_type(k).is_some_and(|d| !is_known_dialect(d)) {
                self.warn("sql-dialect-unknown", line, k);
            }
        }
        let c = Column { index: attrs.get("index").filter(|_| !header).map(uint), attrs, line, ..Column::default() };
        let before = columns.len();
        columns.retain(|o| !(c.name().is_some() && o.name() == c.name() || c.index.is_some() && o.index == c.index));
        if columns.len() < before {
            self.warn("column-duplicate", line, c.label());
        }
        columns.push(c);
        Ok(())
    }

    fn note(&mut self, payload: &str, line: usize, table: Option<usize>, above: Option<usize>) {
        let (keys, text, again) = note_of(payload);
        for _ in 0..again {
            self.warn("key-duplicate", line, "");
        }
        self.doc.notes.push(Note { table, row: None, keys, text: text.to_owned(), line });
        self.above.push(above);
    }

    fn sql(&mut self, kw: &str, payload: &str, line: usize, table: Option<usize>) -> Result<()> {
        let payload = payload.trim_matches(' ');
        let (dialect, statement) = payload.split_once(' ').unwrap_or((payload, ""));
        let statement = statement.trim_matches(' ');
        if statement.is_empty() || !CORE.is_dialect(dialect) {
            self.warn("sql-malformed", line, "");
            return Ok(());
        }
        let is_script = statement.strip_prefix(CORE.sql.script_key.as_str()).is_some_and(|s| s.starts_with('='));
        let source = if is_script {
            let all = tokens(statement, line).unwrap_or_default();
            let [(_, path)] = &all[..] else {
                self.warn("sql-malformed", line, "");
                return Ok(());
            };
            if path.is_empty() {
                self.warn("sql-malformed", line, "");
                return Ok(());
            }
            if unsafe_path(path) {
                return fail("reference-escapes-dir", line, path);
            }
            SqlSource::Script(path.clone())
        } else {
            SqlSource::Statement(statement.to_owned())
        };
        if !is_known_dialect(dialect) {
            self.warn("sql-dialect-unknown", line, dialect);
        }
        self.doc.sql.push(Sql { table, keyword: kw.to_owned(), dialect: dialect.to_owned(), source, line });
        Ok(())
    }

    fn new_table(&mut self, payload: &str, line: usize) -> Result<Open> {
        let keys = self.kv("table", payload, line)?;
        let keys = self.check_keys("table", keys, line)?;
        let name = keys.get("name").map(str::to_owned);
        if let Some(n) = name.as_ref().filter(|n| !self.names.insert((*n).clone())) {
            return fail("table-name-duplicate", line, n);
        }
        let t = Table {
            name,
            line,
            position: self.doc.tables.len(),
            rows: keys.get("rows").map(uint),
            header: keys.get("header") != Some("0"),
            primary_key: keys.get("primary-key").map(list).unwrap_or_default(),
            reference: keys.get("reference").map(str::to_owned),
            keys,
            ..Table::default()
        };
        self.prepare(t, Block::default(), line)
    }

    /// The table of a file without `# table` lines: what was the file block is its block.
    fn implicit(&mut self, line: usize) -> Result<Open> {
        let block = Block { meta: self.file.meta.clone(), ..std::mem::take(&mut self.file) };
        self.file.meta = block.meta.clone();
        let lines = std::mem::take(&mut self.doc.lines);
        self.prepare(Table { implicit: true, header: true, lines, ..Table::default() }, block, line)
    }

    fn prepare(&mut self, mut t: Table, block: Block, line: usize) -> Result<Open> {
        let kind = if t.reference.is_none() { &CORE.native } else { &CORE.described };
        let own = |k: &str| t.keys.get(k).or(self.first.get(k));
        let delim = own("delim");
        let one = |v: &str| v.chars().next().unwrap_or_default();
        let name = delim.unwrap_or(&kind.delim);
        let d = CORE.names.delim.get(name).copied().unwrap_or_else(|| one(name));
        let name = own("quote").unwrap_or(&kind.quote);
        let q = CORE.names.quote.get(name).copied().unwrap_or_else(|| Some(one(name)));
        let delim_written = delim.is_some();
        if Some(d) == q {
            return fail("value-invalid", line, "delim equals quote");
        }
        if let Some(r) = t.reference.as_ref().filter(|r| !delim_written && !r.ends_with('/')) {
            self.doc.report("delim-missing", line, r);
        }
        (t.delim, t.quote, t.read) = (d, q, true);
        t.markers = if t.keys.has("null") { t.keys.all("null") } else { self.first.all("null") }.to_vec();
        let (data, pick) = match self.wanted {
            Wanted::All => (true, None),
            Wanted::Nothing => (false, None),
            Wanted::Some(some) => some.get(&t.position).map_or((false, None), |pick| (true, pick.clone())),
        };
        t.partial = !data || pick.is_some();
        Ok(Open { table: t, block, delim_written, bound: false, page: None, after_page: false, count: 0, data, pick, picked: false, fields: None })
    }

    /// Finds the described columns in the data, once the header row or the first record is known.
    fn bind(&mut self, t: &mut Open) {
        t.bound = true;
        let table = &mut t.table;
        table.columns = std::mem::take(&mut t.block.columns);
        let mut taken = HashMap::new();
        let mut cells: HashMap<&str, usize> = HashMap::new();
        for (i, h) in table.header_cells.iter().flatten().enumerate() {
            cells.entry(h).or_insert(i);
        }
        for (n, c) in table.columns.iter_mut().enumerate() {
            if !table.header {
                c.position = match &t.pick {
                    Some(pick) => c.index.and_then(|i| pick.iter().position(|p| *p == i)),
                    None => c.index,
                };
                c.position = c.position.filter(|i| table.width.is_none_or(|w| *i < w));
                taken.extend(c.position.map(|p| (p, n)));
                continue;
            }
            let (name, title) = (c.name(), c.attrs.get("title").filter(|_| !table.by_name));
            let cell = title.or(name).unwrap_or_default();
            let Some(at) = cells.get(cell).copied() else { continue };
            if taken.contains_key(&at) {
                self.doc.report("column-duplicate", c.line, c.label());
                continue;
            }
            taken.insert(at, n);
            c.position = Some(at);
        }
        let boolean = &CORE.types["boolean"];
        table.readers = (0..table.width.unwrap_or(0))
            .map(|p| {
                let none = Attrs::new();
                let a = taken.get(&p).map_or(&none, |n| &table.columns[*n].attrs);
                let typ = crate::types::Type::of(a);
                let mut nulls: Vec<String> = table.markers.iter().chain(a.all("null")).cloned().collect();
                if typ.is_some_and(|t| !t.has_empty()) {
                    nulls.push(String::new()); // there is no empty number or date
                }
                if typ.is_some_and(|t| t.name() == "boolean" && !t.array) {
                    let (yes, no) = (boolean_tokens(a, "true", &boolean.yes), boolean_tokens(a, "false", &boolean.no));
                    nulls.retain(|n| !yes.contains(n) && !no.contains(n));
                }
                FieldReader { nulls, escaped: a.get("escape") == Some("backslash") }
            })
            .collect();
    }

    fn record(&mut self, t: &mut Open, fields: Vec<Cow<'_, str>>, line: usize) -> Result<()> {
        let width = *t.fields.get_or_insert(fields.len());
        if fields.len() != width {
            let place = t.table.reference.as_ref().map_or_else(String::new, |r| format!(", in {r}"));
            return fail("record-arity-mismatch", line, format!("{} instead of {width}{place}", fields.len()));
        }
        let fields = match &t.pick {
            Some(pick) if !t.picked => pick.iter().filter_map(|p| fields.get(*p).cloned()).collect(),
            _ => fields,
        };
        if t.table.header && t.table.header_cells.is_none() {
            t.table.width = Some(fields.len());
            t.table.header_cells = Some(fields.into_iter().map(Cow::into_owned).collect());
            self.bind(t);
            return Ok(());
        }
        if t.table.width.is_none() {
            t.table.width = Some(fields.len());
            self.bind(t);
        }
        t.count += 1;
        t.table.records.push(t.table.readers.iter().zip(&fields).map(|(r, f)| r.read(f)).collect());
        Ok(())
    }

    fn page(&mut self, t: &mut Open, payload: &str, line: usize) -> Result<()> {
        self.close_page(t);
        let a = self.kv("page", payload, line)?;
        let a = self.check_keys("page", a, line)?;
        t.after_page = true;
        let own = t.table.name.clone().unwrap_or_else(|| t.table.position.to_string());
        match a.get("rows").and_then(range) {
            Some((first, last)) if first == t.count && a.get("table").is_none_or(|n| n == own) => t.page = Some((first, last, line)),
            _ => self.warn("page-mismatch", line, ""),
        }
        Ok(())
    }

    fn close_page(&mut self, t: &mut Open) {
        if let Some((_, last, line)) = t.page.take()
            && last.checked_add(1) != Some(t.count)
        {
            self.warn("page-mismatch", line, "");
        }
    }

    fn read_reference(&mut self, t: &mut Open, reference: &str) -> Result<()> {
        let files = Arc::clone(&self.doc.files);
        if self.extensions.contains(&"archive")
            && let Some(rows) = archive::columns(&*files, &mut t.table, &mut self.doc, t.data, t.pick.as_deref())?
        {
            t.picked = true;
            for r in rows {
                self.record(t, r.into_iter().map(Cow::Owned).collect(), 0)?;
            }
            return Ok(());
        }
        t.table.read = false;
        if !t.data && self.header_of_file(t, &*files, reference)? {
            return Ok(());
        }
        let Some(raw) = crate::files::open(&*files, reference) else {
            self.warn("reference-not-found", t.table.line, reference);
            return Ok(());
        };
        let Some(body) = decode(&t.table, &raw)? else {
            self.warn("encoding-unsupported", t.table.line, t.table.keys.get("encoding").unwrap_or_default());
            return Ok(());
        };
        t.table.read = true;
        csv_records(&body, t.table.delim, t.table.quote, |line, fields| self.record(t, fields, line))
    }

    /// Reads the first record of a file, from its start when that is enough. False: it cannot be read.
    fn header_of_file(&mut self, t: &mut Open, files: &dyn Files, reference: &str) -> Result<bool> {
        for length in [START, usize::MAX] {
            let raw = if length == START { files.start(&crate::files::resolve(reference), START) } else { crate::files::open(files, reference) };
            let Some(mut raw) = raw.filter(|_| !reference.ends_with('/')) else { return Ok(false) };
            if raw.len() == length {
                let Some(end) = raw.iter().rposition(|b| *b == b'\n') else { continue };
                raw.truncate(end + 1);
            }
            let Ok(Some(body)) = decode(&t.table, &raw) else { continue };
            let mut first = None;
            // the error ends the reading; one of the record itself may come from the cut
            let _ = csv_records(&body, t.table.delim, t.table.quote, |line, fields| {
                first = Some((line, fields));
                fail("", line, "")
            });
            if let Some((line, fields)) = first {
                self.record(t, fields, line)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn finish(&mut self, mut t: Open) -> Result<()> {
        if let Some(r) = t.table.reference.clone() {
            self.read_reference(&mut t, &r)?;
        }
        self.close_page(&mut t);
        if !t.bound {
            self.bind(&mut t);
        }
        let Open { mut table, mut block, count, data, pick, .. } = t;
        if !data {
            if table.read {
                table.rows = Some(count);
            }
            table.read = false;
            table.records = Vec::new();
        }
        if table.read {
            for c in table.columns.iter().filter(|_| pick.is_none()) {
                if let Some(cells) = &table.header_cells {
                    let title = c.attrs.get("title").filter(|_| !table.by_name);
                    let cell = title.or(c.name()).unwrap_or_default();
                    if !cells.iter().any(|h| h == cell) {
                        let code = if title.is_some() { "column-title-header-mismatch" } else { "column-name-header-mismatch" };
                        self.doc.report(code, c.line, cell);
                    }
                } else if let (Some(i), Some(w)) = (c.index, table.width)
                    && i >= w
                {
                    self.doc.report("column-count-mismatch", c.line, i.to_string());
                }
            }
            if let Some(claim) = table.rows.filter(|n| *n != table.records.len()) {
                self.doc.report("rows-mismatch", table.line, format!("rows={claim}, records {}", table.records.len()));
            }
        }
        for c in &table.columns {
            if let Some(u) = c.attrs.get("unit").and_then(|u| u.strip_prefix('@'))
                && table.column(u).is_none()
            {
                return fail("unit-unknown-column", c.line, format!("@{u}"));
            }
        }
        table.meta = std::mem::take(&mut block.meta);
        table.ext_lines = std::mem::take(&mut block.ext_lines);
        self.doc.tables.push(table);
        self.blocks.push(block);
        Ok(())
    }

    fn resolve_notes(&mut self) {
        let implicit = matches!(&self.doc.tables[..], [t] if t.implicit);
        let mut lost = Vec::new();
        for (n, above) in self.doc.notes.iter_mut().zip(&self.above) {
            let (col, row, key) = (n.keys.get("col"), n.keys.get("row"), n.keys.all("key"));
            if col.is_none() && row.is_none() && key.is_empty() {
                n.row = *above;
                continue;
            }
            if implicit {
                n.table = Some(0);
            }
            let t = n.table.map(|i| &self.doc.tables[i]);
            if let Some(t) = t.filter(|t| !t.read || t.partial) {
                if t.partial {
                    n.row = row.and_then(|r| index(r, if t.read { t.records.len() } else { t.rows? }));
                }
                continue;
            }
            let good = t.is_some_and(|t| {
                if row.is_some() && !key.is_empty() || col.is_some_and(|c| address(t, c).is_none()) {
                    return false;
                }
                n.row = match row {
                    Some(r) => index(r, t.records.len()),
                    None if key.is_empty() => return true,
                    None => t.find(key),
                };
                n.row.is_some()
            });
            if row.is_none() && key.is_empty() {
                n.row = *above;
            }
            if !good {
                lost.push((n.line, n.text.chars().take(40).collect::<String>()));
            }
        }
        for (line, text) in lost {
            self.warn("note-unresolved", line, text);
        }
    }
}

fn is_known_dialect(name: &str) -> bool {
    CORE.sql.dialects.contains_key(name.split('-').next().unwrap_or_default())
}

/// A zero-based index below `len`.
pub(crate) fn index(v: &str, len: usize) -> Option<usize> {
    fits("uint", v).then(|| uint(v)).filter(|i| *i < len)
}

/// The column that `col=` of a note or a link, or a placeholder names: its position, which is None when the column is
/// described but not in the data. None: there is no such column.
pub(crate) fn address(t: &Table, col: &str) -> Option<Option<usize>> {
    if let Some(c) = t.column(col) {
        return Some(c.position);
    }
    if t.header { t.header_cells.as_ref()?.iter().position(|h| h == col) } else { index(col, t.width?) }.map(Some)
}

fn resolve_keys(doc: &mut Doc, blocks: &[Block]) {
    for i in 0..doc.tables.len() {
        let t = &mut doc.tables[i];
        if !t.describes(&t.primary_key) {
            let (line, key) = (t.line, std::mem::take(&mut t.primary_key));
            doc.report("primary-key-unresolved", line, key.join(","));
        }
    }
    for (i, block) in blocks.iter().enumerate() {
        let mut found = Vec::new();
        let mut warn = |code, line, detail: String| found.push(Diagnostic::new(code, line, detail));
        let t = &doc.tables[i];
        let mut labels: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
        for l in &block.labels {
            if t.column(&l.column).is_none() {
                warn("columns-unresolved", l.line, l.column.clone());
            } else if labels.entry(l.column.clone()).or_default().insert(l.value.clone(), l.label.clone()).is_some() {
                warn("key-duplicate", l.line, l.value.clone());
            }
        }
        let (mut unique, mut index, mut set_lines) = (Vec::new(), Vec::new(), HashMap::new());
        for s in &block.sets {
            match s.columns.as_ref().filter(|c| t.describes(c)) {
                None => warn("columns-unresolved", s.line, s.columns.clone().unwrap_or_default().join(",")),
                Some(c) => {
                    set_lines.insert(c.clone(), s.line);
                    if s.index { &mut index } else { &mut unique }.push(c.clone());
                }
            }
        }
        let mut keys = Vec::new();
        for c in &t.columns {
            if let Some(r) = c.attrs.get("references") {
                match c.name() {
                    None => warn("references-unresolved", c.line, r.to_owned()),
                    Some(n) => keys.push((vec![n.to_owned()], r, (None, None), c.line)),
                }
            }
        }
        for f in &block.foreign_keys {
            match (&f.columns, &f.references) {
                (Some(c), Some(r)) => keys.push((c.clone(), r.as_str(), (f.on_delete.clone(), f.on_update.clone()), f.line)),
                _ => warn("references-unresolved", f.line, String::new()),
            }
        }
        let mut foreign_keys = Vec::new();
        for (columns, references, (on_delete, on_update), line) in keys {
            let (name, target) = references.split_once('.').map_or((references, None), |(t, c)| (t, Some(list(c))));
            let to = doc.table(name);
            let target = target.or_else(|| to.map(|t| t.primary_key.clone())).unwrap_or_default();
            if to.is_none_or(|to| !to.describes(&target)) || target.is_empty() || target.len() != columns.len() || !t.describes(&columns) {
                warn("references-unresolved", line, name.to_owned());
                continue;
            }
            foreign_keys.push(crate::model::ForeignKey { columns, table: name.to_owned(), target, on_delete, on_update });
        }
        let t = &mut doc.tables[i];
        (t.labels, t.unique, t.index, t.set_lines, t.foreign_keys) = (labels, unique, index, set_lines, foreign_keys);
        doc.diagnostics.append(&mut found);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(unescape(r"a\nb\\n\x\"), "a\nb\\n\\x\\");
        assert_eq!(unescape(r"\я\t"), "\\я\t");
    }

    #[test]
    fn fields() {
        let split = |s: &str| split_line(s, ';', Some('"'), 1).map(|v| v.join("|"));
        assert_eq!(split(r#"a;"b;""c""";"#).unwrap(), r#"a|b;"c"|"#);
        assert!(split(r#""a"b"#).is_err() && split(r#""a"#).is_err());
        let mut seen = Vec::new();
        csv_records("a,\"b\nc\"\r\nd,e\n\nf\r", ',', Some('"'), |line, f| {
            seen.push((line, f.join("|")));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, [(1, "a|b\nc".into()), (3, "d|e".into()), (4, String::new()), (5, "f".into())]);
    }

    #[test]
    fn paths() {
        assert!(unsafe_path("../a") && unsafe_path("a/../../b") && unsafe_path("/a") && unsafe_path("C:/a") && unsafe_path(r"a\b"));
        assert!(!unsafe_path("a/../b.csv") && !unsafe_path("./a"));
    }
}
