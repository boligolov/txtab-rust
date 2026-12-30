//! What the reader reports: codes of the specification, with their severity, and what they mean in words.

use std::fmt;

use crate::vocab;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The file is not read.
    Fail,
    /// The file is read; what is wrong is ignored and kept.
    Warn,
}

/// One thing that is wrong with a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// The code of the specification, such as `rows-mismatch`.
    pub code: &'static str,
    /// Line of the file, counted from 1; 0 when there is none.
    pub line: usize,
    /// What it is about: a key, a column, a file.
    pub detail: String,
}

impl Diagnostic {
    pub(crate) fn new(code: &'static str, line: usize, detail: impl Into<String>) -> Self {
        Self { code, line, detail: detail.into() }
    }

    /// What only a validator reports is a [`Severity::Fail`].
    pub fn severity(&self) -> Severity {
        match vocab::code(self.code).severity.as_deref() {
            Some("WARN") => Severity::Warn,
            _ => Severity::Fail,
        }
    }

    /// A reader does not have to see it: the data breaks what the description says.
    pub fn validator_only(&self) -> bool {
        vocab::code(self.code).severity.is_none()
    }

    /// Does `txtab verify` fail on it?
    pub fn fails_verify(&self) -> bool {
        self.severity() == Severity::Fail || vocab::code(self.code).verify.as_deref() == Some("FAIL")
    }

    /// The code and the detail in words.
    pub fn message(&self) -> String {
        let text = message(self.code);
        if self.detail.is_empty() { text.to_owned() } else { format!("{text}: {}", self.detail) }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "line {}: ", self.line)?;
        }
        write!(f, "{}: {}", self.code, self.message())
    }
}

impl std::error::Error for Diagnostic {}

fn message(code: &str) -> &'static str {
    match code {
        "encoding-invalid-bytes" => "bytes that are not valid in the encoding of the file",
        "first-line-not-ascii" => "the first line has characters outside ASCII",
        "kv-malformed" => "not a list of key=value",
        "value-invalid" => "a value that is not allowed here",
        "keyword-malformed" => "not a keyword after #",
        "column-in-file-block" => "a line about a table before the first # table line",
        "data-in-file-block" => "records before the first # table line",
        "directive-after-data" => "this line belongs above the records",
        "quote-malformed" => "a quoted field that does not end properly",
        "record-arity-mismatch" => "another number of fields than in the first record",
        "table-name-invalid" => "not an identifier",
        "table-name-duplicate" => "two tables have this name",
        "column-name-invalid" => "a column name that is not an identifier",
        "column-missing-name" => "a column without name=",
        "column-missing-index" => "header=0 needs index= on every column",
        "unit-unknown-column" => "unit=@ names no column",
        "reference-escapes-dir" => "a path that leaves the directory of the file",
        "data-in-reference-table" => "records in a table whose data is in another file",
        "rows-mismatch" => "rows= is not the number of records",
        "tables-mismatch" => "tables= is not the number of tables",
        "primary-key-unresolved" => "primary-key= names a column that is not described",
        "references-unresolved" => "a foreign key that leads nowhere",
        "delim-missing" => "the delimiter is not written down",
        "sql-malformed" => "not a dialect followed by SQL",
        "label-malformed" => "not col=, a value and its label",
        "columns-unresolved" => "names a column that is not described",
        "page-mismatch" => "the page is not what the line says",
        "primary-key-violation" => "the primary key has a null or a repeated value",
        "constraint-violation" => "a value that breaks a constraint",
        "type-mismatch" => "a value that does not fit the type",
        "reference-not-found" => "the file with the data cannot be read",
        "encoding-unsupported" => "an encoding this reader does not know",
        "version-unknown" => "not version 1: read as well as possible",
        "key-unknown" => "a key that is not known",
        "key-duplicate" => "written twice: the last one counts",
        "key-misplaced" => "a key that does not belong on this line",
        "keyword-unknown" => "a keyword that is not known",
        "meta-duplicate" => "the same meta- key twice: the last one counts",
        "note-unresolved" => "the address of the note leads nowhere",
        "sql-dialect-unknown" => "a SQL dialect that is not known",
        "column-unknown-attribute" => "an attribute that is not known",
        "column-duplicate" => "described twice",
        "type-unknown" => "not a type",
        "default-by-unknown" => "not one of now, today, uuid",
        "column-name-header-mismatch" => "no header cell with this name",
        "column-title-header-mismatch" => "no header cell with this title",
        "column-count-mismatch" => "index= beyond the last field",
        "constraint-invalid" => "a constraint that makes no sense",
        "format-invalid" => "a description of the format that makes no sense",
        "format-mismatch" => "a value that is not written as described",
        "analytics-invalid" => "a role, agg, order or agg- line that makes no sense",
        "agg-unknown" => "an aggregate that is not known",
        "agg-duplicate" => "the same aggregate twice: the last one counts",
        "agg-misplaced" => "an aggregate before the first # table line",
        "agg-mismatch" => "the aggregate differs from the data",
        "order-mismatch" => "the records are not in this order",
        "size-invalid" => "not a non-negative integer",
        "columns-mismatch" => "columns= is not the number of fields",
        "max-value-length-mismatch" => "max-value-length= is not the longest value",
        "link-invalid" => "a link that makes no sense",
        "link-unresolved" => "the address of the link leads nowhere",
        "link-duplicate" => "a second link for the same cell: the last one counts",
        "link-unsafe" => "not an http, https or mailto URL",
        "archive-unreadable" => "not an archive with a Text Tables file in it",
        "archive-comment-mismatch" => "the ZIP comment is not the description of the main file",
        "storage-invalid" => "storage= or section-size= that makes no sense",
        "storage-mismatch" => "the column files do not make a table",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use crate::vocab::{CORE, EXTENSIONS};

    #[test]
    fn every_code_has_words() {
        for code in CORE.codes.keys().chain(EXTENSIONS.values().flat_map(|x| x.codes.keys())) {
            assert_ne!(super::message(code), "", "{code}");
        }
    }
}
