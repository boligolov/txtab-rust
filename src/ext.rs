//! The extensions on top of the core: constraints, formats, analytics, sizes, links.
//!
//! The rules come from data/extensions.json. An extension reports, and adds [`Column::parsed`], [`Table::links`] and
//! [`Table::aggregates`]; it never changes the records.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::attrs::Attrs;
use crate::model::{Column, Doc, ExtLine, Parsed, Table};
use crate::num::{Decimal, Num};
use crate::parse::{address, index, leading, split_line};
use crate::types::{Type, days, seconds};
use crate::vocab::{AGGREGATES, CORE, EXTENSIONS, TypeDef, fits_ext, regex, uint, whole};

type Report<'a> = dyn FnMut(&'static str, usize, String) + 'a;

/// A type for extensions: without a size.
#[derive(Clone, Copy)]
struct Simple {
    def: &'static TypeDef,
    unsigned: bool,
}

/// A value to compare with others of its type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Value {
    Num(Order),
    /// Seconds, and the digits of the fraction without zeros at the end.
    Time(i64, String),
    Text(String),
}

/// A number that is not NaN.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    NegInfinity,
    Finite(Decimal),
    Infinity,
}

/// What a text is in a type.
enum Read {
    Value(Value),
    Nan,
    /// It does not fit.
    No,
}

const TIMES: [&str; 4] = ["date", "time", "datetime", "datetimetz"];

impl Simple {
    /// None for an array, or without a type.
    fn of(a: &Attrs) -> Option<Self> {
        let t = Type::of(a).filter(|t| !t.array)?;
        Some(Self { def: t.def, unsigned: a.flag("unsigned") && t.def.unsigned_max.is_some() })
    }

    fn named(name: &str) -> Option<Self> {
        Some(Self { def: CORE.types.get(name)?, unsigned: false })
    }

    fn name(&self) -> &'static str {
        &self.def.name
    }

    fn typ(&self) -> Type {
        Type { def: self.def, length: None, precision: None, scale: None, fraction: None, array: false }
    }

    fn is_time(&self) -> bool {
        TIMES.contains(&self.name())
    }

    fn read(&self, s: &str) -> Read {
        if !(self.typ().is_number() || self.is_time()) || !self.def.regex.as_ref().is_some_and(|r| r.is_match(s)) {
            return Read::No;
        }
        let time = |x: Option<(i64, &str)>| x.map(|(n, f)| Value::Time(n, f.trim_end_matches('0').to_owned()));
        let v = match self.name() {
            "date" => days(s).map(|n| Value::Time(n, String::new())),
            "time" => time(seconds(&format!("1970-01-01T{s}")).map(|(n, _)| (n, s.split_once('.').map_or("", |(_, f)| f)))),
            "datetime" | "datetimetz" => time(seconds(s)),
            _ if self.typ().is_integer() && self.typ().integer(self.unsigned, s).is_none() => None,
            _ => match Num::parse(s) {
                Num::Nan => return Read::Nan,
                Num::NegInfinity => Some(Value::Num(Order::NegInfinity)),
                Num::Infinity => Some(Value::Num(Order::Infinity)),
                Num::Finite(d) => Some(Value::Num(Order::Finite(d))),
            },
        };
        v.map_or(Read::No, Read::Value)
    }

    fn fits(&self, s: &str) -> bool {
        !matches!(self.read(s), Read::No)
    }
}

/// Is the type one of `types`? Without such a list any is, and none too.
fn allowed(types: Option<&Vec<String>>, t: Option<Simple>) -> bool {
    types.is_none_or(|some| t.is_some_and(|t| some.iter().any(|x| x == t.name())))
}

/// How the texts of a column are written.
#[derive(Clone)]
enum Format {
    /// In core notation of the type.
    Core(Simple),
    Time(Simple, Pattern),
    Number {
        typ: Simple,
        decimal: char,
        group: Option<char>,
    },
    /// Only divided.
    Text,
}

#[derive(Clone)]
struct Pattern {
    regex: Regex,
    parts: Vec<&'static str>,
    short_year: bool,
}

impl Pattern {
    fn new(typ: Simple, format: &str) -> Option<Self> {
        static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
            let mut names: Vec<&str> = EXTENSIONS["formats"].tokens.keys().map(String::as_str).collect();
            names.sort_by_key(|n| std::cmp::Reverse(n.len()));
            Regex::new(&format!("(?s)'[^']*'|{}|.", names.join("|"))).expect("a regular expression")
        });
        let known = &EXTENSIONS["formats"].tokens;
        let all: Vec<&str> = TOKEN.find_iter(format).map(|m| m.as_str()).collect();
        let (mut parts, mut rx) = (Vec::new(), String::new());
        for (i, t) in all.iter().enumerate() {
            let Some(token) = known.get(*t) else {
                let text = if *t == "''" { "'" } else { t.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')).unwrap_or(t) };
                rx += &regex::escape(text);
                continue;
            };
            let next = all.get(i + 1).copied().unwrap_or_default();
            // one or two digits, and then another: nobody can tell where the first ends
            let digit = |n: usize| next.chars().nth(n).is_some_and(|c| c.is_ascii_digit());
            if matches!(*t, "M" | "d" | "H" | "h") && (digit(0) || digit(1) || known.contains_key(next) && next != "a" && next != "XXX") {
                return None;
            }
            parts.push(token.part.as_str());
            rx += &format!("({})", token.pattern);
        }
        let has = |p: &str| parts.contains(&p);
        let need: &[&str] = match typ.name() {
            "date" => &["year", "month", "day"],
            "time" => &["hour", "minute"],
            "datetime" => &["year", "month", "day", "hour", "minute"],
            _ => &["year", "month", "day", "hour", "minute", "offset"],
        };
        let may: &[&str] = if typ.name() == "date" { &[] } else { &["second", "millisecond", "half"] };
        let once = parts.iter().collect::<HashSet<_>>().len() == parts.len();
        let right = need.iter().all(|p| has(p)) && parts.iter().all(|p| need.contains(p) || may.contains(p));
        let twelve = all.iter().any(|t| matches!(*t, "hh" | "h"));
        if !once || !right || has("half") != twelve || has("millisecond") && !has("second") {
            return None;
        }
        Some(Self { regex: whole(&rx).ok()?, short_year: all.contains(&"yy"), parts })
    }

    /// The text in core notation.
    fn read(&self, typ: Simple, s: &str) -> Option<String> {
        let m = self.regex.captures(s)?;
        let part = |name: &str| self.parts.iter().position(|p| *p == name).map(|i| &m[i + 1]);
        let number = |name: &str| part(name).and_then(|v| v.parse::<u32>().ok());
        let mut out = String::new();
        if typ.name() != "time" {
            let mut y = number("year")?;
            if self.short_year {
                y += if y >= 70 { 1900 } else { 2000 };
            }
            out = format!("{y:04}-{:02}-{:02}", number("month")?, number("day")?);
        }
        if typ.name() != "date" {
            let mut h = number("hour")?;
            if let Some(half) = part("half") {
                if !(1..=12).contains(&h) {
                    return None;
                }
                h = h % 12 + if half.eq_ignore_ascii_case("pm") { 12 } else { 0 };
            }
            if !out.is_empty() {
                out.push('T');
            }
            out += &format!("{h:02}:{}:{}", part("minute")?, part("second").unwrap_or("00"));
            if let Some(ms) = part("millisecond") {
                out = format!("{out}.{ms}");
            }
            out += part("offset").unwrap_or_default();
        }
        typ.fits(&out).then_some(out)
    }
}

impl Format {
    /// The format of a column. Ok(None): it has none. Err: its keys make no sense.
    fn of(a: &Attrs) -> Result<Option<Self>, ()> {
        let keys = &EXTENSIONS["formats"].column;
        let mine: Vec<&str> = a.keys().filter(|k| *k != "example" && keys.contains_key(*k)).collect();
        if mine.is_empty() {
            return Ok(None);
        }
        let typ = a.get("parse-as").and_then(Simple::named);
        for k in mine {
            let d = &keys[k];
            let alone = d.only_with.as_deref().is_some_and(|o| !a.has(o));
            if !fits_ext("formats", &d.kind, a.get(k).unwrap_or_default()) || alone || !allowed(d.types.as_ref(), typ) {
                return Err(());
            }
        }
        if a.get("type").is_some_and(|t| t != "string") {
            return Err(());
        }
        let Some(typ) = typ else { return Ok(Some(Self::Text)) };
        if typ.is_time() {
            return match a.get("format") {
                None => Ok(Some(Self::Core(typ))),
                Some(f) => Pattern::new(typ, f).map(|p| Some(Self::Time(typ, p))).ok_or(()),
            };
        }
        let mark = |k: &str| a.get(k).or(keys[k].default.as_deref()).and_then(|v| v.chars().next());
        let (decimal, group) = (mark("decimal-mark").unwrap_or('.'), mark("group-mark"));
        if group == Some(decimal) { Err(()) } else { Ok(Some(Self::Number { typ, decimal, group })) }
    }

    /// The text in core notation; None when it cannot be read.
    fn read(&self, s: &str) -> Option<String> {
        match self {
            Self::Text => Some(s.to_owned()),
            Self::Core(typ) => typ.fits(s).then(|| s.to_owned()),
            Self::Time(typ, p) => p.read(*typ, s),
            Self::Number { typ, decimal, group } => {
                let (head, tail) = s.split_once(*decimal).map_or((s, None), |(h, t)| (h, Some(t)));
                let is_group = |c: char| *group == Some(c) || *group == Some(' ') && matches!(c, '\u{a0}' | '\u{202f}');
                if tail.is_some() && typ.typ().is_integer() {
                    return None;
                }
                let mut out = String::with_capacity(s.len());
                let mut chars = head.chars().peekable();
                let mut before = None;
                while let Some(c) = chars.next() {
                    let between = before.is_some_and(|c: char| c.is_ascii_digit()) && chars.peek().is_some_and(char::is_ascii_digit);
                    if is_group(c) && between {
                        before = None;
                        continue;
                    }
                    before = Some(c);
                    out.push(c);
                }
                if *decimal != '.' && (out.contains('.') || tail.is_some_and(|t| t.contains('.'))) {
                    return None; // a point is no mark here
                }
                if let Some(t) = tail {
                    out = format!("{out}.{t}");
                }
                typ.fits(&out).then_some(out)
            }
        }
    }
}

/// A column with what the extensions need to know of it.
struct Col<'a> {
    c: &'a Column,
    typ: Option<Simple>,
    /// False: the column is not in the data, or the data was not read.
    has_values: bool,
    format: Option<Format>,
    separator: Option<&'a str>,
}

impl<'a> Col<'a> {
    fn new(t: &Table, c: &'a Column, format: Option<Format>) -> Self {
        let parsed = format.as_ref().and_then(|_| Simple::named(c.attrs.get("parse-as")?));
        Self {
            c,
            typ: parsed.or_else(|| Simple::of(&c.attrs)),
            has_values: t.read && t.width.is_some() && c.position.is_some(),
            separator: c.attrs.get("separator").filter(|_| format.is_some()),
            format,
        }
    }

    /// The values that are not null; with parse-as the empty ones count as nulls.
    fn values<'t>(&self, t: &'t Table) -> impl Iterator<Item = &'t str> + use<'t> {
        let skip_empty = self.format.is_some() && self.c.attrs.has("parse-as");
        let at = self.c.position.filter(|_| self.has_values);
        at.into_iter().flat_map(move |p| t.records.iter().filter_map(move |r| r[p].as_deref())).filter(move |v| !(skip_empty && v.is_empty()))
    }

    fn split<'v>(&self, v: &'v str) -> Vec<&'v str> {
        self.separator.map_or_else(|| vec![v], |s| v.split(s).collect())
    }

    fn parts<'t>(&self, t: &'t Table) -> impl Iterator<Item = &'t str> {
        self.values(t).flat_map(|v| self.split(v))
    }

    fn read(&self, s: &str) -> Read {
        let Some(typ) = self.typ else { return Read::No };
        match &self.format {
            None => typ.read(s),
            Some(f) => f.read(s).map_or(Read::No, |s| typ.read(&s)),
        }
    }
}

/// Checks and results of the extensions for a file that was read.
pub(crate) fn apply(doc: &mut Doc, names: &[&'static str]) {
    let on = |x: &str| names.contains(&x);
    let mut found = Vec::new();
    let report: &mut Report = &mut |code, line, what| found.push((code, line, what));
    if !doc.tables.is_empty() {
        for l in &doc.ext_lines {
            report(if l.keyword == "link" { "link-unresolved" } else { "agg-misplaced" }, l.line, l.keyword.clone());
        }
    }
    for t in &mut doc.tables {
        if on("links") && !t.partial {
            t.links = links(t, report);
        }
        let mut formats = Vec::new();
        for i in 0..t.columns.len() {
            let c = &t.columns[i];
            let format = if on("formats") { Format::of(&c.attrs) } else { Ok(None) };
            let format = format.unwrap_or_else(|()| {
                report("format-invalid", c.line, c.label());
                None
            });
            t.columns[i].parsed = parsed(t, &Col::new(t, c, format.clone()), report);
            formats.push(format);
        }
        let mut limits = Vec::new();
        let cols: Vec<Col> = t.columns.iter().zip(formats).map(|(c, f)| Col::new(t, c, f)).collect();
        if on("sizes") && !t.partial {
            sizes(t, report);
        }
        if on("constraints") {
            limits = cols.iter().map(|c| constraints(t, c, report)).collect();
        }
        if on("analytics") {
            orders(t, &cols, report);
            if !t.partial {
                t.aggregates = aggregates(t, &cols, report);
            }
        }
        for (c, limits) in t.columns.iter_mut().zip(limits) {
            c.limits = limits;
        }
    }
    for (code, line, what) in found {
        doc.report(code, line, what);
    }
}

fn parsed(t: &Table, c: &Col, report: &mut Report) -> Vec<Option<Parsed>> {
    let (Some(format), Some(p), true) = (&c.format, c.c.position, c.has_values) else { return Vec::new() };
    let skip_empty = c.c.attrs.has("parse-as");
    let mut wrong = None;
    let out = t.records.iter().map(|r| {
        let v = r[p].as_deref().filter(|v| !(skip_empty && v.is_empty()))?;
        let parts: Vec<Option<String>> = c.split(v).into_iter().map(|x| format.read(x)).collect();
        if parts.contains(&None) && wrong.is_none() {
            wrong = Some(v);
        }
        if c.separator.is_some() { Some(Parsed::Parts(parts)) } else { parts.into_iter().next()?.map(Parsed::One) }
    });
    let out = out.collect();
    if let Some(v) = wrong {
        report("format-mismatch", c.c.line, format!("{} has {v:?}", c.c.label()));
    }
    out
}

fn sizes(t: &Table, report: &mut Report) {
    for k in EXTENSIONS["sizes"].table.keys() {
        let Some(v) = t.keys.get(k) else { continue };
        if !fits_ext("sizes", "uint", v) {
            report("size-invalid", t.line, k.clone());
        } else if k == "columns"
            && let Some(w) = t.width.filter(|w| *w != uint(v))
        {
            report("columns-mismatch", t.line, format!("columns={v}, found {w}"));
        }
    }
    for c in &t.columns {
        let Some(v) = c.attrs.get("max-value-length") else { continue };
        if !fits_ext("sizes", "uint", v) {
            report("size-invalid", c.line, c.label());
            continue;
        }
        let Some(p) = c.position.filter(|_| t.read && t.width.is_some()) else { continue };
        let longest = t.records.iter().map(|r| r[p].as_ref().map_or(0, |v| v.chars().count())).max().unwrap_or(0);
        if longest != uint(v) {
            report("max-value-length-mismatch", c.line, format!("{}: the longest value has {longest}", c.label()));
        }
    }
}

/// The value of a constraint that makes sense.
enum Limit {
    Bound(Value),
    Length(usize),
    Pattern(Regex),
}

/// Checks the constraints of a column; the result is those that make sense, as written.
fn constraints(t: &Table, c: &Col, report: &mut Report) -> IndexMap<String, String> {
    let mut good: IndexMap<&str, Limit> = IndexMap::new();
    for (k, d) in &EXTENSIONS["constraints"].column {
        let Some(v) = c.c.attrs.get(k) else { continue };
        let limit = if !fits_ext("constraints", &d.kind, v) || !allowed(d.types.as_ref(), c.typ) {
            None
        } else {
            match d.kind.as_str() {
                "bound" => match c.typ.map(|t| t.read(v)) {
                    Some(Read::Value(v)) => Some(Limit::Bound(v)),
                    _ => None,
                },
                "uint" => Some(Limit::Length(uint(v))),
                _ => whole(v).ok().map(Limit::Pattern),
            }
        };
        let below = match (&limit, d.not_less_than.as_deref().and_then(|o| good.get(o))) {
            (Some(Limit::Bound(v)), Some(Limit::Bound(low))) => v < low,
            (Some(Limit::Length(v)), Some(Limit::Length(low))) => v < low,
            _ => false,
        };
        match limit.filter(|_| !below) {
            Some(x) => {
                good.insert(k, x);
            }
            None => report(d.invalid.as_deref().unwrap_or("constraint-invalid"), c.c.line, format!("{k}, {}", c.c.label())),
        }
    }
    let written = good.keys().filter_map(|k| Some(((*k).to_owned(), c.c.attrs.get(k)?.to_owned()))).collect();
    for (k, limit) in good {
        let keeps = |x: &str| match &limit {
            Limit::Bound(bound) => matches!(c.read(x), Read::Value(v) if if k == "min" { v >= *bound } else { v <= *bound }),
            Limit::Length(n) if k == "len-min" => x.chars().count() >= *n,
            Limit::Length(n) => x.chars().count() <= *n,
            Limit::Pattern(r) => r.is_match(x),
        };
        if let Some(x) = c.parts(t).find(|x| !keeps(x)) {
            report("constraint-violation", c.c.line, format!("{k}, {} has {x:?}", c.c.label()));
        }
    }
    written
}

fn orders(t: &Table, cols: &[Col], report: &mut Report) {
    for c in cols {
        for (k, d) in &EXTENSIONS["analytics"].column {
            let Some(v) = c.c.attrs.get(k) else { continue };
            if !fits_ext("analytics", &d.kind, v) {
                report(d.invalid.as_deref().unwrap_or("analytics-invalid"), c.c.line, format!("{k}={v}"));
                continue;
            }
            if k != "order" || !c.has_values {
                continue;
            }
            let typed = c.typ.is_some_and(|t| t.is_time() || t.typ().is_number());
            let mut last: Option<Value> = None;
            let sorted = c.values(t).all(|x| {
                let next = match if typed { c.read(x) } else { Read::Value(Value::Text(x.to_owned())) } {
                    Read::Nan => return true,
                    Read::No => return false,
                    Read::Value(x) => x,
                };
                let fine = last.as_ref().is_none_or(|l| if v == "desc" { *l >= next } else { *l <= next });
                last = Some(next);
                fine
            });
            if !sorted {
                report("order-mismatch", c.c.line, c.c.label());
            }
        }
    }
}

fn aggregates(t: &Table, cols: &[Col], report: &mut Report) -> IndexMap<String, Vec<String>> {
    let mut lines: IndexMap<&str, &ExtLine> = IndexMap::new();
    for l in &t.ext_lines {
        let Some(name) = l.keyword.strip_prefix("agg-") else { continue };
        if !AGGREGATES.contains_key(name) {
            report("agg-unknown", l.line, l.keyword.clone());
        } else if lines.insert(name, l).is_some() {
            report("agg-duplicate", l.line, l.keyword.clone());
        }
    }
    let at: HashMap<usize, &Col> = cols.iter().filter(|c| c.has_values).filter_map(|c| Some((c.c.position?, c))).collect();
    let mut out = IndexMap::new();
    for (name, l) in lines {
        let d = &AGGREGATES[name];
        let Ok(cells) = split_line(&l.payload, t.delim, t.quote, 0) else {
            report("analytics-invalid", l.line, l.keyword.clone());
            continue;
        };
        let Some(width) = t.width else { continue };
        // the claims in the types of their results
        let claims: Option<Vec<(usize, Read)>> = cells
            .iter()
            .enumerate()
            .filter(|(p, s)| !s.is_empty() || *p >= width)
            .map(|(p, s)| {
                let typ = at.get(&p).and_then(|c| c.typ);
                if p >= width || !allowed(d.types.as_ref(), typ) {
                    return None;
                }
                let result = match d.result.as_str() {
                    "uint" => Simple::named("long"),
                    "number" => Simple::named("double"),
                    _ => typ,
                };
                match result?.read(s) {
                    Read::No => None,
                    Read::Value(Value::Num(Order::Finite(n))) if d.result == "uint" && n.is_negative() => None,
                    v => Some((p, v)),
                }
            })
            .collect();
        let Some(claims) = claims else {
            report("analytics-invalid", l.line, l.keyword.clone());
            continue;
        };
        out.insert(name.to_owned(), cells.iter().map(|c| c.clone().into_owned()).collect());
        if !t.read {
            continue;
        }
        for (p, claim) in claims {
            let typ = at.get(&p).and_then(|c| c.typ).map_or("", |t| t.name());
            if name == "avg" || name == "sum" && matches!(typ, "float" | "double") {
                continue;
            }
            let found = compute(t, name, p, at.get(&p).copied());
            if !matches!((&claim, &found), (Read::Value(a), Some(b)) if a == b) {
                report("agg-mismatch", l.line, format!("{}: not {}", l.keyword, cells[p]));
                break;
            }
        }
    }
    out
}

/// None: there is nothing to compute from, or a value cannot be read.
fn compute(t: &Table, name: &str, p: usize, c: Option<&Col>) -> Option<Value> {
    let some = || t.records.iter().filter_map(|r| r[p].as_deref());
    let count = |n: usize| Some(Value::Num(Order::Finite(Decimal::from(n))));
    match name {
        "count-nonnull" => return count(some().count()),
        "count-null" => return count(t.records.len() - some().count()),
        "count-distinct" => return count(some().collect::<HashSet<_>>().len()),
        _ => {}
    }
    let mut out: Option<Value> = None;
    for s in some() {
        let v = match c?.read(s) {
            Read::No => return None,
            Read::Nan => continue,
            Read::Value(v) => v,
        };
        out = Some(match (name, out, v) {
            (_, None, v) => v,
            ("sum", Some(Value::Num(Order::Finite(a))), Value::Num(Order::Finite(b))) => Value::Num(Order::Finite(a.add(&b))),
            ("min", Some(a), b) => a.min(b),
            (_, Some(a), b) => a.max(b),
        });
    }
    out
}

fn is_url(s: &str) -> bool {
    regex(EXTENSIONS["links"].kinds["link-url"].pattern.as_deref().unwrap_or_default()).is_match(s)
}

/// Keys and URL of a `# link` line, and the number of repeated keys.
pub(crate) fn link_line(payload: &str) -> (Attrs, &str, usize) {
    let keys = &EXTENSIONS["links"].lines["link"].keys;
    leading(payload, |k| keys.contains_key(k), |k| keys.get(k).is_some_and(|d| d.list))
}

fn quote(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { out.push(b as char) } else { out += &format!("%{b:02X}") }
    }
    out
}

fn links(t: &Table, report: &mut Report) -> IndexMap<String, Vec<Option<String>>> {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{|\{([^{}]+)\}").expect("a regular expression"));
    let mut urls: IndexMap<usize, Vec<Option<String>>> = IndexMap::new();
    for c in &t.columns {
        let Some(template) = c.attrs.get("link") else { continue };
        if !fits_ext("links", "url-template", template) {
            report("link-invalid", c.line, template.to_owned());
            continue;
        }
        if !t.read || t.width.is_none() {
            continue;
        }
        let names: Vec<&str> = PLACE.captures_iter(template).filter_map(|m| m.get(1)).map(|m| m.as_str()).collect();
        let places: Option<HashMap<&str, Option<usize>>> = names.iter().map(|n| Some((*n, if *n == "$" { c.position } else { address(t, n)? }))).collect();
        let Some(places) = places else {
            report("link-invalid", c.line, template.to_owned());
            continue;
        };
        let Some(me) = c.position else { continue };
        let only = PLACE.captures(template).filter(|m| m[0].len() == template.len()).and_then(|m| m.get(1)).map(|m| m.as_str());
        let made: Vec<Option<String>> = t
            .records
            .iter()
            .map(|r| {
                let value = |n: &str| places[n].and_then(|p| r[p].as_deref()).filter(|v| !v.is_empty());
                if !names.iter().all(|n| value(n).is_some()) {
                    return None;
                }
                Some(match only {
                    Some(n) => value(n)?.to_owned(),
                    None => PLACE
                        .replace_all(template, |m: &regex::Captures| m.get(1).map_or("{".to_owned(), |n| quote(value(n.as_str()).unwrap_or_default())))
                        .into_owned(),
                })
            })
            .collect();
        if let Some(bad) = made.iter().flatten().find(|u| !is_url(u)) {
            report("link-unsafe", c.line, bad.clone());
        }
        urls.insert(me, made);
    }
    let mut cells: IndexMap<(usize, usize), &str> = IndexMap::new();
    for l in t.ext_lines.iter().filter(|l| l.keyword == "link") {
        let (keys, url, again) = link_line(&l.payload);
        for _ in 0..again {
            report("key-duplicate", l.line, l.payload.clone());
        }
        let (Some(col), true, false, false) = (keys.get("col"), keys.has("row") != keys.has("key"), url.is_empty(), url.contains(' ')) else {
            report("link-invalid", l.line, l.payload.clone());
            continue;
        };
        if !is_url(url) {
            report("link-unsafe", l.line, l.payload.clone());
        }
        if !t.read {
            continue;
        }
        let row = match keys.get("row") {
            Some(r) => index(r, t.records.len()),
            None => t.find(keys.all("key")),
        };
        let (Some(row), Some(p)) = (row, address(t, col).flatten()) else {
            report("link-unresolved", l.line, l.payload.clone());
            continue;
        };
        if cells.insert((p, row), url).is_some() {
            report("link-duplicate", l.line, l.payload.clone());
        }
    }
    for ((p, row), url) in cells {
        urls.entry(p).or_insert_with(|| vec![None; t.records.len()])[row] = Some(url.to_owned());
    }
    urls.into_iter()
        .map(|(p, all)| {
            let described = t.column_at(p).and_then(Column::name);
            let name = described.or_else(|| Some(t.header_cells.as_ref()?[p].as_str())).map_or_else(|| p.to_string(), str::to_owned);
            (name, all.into_iter().map(|u| u.filter(|u| is_url(u))).collect())
        })
        .collect()
}
