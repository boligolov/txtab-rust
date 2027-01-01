//! A CSV file → a `.txtab` that describes it, without rewriting it: the columns, their types, the number of records.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::attrs::Attrs;
use crate::parse::{csv_records, decode_as};
use crate::types::Type;
use crate::vocab::{CORE, fits};
use crate::write::{WriteError, token};

const TYPES: [&str; 10] = ["int", "long", "decimal", "double", "boolean", "date", "datetime", "datetimetz", "time", "uuid"];

/// What stands for a missing value in many exports. Taken for one only when all the other values are of one type.
const NULLS: [&str; 8] = ["NULL", "null", "NA", "N/A", "\\N", "NaN", "None", "-"];

/// Characters that the delimiter is guessed from.
const SAMPLE: usize = 1 << 16;

fn refuse<T>(why: impl Into<String>) -> Result<T, WriteError> {
    Err(WriteError::Value(why.into()))
}

/// A valid name for a column or a table called `name`, not one of `used`; adds it there.
pub fn identifier(name: &str, used: &mut HashSet<String>) -> String {
    let mut n = name.to_owned();
    if !fits("identifier", &n) {
        let ascii: String = name.nfkd().filter(char::is_ascii).collect();
        n = ascii.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("_");
        n = n.trim_matches('_').to_owned();
        if n.is_empty() {
            n = format!("column_{}", used.len());
        } else if n.starts_with(|c: char| c.is_ascii_digit()) {
            n = format!("column_{n}");
        }
    }
    let (mut out, mut i) = (n.clone(), 2);
    while !used.insert(out.clone()) {
        out = format!("{n}_{i}");
        i += 1;
    }
    out
}

/// The delimiter that gives the most fields, the same number in every record of the beginning.
fn guess_delim(text: &str) -> &'static str {
    let mut head = text;
    if let Some((end, _)) = text.char_indices().nth(SAMPLE) {
        head = &text[..end];
        head = head.rfind('\n').map_or(head, |i| &head[..=i]);
    }
    let mut best = ("comma", 1);
    for (name, d) in &CORE.names.delim {
        let mut widths = HashSet::new();
        let read = csv_records(head, *d, Some('"'), |_, fields| {
            widths.insert(fields.len());
            Ok(())
        });
        if let (Ok(()), 1, Some(w)) = (read, widths.len(), widths.iter().next())
            && *w > best.1
        {
            best = (name, *w);
        }
    }
    best.0
}

/// Type and null marker; None when there is nothing to say.
fn infer<'a>(values: impl Iterator<Item = &'a str>) -> (Option<&'static str>, Option<&'static str>) {
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A-?0[0-9]").expect("a regular expression"));
    let some: HashSet<&str> = values.filter(|v| !v.is_empty()).collect();
    if some.is_empty() {
        return (None, None);
    }
    let none = Attrs::new();
    for marker in std::iter::once(None).chain(NULLS.into_iter().filter(|m| some.contains(m)).map(Some)) {
        let left = || some.iter().copied().filter(|v| Some(*v) != marker);
        if left().next().is_none() {
            continue;
        }
        if left().any(|v| CODE.is_match(v) && !v[1..].contains(['-', ':', 'T'])) {
            break; // codes with leading zeros are not numbers
        }
        for t in TYPES {
            let typ = Type::parse(t).expect("a type");
            let digits = t == "boolean" && left().all(|v| v == "0" || v == "1");
            if !digits && left().all(|v| typ.fits(&none, v)) {
                return (Some(t), marker);
            }
        }
    }
    (Some("string"), None)
}

/// The text of a `.txtab` for a CSV file next to it, called `file_name`. The encoding is UTF-8 when it is not given;
/// the delimiter (a character, or `comma`, `tab`, `semicolon`, `pipe`) is guessed.
pub fn describe(data: &[u8], file_name: &str, encoding: Option<&str>, delim: Option<&str>) -> Result<String, WriteError> {
    Ok(format!("# texttables=1\n{}", describe_table(data, file_name, encoding, delim, &mut HashSet::new())?))
}

/// The same without the first line, for a `.txtab` that describes several files. The name of the table is not one of
/// `used`, and is added there.
pub fn describe_table(data: &[u8], file_name: &str, encoding: Option<&str>, delim: Option<&str>, used: &mut HashSet<String>) -> Result<String, WriteError> {
    let label = encoding.unwrap_or("utf-8");
    let Some(found) = decode_as(data, label) else { return refuse(format!("the encoding {label} is not known")) };
    let Some(text) = found.text else { return refuse(format!("not {label}: name the encoding")) };
    let encoding = encoding.filter(|e| !found.marked && !CORE.kinds["encoding"].utf8_labels.contains(&e.trim().to_lowercase()));
    let delim = delim.unwrap_or_else(|| guess_delim(&text));
    if !fits("delim", delim) {
        return refuse(format!("{delim} is no delimiter"));
    }
    let character = CORE.names.delim.get(delim).copied().or(delim.chars().next()).unwrap_or(',');
    let mut records = Vec::new();
    let read = csv_records(&text, character, Some('"'), |line, fields| {
        records.push((line, fields));
        Ok(())
    });
    if let Err(e) = read {
        return refuse(e.to_string());
    }
    let mut rows = records.iter();
    let Some((_, header)) = rows.next() else { return refuse("the file is empty") };
    if let Some((line, r)) = rows.clone().find(|(_, r)| r.len() != header.len()) {
        return refuse(format!("line {line} has {} fields, the header row has {}", r.len(), header.len()));
    }
    if header.iter().collect::<HashSet<_>>().len() != header.len() {
        return refuse("two columns have the same header");
    }
    let line = |keyword: &str, keys: &[(&str, Option<&str>)]| -> Result<String, WriteError> {
        let keys = keys.iter().filter_map(|(k, v)| Some(token(k, (*v)?).map(|t| format!(" {t}")))).collect::<Result<String, _>>()?;
        Ok(format!("# {keyword}{keys}\n"))
    };
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let table = identifier(stem, used);
    let count = rows.len().to_string();
    let mut out =
        line("table", &[("name", Some(&table)), ("reference", Some(file_name)), ("delim", Some(delim)), ("encoding", encoding), ("rows", Some(&count))])?;
    let mut used = HashSet::new();
    for (i, h) in header.iter().enumerate() {
        let name = identifier(h, &mut used);
        let (typ, null) = infer(rows.clone().map(|(_, r)| &r[i][..]));
        out += &line("column", &[("name", Some(&name)), ("title", Some(&h[..]).filter(|h| *h != name)), ("type", typ), ("null", null)])?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let mut used = HashSet::new();
        let all = ["id", "Order №", "order", "id", "2nd", "Сумма", "é--x_"].map(|n| identifier(n, &mut used));
        assert_eq!(all, ["id", "Order_No", "order", "id_2", "column_2nd", "column_5", "e_x"]);
    }

    #[test]
    fn a_csv() {
        let csv = "id;Sum total;code;when\n1;1.5;007;2026-01-02\n2;NA;008;\n";
        let text = describe(csv.as_bytes(), "my data.csv", None, None).unwrap();
        assert_eq!(
            text,
            "# texttables=1\n# table name=my_data reference=\"my data.csv\" delim=semicolon rows=2\n# column name=id type=int\n\
             # column name=Sum_total title=\"Sum total\" type=decimal null=NA\n# column name=code type=string\n# column name=when type=date\n"
        );
        assert!(describe(b"a,b\n1\n", "a.csv", None, Some("comma")).is_err());
        assert!(describe(b"\xff", "a.csv", None, None).is_err());
        assert!(describe(b"\xc0\n", "a.csv", Some("windows-1251"), None).unwrap().contains("encoding=windows-1251"));
    }
}
