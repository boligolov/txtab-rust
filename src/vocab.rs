//! The vocabularies of the specification: data/core.json, extensions.json and ddl.json.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;

type Map<T> = IndexMap<String, T>;

#[derive(Deserialize)]
pub(crate) struct Core {
    pub file: File,
    pub native: Dialect,
    pub described: Dialect,
    pub names: Names,
    pub kinds: Map<Kind>,
    pub lines: Map<Line>,
    pub sql: Sql,
    pub types: Map<TypeDef>,
    pub type_params: Map<Param>,
    pub codes: Map<Code>,
}

#[derive(Deserialize)]
pub(crate) struct File {
    pub recognized_by: String,
    pub keyword_pattern: String,
    pub custom_prefix: String,
}

#[derive(Deserialize)]
pub(crate) struct Dialect {
    pub delim: String,
    pub quote: String,
    #[serde(default)]
    pub delim_suspects: Vec<char>,
}

#[derive(Deserialize)]
pub(crate) struct Names {
    pub delim: Map<char>,
    pub quote: Map<Option<char>>,
    pub escape: Map<Map<String>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Kind {
    pub one_of: Option<Vec<String>>,
    pub pattern: Option<String>,
    pub ordered: bool,
    pub base_names: Option<String>,
    pub names: Option<String>,
    pub max_chars: usize,
    pub excluded_chars: Vec<char>,
    pub unsafe_patterns: Vec<String>,
    pub utf8_labels: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct Line {
    pub unknown_key: Option<String>,
    #[serde(default)]
    pub misplaced_keys: Vec<String>,
    #[serde(default)]
    pub keys: Map<Key>,
    /// Keys that end with a SQL dialect, by what is before it.
    #[serde(default)]
    pub dialect_keys: Map<Key>,
    /// Of agg-*; that of meta-* is only prose.
    #[serde(default)]
    pub known: serde_json::Value,
}

/// A key of a line, or an attribute of a column.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Key {
    pub kind: String,
    pub list: bool,
    pub invalid: Option<String>,
    #[serde(rename = "unsafe")]
    pub unsafe_path: Option<String>,
    pub only_with: Option<String>,
    pub excludes: Vec<String>,
    pub types: Option<Vec<String>>,
    pub not_less_than: Option<String>,
    pub default: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Sql {
    pub dialect_pattern: String,
    pub dialects: Map<String>,
    pub script_key: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct TypeDef {
    #[serde(skip)]
    pub name: String,
    pub pattern: Option<String>,
    /// `pattern`, compiled: it runs on every value.
    #[serde(skip)]
    pub regex: Option<Regex>,
    pub params: Vec<String>,
    pub empty: bool,
    pub min: Option<String>,
    pub max: Option<String>,
    pub unsigned_max: Option<String>,
    /// `min`, `max` and `unsigned_max` as numbers.
    #[serde(skip)]
    pub limits: Option<(i128, i128, i128)>,
    #[serde(rename = "true")]
    pub yes: Vec<String>,
    #[serde(rename = "false")]
    pub no: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct Param {
    pub min: u64,
    pub max: Option<u64>,
    pub not_above: Option<String>,
    pub default: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct Code {
    pub severity: Option<String>,
    pub verify: Option<String>,
}

#[derive(Deserialize)]
struct Extensions {
    extensions: Map<Ext>,
}

#[derive(Deserialize)]
pub(crate) struct Ext {
    pub kinds: Map<Kind>,
    #[serde(default)]
    pub tokens: Map<Token>,
    #[serde(default)]
    pub table: Map<Key>,
    #[serde(default)]
    pub column: Map<Key>,
    #[serde(default)]
    pub lines: Map<Line>,
    pub codes: Map<Code>,
}

#[derive(Deserialize)]
pub(crate) struct Token {
    pub part: String,
    pub pattern: String,
}

#[derive(Deserialize)]
pub(crate) struct Aggregate {
    pub types: Option<Vec<String>>,
    pub result: String,
}

pub(crate) static CORE: LazyLock<Core> = LazyLock::new(|| {
    let mut core: Core = serde_json::from_str(include_str!("data/core.json")).expect("core.json");
    for (name, t) in &mut core.types {
        t.name = name.clone();
        t.regex = t.pattern.as_deref().map(regex);
        let number = |x: &Option<String>| x.as_deref().and_then(|x| x.parse().ok());
        t.limits = number(&t.min).zip(number(&t.max)).zip(number(&t.unsigned_max)).map(|((a, b), c)| (a, b, c));
    }
    core
});

pub(crate) static EXTENSIONS: LazyLock<Map<Ext>> = LazyLock::new(|| {
    let x: Extensions = serde_json::from_str(include_str!("data/extensions.json")).expect("extensions.json");
    x.extensions
});

pub(crate) static AGGREGATES: LazyLock<Map<Aggregate>> = LazyLock::new(|| Map::deserialize(&EXTENSIONS["analytics"].lines["agg-*"].known).expect("agg-*"));

/// A pattern of a vocabulary as a regular expression for the whole string.
pub(crate) fn regex(pattern: &str) -> Regex {
    static SEEN: LazyLock<Mutex<HashMap<String, Regex>>> = LazyLock::new(Mutex::default);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = seen.get(pattern) {
        return r.clone();
    }
    let r = whole(pattern).expect("a pattern of the vocabulary");
    seen.insert(pattern.to_owned(), r.clone());
    r
}

/// A pattern that has to match the whole string.
pub(crate) fn whole(pattern: &str) -> Result<Regex, regex::Error> {
    Regex::new(pattern)?; // on its own first: "a)(b" is wrong, "(?:a)(b)" is not
    Regex::new(&format!(r"\A(?:{pattern})\z"))
}

pub(crate) fn code(code: &str) -> &'static Code {
    CORE.codes.get(code).or_else(|| EXTENSIONS.values().find_map(|x| x.codes.get(code))).expect("a code of the specification")
}

/// A key that starts so ends with a dialect.
pub(crate) const SQL_TYPE: &str = "sql-type-";

impl Core {
    /// What core.json says about a key of a line.
    pub fn key(&self, line: &str, key: &str) -> Option<&Key> {
        let line = &self.lines[line];
        let ends_with_dialect = |start: &str| key.strip_prefix(start).is_some_and(|d| self.is_dialect(d));
        line.keys.get(key).or_else(|| line.dialect_keys.iter().find(|(start, _)| ends_with_dialect(start)).map(|(_, d)| d))
    }

    /// Is it written like a SQL dialect? It may be one that is not known.
    pub fn is_dialect(&self, s: &str) -> bool {
        regex(&self.sql.dialect_pattern).is_match(s)
    }

    /// The dialect at the end of a key such as `sql-type-postgres-17`.
    pub fn dialect_of_type<'a>(&self, key: &'a str) -> Option<&'a str> {
        key.strip_prefix(SQL_TYPE).filter(|d| self.is_dialect(d))
    }

    pub fn is_list(&self, line: &str, key: &str) -> bool {
        self.key(line, key).is_some_and(|k| k.list)
    }

    pub fn is_custom(&self, key: &str) -> bool {
        key.starts_with(&self.file.custom_prefix)
    }
}

impl Kind {
    /// Is `v` a value of this kind?
    pub fn fits(&self, v: &str) -> bool {
        if let Some(some) = &self.one_of {
            return some.iter().any(|x| x == v);
        }
        if self.pattern.as_deref().is_some_and(|p| !regex(p).is_match(v)) {
            return false;
        }
        if self.ordered {
            return range(v).is_some_and(|(first, last)| first <= last);
        }
        if self.base_names.is_some() {
            return crate::types::Type::parse(v).is_some();
        }
        if let Some(names) = &self.names {
            let names = names.rsplit('/').next().unwrap_or_default();
            let known = match names {
                "delim" => CORE.names.delim.contains_key(v),
                "quote" => CORE.names.quote.contains_key(v),
                _ => CORE.names.escape.contains_key(v),
            };
            let n = v.chars().count();
            return known || (0 < n && n <= self.max_chars && !v.contains(&self.excluded_chars[..]));
        }
        true
    }
}

pub(crate) fn fits(kind: &str, v: &str) -> bool {
    CORE.kinds[kind].fits(v)
}

/// The same for a kind that an extension may have added.
pub(crate) fn fits_ext(ext: &str, kind: &str, v: &str) -> bool {
    EXTENSIONS[ext].kinds.get(kind).unwrap_or_else(|| &CORE.kinds[kind]).fits(v)
}

/// "0-99" as numbers.
pub(crate) fn range(v: &str) -> Option<(usize, usize)> {
    let (a, b) = v.split_once('-')?;
    Some((uint(a), uint(b)))
}

/// A number that `uint` allows; what is too large for the machine is the largest there is.
pub(crate) fn uint(v: &str) -> usize {
    v.parse().unwrap_or(usize::MAX)
}
