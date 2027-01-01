//! A file with all its extensions.

use std::io;
use std::path::Path;
use std::sync::Arc;

use crate::error::Diagnostic;
use crate::files::{Directory, Files, NoFiles};
use crate::model::Doc;
use crate::parse::{BOM, Wanted, parse_core};
use crate::{archive, ext};

/// The extensions of the specification.
pub const EXTENSIONS: [&str; 6] = ["constraints", "formats", "analytics", "sizes", "links", "archive"];

/// Reads a `.txtab` or a `.txtab.zip` from a disk, with the files it refers to.
///
/// The error is that of the disk. What is wrong with the file itself is in [`Doc::diagnostics`].
pub fn load(path: impl AsRef<Path>) -> io::Result<Doc> {
    Reader::new().load(path)
}

/// Reads the bytes of a `.txtab`. Files it refers to are not read: see [`Reader::files`].
pub fn parse(data: &[u8]) -> Doc {
    Reader::new().parse(data)
}

/// The description of a `.txtab` or a `.txtab.zip` without the data, as it is written. The data is not checked, and of an
/// archive with a comment only the comment is read. None: it is not a Text Tables file.
pub fn peek(data: Vec<u8>) -> Result<Option<String>, Diagnostic> {
    let is_ours = |d: &[u8]| d.strip_prefix(BOM).unwrap_or(d).starts_with(b"# texttables=");
    let mut main = data;
    if main.starts_with(b"PK") {
        let (_, inner, comment) = archive::open(main)?;
        if is_ours(&comment) {
            return Ok(Some(String::from_utf8_lossy(&comment).into_owned()));
        }
        main = inner;
    }
    if !is_ours(&main) {
        return Ok(None);
    }
    match archive::text(&main) {
        Some(text) => Ok(Some(archive::description(text).into_iter().flat_map(|s| [s, "\n"]).collect())),
        None => Err(Diagnostic::new("encoding-invalid-bytes", 0, "")),
    }
}

/// A reader with other settings: which extensions it knows, and where the files are.
#[derive(Clone)]
pub struct Reader {
    extensions: Vec<&'static str>,
    files: Arc<dyn Files>,
    wanted: Wanted,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self { extensions: EXTENSIONS.to_vec(), files: Arc::new(NoFiles), wanted: Wanted::All }
    }

    /// Only these extensions; keys and lines of the others are reported as unknown. Names that are not in
    /// [`EXTENSIONS`] are left out.
    pub fn extensions(mut self, names: &[&str]) -> Self {
        self.extensions = EXTENSIONS.into_iter().filter(|x| names.contains(x)).collect();
        self
    }

    /// Where the files are that a document refers to: a [`Directory`], or your own.
    pub fn files(mut self, files: impl Files + 'static) -> Self {
        self.files = Arc::new(files);
        self
    }

    /// Reads the description and the header rows, not the records: [`Table::read`](crate::Table::read) is false, and
    /// [`Table::rows`](crate::Table::rows) is the number of records where the data is in the file itself. The data is not
    /// checked, so the document is not for [`Doc::verified`].
    pub fn without_data(mut self) -> Self {
        self.wanted = Wanted::Nothing;
        self
    }

    /// Reads the data of some tables only, all of it or some columns in the order they are given. Tables and columns are
    /// numbered from 0 as they stand in the data: see [`Table::position`](crate::Table::position) and
    /// [`Table::position_of`](crate::Table::position_of) of a document read [`without_data`](Self::without_data).
    ///
    /// A record has only these columns, and [`Column::position`](crate::Column::position) is the place in it; None for the
    /// others. Of a table stored by column, only the files of these columns are opened. Keys and aggregates that need
    /// more than what was read are not checked.
    pub fn only(mut self, tables: impl IntoIterator<Item = (usize, Option<Vec<usize>>)>) -> Self {
        self.wanted = Wanted::Some(tables.into_iter().collect());
        self
    }

    pub(crate) fn shared_files(mut self, files: Arc<dyn Files>) -> Self {
        self.files = files;
        self
    }

    /// Never fails: see [`Doc::recognized`], [`Doc::error`] and [`Doc::diagnostics`].
    pub fn parse(&self, data: &[u8]) -> Doc {
        let mut doc = parse_core(data, Arc::clone(&self.files), &self.extensions, &self.wanted);
        if !doc.ok() {
            return doc;
        }
        if self.extensions.contains(&"archive") {
            let wrong: Vec<_> = doc.tables.iter().map(|t| (archive::storage(&t.keys).wrong, t.line, t.label())).collect();
            for (n, line, label) in wrong {
                for _ in 0..n {
                    doc.report("storage-invalid", line, label.clone());
                }
            }
        }
        ext::apply(&mut doc, &self.extensions);
        doc
    }

    /// Reads the bytes of a `.txtab.zip`. The files are those in the archive.
    pub fn parse_archive(&self, data: Vec<u8>) -> Doc {
        let (files, main, comment) = match archive::open(data) {
            Ok(x) => x,
            Err(e) => return Doc { diagnostics: vec![e.clone()], error: Some(e), ..Doc::default() },
        };
        let mut doc = self.clone().files(files).parse(&main);
        if doc.ok() && comment.starts_with(b"# texttables=") && !archive::comment_fits(&comment, &main) {
            doc.report("archive-comment-mismatch", 0, "");
        }
        doc
    }

    /// Reads a file from a disk; the files it refers to are next to it.
    pub fn load(&self, path: impl AsRef<Path>) -> io::Result<Doc> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            return Ok(self.parse_archive(data));
        }
        let directory = path.parent().unwrap_or(Path::new("")).to_owned();
        Ok(self.clone().files(Directory(directory)).parse(&data))
    }
}
