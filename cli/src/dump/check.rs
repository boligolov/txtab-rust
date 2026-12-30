//! The condition of a CHECK → constraints of the format, when they say the same: bounds, lengths and lists of values,
//! joined with AND. Anything else is not read, and the whole CHECK is left out.

use super::Column;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// A name without quotes, or a word of SQL.
    Word(String),
    Quoted(String),
    Text(String),
    Number(String),
    Sign(&'static str),
    Other,
}

use Token::{Number, Quoted, Sign, Text, Word};

const SIGNS: [&str; 14] = [">=", "<=", "::", "<>", "!=", ">", "<", "=", "(", ")", "[", "]", ",", "-"];

/// None: a text without an end, or with a backslash, which not every database reads the same way.
pub fn tokens(sql: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut rest = sql.trim_start();
    while let Some(first) = rest.chars().next() {
        let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        let length;
        if let Some(comment) = rest.strip_prefix("--") {
            length = comment.find('\n').map_or(rest.len(), |i| i + 2);
        } else if rest.starts_with("/*") {
            length = rest.find("*/")? + 2;
        } else if matches!(first, '\'' | '"' | '`') {
            let mut end = 1;
            loop {
                end += rest[end..].find(first)? + 1;
                if !rest[end..].starts_with(first) {
                    break;
                }
                end += 1;
            }
            let text = rest[1..end - 1].replace(&first.to_string().repeat(2), &first.to_string());
            if first == '\'' && text.contains('\\') {
                return None;
            }
            out.push(if first == '\'' { Text(text) } else { Quoted(text) });
            length = end;
        } else if first.is_ascii_digit() {
            length = rest.find(|c: char| !word(c) && c != '.').unwrap_or(rest.len());
            out.push(Number(rest[..length].to_owned()));
        } else if word(first) {
            length = rest.find(|c: char| !word(c)).unwrap_or(rest.len());
            out.push(Word(rest[..length].to_owned()));
        } else if let Some(s) = SIGNS.into_iter().find(|s| rest.starts_with(s)) {
            length = s.len();
            out.push(Sign(s));
        } else {
            length = first.len_utf8();
            out.push(Token::Other);
        }
        rest = rest[length..].trim_start();
    }
    Some(out)
}

/// The conditions of every CHECK of a CREATE TABLE.
pub fn of_table(sql: &str) -> Option<Vec<Vec<Token>>> {
    let all = tokens(sql)?;
    let mut out = Vec::new();
    for (i, t) in all.iter().enumerate() {
        if !is_word(t, "check") || all.get(i + 1) != Some(&Sign("(")) {
            continue;
        }
        let mut depth = 0;
        let end = all[i + 1..].iter().position(|t| {
            depth += i32::from(*t == Sign("(")) - i32::from(*t == Sign(")"));
            depth == 0
        })?;
        out.push(all[i + 1..=i + 1 + end].to_vec());
    }
    Some(out)
}

fn is_word(t: &Token, word: &str) -> bool {
    matches!(t, Word(w) if w.eq_ignore_ascii_case(word))
}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Column(String),
    /// The number of characters in a column.
    Length(String),
    Text(String),
    Number(String),
}

#[derive(Debug, Clone, PartialEq)]
struct Atom {
    left: Expr,
    sign: &'static str,
    /// Several with `in`.
    right: Vec<Expr>,
}

struct Reader<'t> {
    all: &'t [Token],
    at: usize,
    /// The functions that count characters; `length` counts bytes in MySQL.
    length: &'static [&'static str],
}

impl Reader<'_> {
    fn sign(&mut self, s: &'static str) -> Option<()> {
        (self.all.get(self.at) == Some(&Sign(s))).then(|| self.at += 1)
    }

    fn word(&mut self, w: &str) -> Option<()> {
        is_word(self.all.get(self.at)?, w).then(|| self.at += 1)
    }

    /// Reads, or stays where it was.
    fn attempt<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let at = self.at;
        let found = read(self);
        if found.is_none() {
            self.at = at;
        }
        found
    }

    fn condition(&mut self, out: &mut Vec<Atom>) -> Option<()> {
        loop {
            if let Some(found) = self.attempt(Self::comparison) {
                out.extend(found);
            } else {
                self.sign("(")?;
                self.condition(out)?;
                self.sign(")")?;
            }
            if self.word("and").is_none() {
                return Some(());
            }
        }
    }

    fn comparison(&mut self) -> Option<Vec<Atom>> {
        let left = self.expr()?;
        if self.word("between").is_some() {
            let low = self.expr()?;
            self.word("and")?;
            let high = self.expr()?;
            return Some(vec![Atom { left: left.clone(), sign: ">=", right: vec![low] }, Atom { left, sign: "<=", right: vec![high] }]);
        }
        if self.word("in").is_some() {
            self.sign("(")?;
            let right = self.list(")")?;
            return Some(vec![Atom { left, sign: "in", right }]);
        }
        let sign = [">=", "<=", ">", "<", "="].into_iter().find(|s| self.sign(s).is_some())?;
        if sign == "=" && self.word("any").is_some() {
            self.sign("(")?;
            let right = self.array()?;
            self.sign(")")?;
            return Some(vec![Atom { left, sign: "in", right }]);
        }
        Some(vec![Atom { left, sign, right: vec![self.expr()?] }])
    }

    fn list(&mut self, end: &'static str) -> Option<Vec<Expr>> {
        let mut out = vec![self.expr()?];
        while self.sign(",").is_some() {
            out.push(self.expr()?);
        }
        self.sign(end)?;
        Some(out)
    }

    /// `ARRAY['a'::text, 'b'::text]`, also in parentheses and with a type.
    fn array(&mut self) -> Option<Vec<Expr>> {
        let out = if self.sign("(").is_some() {
            let out = self.array()?;
            self.sign(")")?;
            out
        } else {
            self.word("array")?;
            self.sign("[")?;
            self.list("]")?
        };
        while self.sign("::").is_some() {
            let typ = self.typ()?;
            self.sign("[")?;
            self.sign("]")?;
            if !is_text(&typ) {
                return None;
            }
        }
        Some(out)
    }

    fn expr(&mut self) -> Option<Expr> {
        let mut e = self.simple()?;
        while self.sign("::").is_some() {
            let typ = self.typ()?;
            e = match e {
                Expr::Column(_) if is_text(&typ) => e,
                Expr::Text(_) if is_text(&typ) || typ == "date" || typ.starts_with("timestamp") && typ.ends_with("without time zone") => e,
                // a negative number is '-1'::integer
                Expr::Text(n) | Expr::Number(n) if is_whole(&n) && matches!(&typ[..], "integer" | "bigint" | "smallint") => Expr::Number(n),
                Expr::Text(n) | Expr::Number(n) if is_number(&n) && matches!(&typ[..], "numeric" | "double precision") => Expr::Number(n),
                _ => return None,
            };
        }
        Some(e)
    }

    fn simple(&mut self) -> Option<Expr> {
        if self.sign("(").is_some() {
            let e = self.expr()?;
            self.sign(")")?;
            return Some(e);
        }
        if self.sign("-").is_some() {
            let Number(n) = self.next()? else { return None };
            return is_number(&n).then(|| Expr::Number(format!("-{n}")));
        }
        match self.next()? {
            Number(n) => is_number(&n).then_some(Expr::Number(n)),
            Text(s) => Some(Expr::Text(s)),
            Quoted(n) => Some(Expr::Column(n)),
            Word(w) if self.all.get(self.at) == Some(&Sign("(")) => {
                if !self.length.iter().any(|f| w.eq_ignore_ascii_case(f)) {
                    return None;
                }
                match self.simple()? {
                    Expr::Column(n) => Some(Expr::Length(n)),
                    _ => None,
                }
            }
            // _utf8mb4'x', DATE'2026-01-02'
            Word(w) if matches!(self.all.get(self.at), Some(Text(_))) && (w.starts_with('_') || w.eq_ignore_ascii_case("date")) => self.simple(),
            Word(w) if !["and", "or", "not", "null", "true", "false", "case"].contains(&&w.to_lowercase()[..]) => Some(Expr::Column(w)),
            _ => None,
        }
    }

    fn next(&mut self) -> Option<Token> {
        self.at += 1;
        self.all.get(self.at - 1).cloned()
    }

    /// The name of a type. One with a size changes values, but for the text of any length.
    fn typ(&mut self) -> Option<String> {
        let mut words = Vec::new();
        while let Some(Word(w)) = self.all.get(self.at)
            && !["and", "between", "in"].contains(&&w.to_lowercase()[..])
        {
            words.push(w.to_lowercase());
            self.at += 1;
        }
        (!words.is_empty()).then(|| words.join(" "))
    }
}

fn is_text(typ: &str) -> bool {
    matches!(typ, "text" | "character varying" | "bpchar")
}

fn is_whole(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_number(s: &str) -> bool {
    match s.split_once('.') {
        Some((whole, fraction)) => is_whole(whole) && !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()),
        None => is_whole(s),
    }
}

/// A date, or a date and a time, as the format writes them.
fn moment(s: &str, typ: &str) -> Option<String> {
    let shape = |s: &str, of: &str| s.len() == of.len() && s.bytes().zip(of.bytes()).all(|(b, o)| if o == b'0' { b.is_ascii_digit() } else { b == o });
    if typ == "date" {
        return shape(s, "0000-00-00").then(|| s.to_owned());
    }
    let s = s.replacen(' ', "T", 1);
    shape(&s, "0000-00-00T00:00:00").then_some(s)
}

/// Adds what a condition says to the columns it is about. false: it cannot be said, and nothing was added.
pub fn apply(dialect: &str, columns: &mut [Column], condition: &[Token]) -> bool {
    said(dialect, columns, condition).is_some_and(|all| {
        for (i, key, v) in all {
            columns[i].attrs.set(key, v);
        }
        true
    })
}

fn said(dialect: &str, columns: &[Column], condition: &[Token]) -> Option<Vec<(usize, &'static str, String)>> {
    let length: &[&str] = match dialect {
        "sqlite" => &["length"],
        "postgres" => &["length", "char_length", "character_length"],
        _ => &["char_length", "character_length"],
    };
    let (mut r, mut atoms) = (Reader { all: condition, at: 0, length }, Vec::new());
    r.condition(&mut atoms)?;
    if r.at != condition.len() {
        return None;
    }
    let mut out: Vec<(usize, &'static str, String)> = Vec::new();
    for Atom { left, sign, right } in atoms {
        let (Expr::Column(name) | Expr::Length(name)) = &left else { return None };
        let same = |c: &Column| if dialect == "postgres" { c.name == *name } else { c.name.eq_ignore_ascii_case(name) };
        let i = columns.iter().position(same)?;
        let c = &columns[i];
        let whole = matches!(c.typ(), "byte" | "short" | "int" | "long");
        let mut add = |key: &'static str, v: String| {
            let new = !c.attrs.has(key) && !out.iter().any(|(j, k, _)| (*j, *k) == (i, key));
            new.then(|| out.push((i, key, v)))
        };
        // `>` is the next number up
        let next = |n: &str| match sign {
            ">" => n.parse::<i64>().ok()?.checked_add(1).map(|n| n.to_string()),
            "<" => n.parse::<i64>().ok()?.checked_sub(1).map(|n| n.to_string()),
            _ => Some(n.to_owned()),
        };
        if matches!(left, Expr::Length(_)) {
            let [Expr::Number(n)] = &right[..] else { return None };
            let n = next(n).filter(|n| is_whole(n) && !n.starts_with('-') && c.base() == "string" && !c.typ().ends_with(']'))?;
            if sign == "in" {
                return None;
            }
            if sign != "<" && sign != "<=" {
                add("len-min", n.clone())?;
            }
            if sign != ">" && sign != ">=" {
                add("len-max", n)?;
            }
        } else if matches!(sign, "in" | "=") {
            let one = |e: Expr| match e {
                Expr::Text(s) if c.base() == "string" && !c.typ().ends_with(']') && c.exact => {
                    Some(s).filter(|s| !s.is_empty() && !s.contains(['|', '\r', '\n']))
                }
                Expr::Number(n) if whole && is_whole(&n) => Some(n),
                _ => None,
            };
            add("enum", right.into_iter().map(one).collect::<Option<Vec<_>>>()?.join("|"))?;
        } else {
            let bound = match right.into_iter().next()? {
                Expr::Number(n) if whole && is_whole(&n) => next(&n)?,
                Expr::Number(n) if (c.base() == "decimal" && !c.typ().ends_with(']') || c.typ() == "double") && sign.ends_with('=') => n,
                Expr::Text(s) if (c.typ() == "date" || c.base() == "datetime" && !c.typ().ends_with(']')) && sign.ends_with('=') => moment(&s, c.base())?,
                _ => return None,
            };
            add(if sign.starts_with('>') { "min" } else { "max" }, bound)?;
        }
    }
    // NaN is above every number in PostgreSQL, and breaks a bound in the format
    let has = |i: usize, key: &str| out.iter().any(|(j, k, _)| *j == i && *k == key);
    let nan = |i: usize| dialect == "postgres" && columns[i].typ() == "double" && has(i, "min") && !has(i, "max");
    (!out.iter().any(|(i, ..)| nan(*i))).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(dialect: &str, condition: &str) -> Option<String> {
        let mut columns: Vec<Column> =
            [("n", "int"), ("d", "decimal(9,2)"), ("s", "string(9)"), ("day", "date"), ("x", "double"), ("at", "datetime"), ("ci", "string"), ("all", "int[]")]
                .map(|(n, t)| Column::new(n, "", t))
                .into();
        columns[6].exact = false;
        let before = columns.iter().map(|c| c.attrs.clone()).collect::<Vec<_>>();
        if !apply(dialect, &mut columns, &tokens(condition)?) {
            assert!(columns.iter().map(|c| &c.attrs).eq(&before));
            return None;
        }
        let keys = ["min", "max", "len-min", "len-max", "enum"];
        let all = columns.iter().flat_map(|c| keys.iter().filter_map(|k| Some(format!("{} {k}={}", c.name, c.attrs.get(k)?))));
        Some(all.collect::<Vec<_>>().join("; "))
    }

    #[test]
    fn what_can_be_said() {
        for (dialect, condition, expected) in [
            ("postgres", "((n >= 1) AND (n <= 5))", "n min=1; n max=5"),
            ("postgres", "(n > '-3'::integer)", "n min=-2"),
            ("postgres", "((d >= (0)::numeric) AND (d <= 99.5))", "d min=0; d max=99.5"),
            ("postgres", "((s)::text = ANY ((ARRAY['a'::character varying, 'it''s'::character varying])::text[]))", "s enum=a|it's"),
            ("postgres", "(((s)::text = 'a'::text) AND (char_length((s)::text) >= 1))", "s len-min=1; s enum=a"),
            ("postgres", "(day >= '2026-01-02'::date)", "day min=2026-01-02"),
            ("postgres", "(at >= '2026-01-02 00:00:00'::timestamp without time zone)", "at min=2026-01-02T00:00:00"),
            ("postgres", "((x >= (0)::double precision) AND (x <= (1)::double precision))", "x min=0; x max=1"),
            ("mysql", "((`s` in (_utf8mb4'a',_utf8mb4'b')) and (char_length(`s`) <= 5))", "s len-max=5; s enum=a|b"),
            ("mysql", "(`n` between 1 and 5)", "n min=1; n max=5"),
            ("mysql", "(`day` >= DATE'2026-01-02')", "day min=2026-01-02"),
            ("sqlite", "(length(\"s\") = 3 and N < 0)", "n max=-1; s len-min=3; s len-max=3"),
        ] {
            assert_eq!(read(dialect, condition).as_deref(), Some(expected), "{dialect} {condition}");
        }
    }

    #[test]
    fn what_cannot() {
        for (dialect, condition) in [
            ("postgres", "((n >= 1) OR (n <= 5))"),
            ("postgres", "(n >= 1) NOT VALID"),
            ("postgres", "((n)::numeric >= 0.5)"),
            ("postgres", "(d > (0)::numeric)"),
            ("postgres", "(d >= (1.55)::numeric(3,1))"),
            ("postgres", "(x >= (0)::double precision)"),
            ("postgres", "(n >= d)"),
            ("postgres", "(N >= 1)"),
            ("postgres", "((n >= 1) AND (n >= 2))"),
            ("postgres", "((n >= 1) AND (lower(s) = s))"),
            ("postgres", "((s)::text = 'a|b'::text)"),
            ("postgres", "(n <> 1)"),
            ("postgres", "(\"all\" = 1)"),
            ("mysql", "(length(`s`) <= 5)"),
            ("mysql", "(`ci` = _utf8mb4'a')"),
            ("sqlite", "(s >= 'a')"),
            ("sqlite", "(s = 'a\\b')"),
            ("sqlite", "(n + 1 >= 1)"),
        ] {
            assert_eq!(read(dialect, condition), None, "{dialect} {condition}");
        }
    }

    #[test]
    fn of_a_table() {
        let all = of_table("create table t (a int check (a > (1)), -- check (no)\n b text default 'check (x)', constraint c check (b in ('(')))").unwrap();
        assert_eq!(all, [tokens("(a > (1))").unwrap(), tokens("(b in ('('))").unwrap()]);
    }
}
