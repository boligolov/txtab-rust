//! Types of columns, and the values that fit them.

use std::fmt;

use serde::de::IgnoredAny;
use serde_json::value::RawValue;

use crate::attrs::Attrs;
use crate::vocab::{CORE, TypeDef, regex};

/// `type=` of a column: `decimal(12,2)`, `string(40)[]`.
#[derive(Clone, Copy)]
pub struct Type {
    pub(crate) def: &'static TypeDef,
    /// Characters of a string, bytes of a binary.
    pub length: Option<u64>,
    /// Digits of a decimal in all.
    pub precision: Option<u64>,
    /// Digits of a decimal after the point; 0 when only the precision is written.
    pub scale: Option<u64>,
    /// Digits of the fraction of a second.
    pub fraction: Option<u64>,
    /// `[]`: a JSON array of such values.
    pub array: bool,
}

impl fmt::Debug for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())?;
        let given: Vec<String> = self.def.params.iter().map_while(|p| self.param(p)).map(|n| n.to_string()).collect();
        if !given.is_empty() {
            write!(f, "({})", given.join(","))?;
        }
        f.write_str(if self.array { "[]" } else { "" })
    }
}

impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

impl Eq for Type {}

impl Type {
    /// None when it is not a type of the specification.
    pub fn parse(text: &str) -> Option<Self> {
        if !regex(CORE.kinds["type"].pattern.as_deref()?).is_match(text) {
            return None;
        }
        let (text, array) = text.strip_suffix("[]").map_or((text, false), |t| (t, true));
        let (name, given) = text.strip_suffix(')').and_then(|t| t.split_once('(')).unwrap_or((text, ""));
        let mut t = Self { def: CORE.types.get(name)?, length: None, precision: None, scale: None, fraction: None, array };
        let given: Vec<u64> = given.split(',').filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(u64::MAX)).collect();
        if given.len() > t.def.params.len() {
            return None;
        }
        for (p, v) in t.def.params.iter().zip(&given) {
            *t.slot(p) = Some(*v);
        }
        for (p, v) in t.def.params.iter().zip(&given) {
            let d = &CORE.type_params[p];
            let above = d.not_above.as_deref().and_then(|p| t.param(p)).is_some_and(|top| *v > top);
            if *v < d.min || d.max.is_some_and(|top| *v > top) || above {
                return None;
            }
        }
        if !given.is_empty() {
            for p in &t.def.params[given.len()..] {
                *t.slot(p) = CORE.type_params[p].default;
            }
        }
        Some(t)
    }

    /// The type of a column; None when there is none or it is unknown.
    pub fn of(attrs: &Attrs) -> Option<Self> {
        Self::parse(attrs.get("type")?)
    }

    /// The name without size and `[]`.
    pub fn name(&self) -> &'static str {
        &self.def.name
    }

    pub(crate) fn param(&self, name: &str) -> Option<u64> {
        match name {
            "length" => self.length,
            "precision" => self.precision,
            "scale" => self.scale,
            _ => self.fraction,
        }
    }

    fn slot(&mut self, name: &str) -> &mut Option<u64> {
        match name {
            "length" => &mut self.length,
            "precision" => &mut self.precision,
            "scale" => &mut self.scale,
            _ => &mut self.fraction,
        }
    }

    /// The type of one element of an array.
    pub(crate) fn element(self) -> Self {
        Self { array: false, ..self }
    }

    pub(crate) fn is_integer(&self) -> bool {
        self.def.limits.is_some()
    }

    pub(crate) fn is_number(&self) -> bool {
        self.is_integer() || matches!(self.name(), "decimal" | "float" | "double")
    }

    /// Is the empty text a value?
    pub(crate) fn has_empty(&self) -> bool {
        self.def.empty && !self.array
    }

    /// Does a value that is not null fit the type? `attrs` are those of the column: `unsigned`, `true` and `false` count.
    pub fn fits(&self, attrs: &Attrs, v: &str) -> bool {
        if !self.array {
            return self.fits_one(attrs, v);
        }
        let Some(all) = elements(v) else { return false };
        all.iter().all(|raw| {
            if *raw == "null" || self.name() == "json" {
                return true;
            }
            let text = raw.starts_with('"').then(|| serde_json::from_str::<String>(raw).ok());
            match (text, self.name()) {
                (None, "boolean") => matches!(*raw, "true" | "false"),
                (None, _) => self.is_number() && raw.starts_with(|c: char| c == '-' || c.is_ascii_digit()) && self.fits_one(attrs, raw),
                (Some(None), _) | (Some(_), "boolean") => false,
                (Some(Some(s)), _) if self.is_number() => matches!(&s[..], "NaN" | "Infinity" | "-Infinity") && self.fits_one(attrs, &s),
                (Some(Some(s)), _) => self.fits_one(attrs, &s),
            }
        })
    }

    fn fits_one(&self, attrs: &Attrs, v: &str) -> bool {
        match self.name() {
            "boolean" => return self.is_true(attrs, v) || self.is_false(attrs, v),
            "json" => return serde_json::from_str::<IgnoredAny>(v).is_ok(),
            _ => {}
        }
        if self.def.regex.as_ref().is_some_and(|r| !r.is_match(v)) {
            return false;
        }
        if self.is_integer() {
            return self.integer(attrs.flag("unsigned"), v).is_some();
        }
        if matches!(self.name(), "date" | "datetime" | "datetimetz") && days(v).is_none() {
            return false;
        }
        if let Some(n) = self.length {
            return (if self.name() == "binary" { base64_len(v) } else { v.chars().count() }) as u64 <= n;
        }
        if let (Some(p), Some(s)) = (self.precision, self.scale) {
            let (whole, part) = v.trim_start_matches('-').split_once('.').unwrap_or((v.trim_start_matches('-'), ""));
            return whole.trim_start_matches('0').len() as u64 <= p - s && part.trim_end_matches('0').len() as u64 <= s;
        }
        if let Some(n) = self.fraction {
            let digits = v.split_once('.').map_or("", |(_, f)| f);
            let digits = &digits[..digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len())];
            return digits.trim_end_matches('0').len() as u64 <= n;
        }
        true
    }

    /// An integer in the range of the type.
    pub(crate) fn integer(&self, unsigned: bool, v: &str) -> Option<i128> {
        let (min, max, unsigned_max) = self.def.limits?;
        let (low, high) = if unsigned { (0, unsigned_max) } else { (min, max) };
        let n = v.trim_start_matches('-').trim_start_matches('0');
        if n.len() >= 25 {
            return None;
        }
        v.parse().ok().filter(|n| low <= *n && *n <= high)
    }

    pub(crate) fn is_true(&self, attrs: &Attrs, v: &str) -> bool {
        tokens(attrs, "true", &self.def.yes).iter().any(|x| x == v)
    }

    pub(crate) fn is_false(&self, attrs: &Attrs, v: &str) -> bool {
        tokens(attrs, "false", &self.def.no).iter().any(|x| x == v)
    }
}

/// The tokens of a boolean column: its own, or those of the type.
pub(crate) fn tokens<'a>(attrs: &'a Attrs, key: &str, default: &'a [String]) -> &'a [String] {
    if attrs.has(key) { attrs.all(key) } else { default }
}

/// Elements of a JSON array, each as it is written: 1.50 stays 1.50. None when it is not one.
pub(crate) fn elements(v: &str) -> Option<Vec<&str>> {
    let all: Vec<&RawValue> = serde_json::from_str(v).ok()?;
    Some(all.into_iter().map(RawValue::get).collect())
}

fn base64_len(v: &str) -> usize {
    v.len() / 4 * 3 - v.bytes().rev().take_while(|b| *b == b'=').count()
}

pub(crate) fn base64(v: &str) -> Option<Vec<u8>> {
    if !CORE.types["binary"].regex.as_ref()?.is_match(v) {
        return None;
    }
    let mut out = Vec::with_capacity(v.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for b in v.bytes().take_while(|b| *b != b'=') {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        bits = bits << 6 | u32::from(six);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// Days since 1970-01-01 of a text that starts with a date; None when there is no such day.
pub(crate) fn days(v: &str) -> Option<i64> {
    let part = |a: usize, b: usize| v.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let last = match m {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if y < 1 || d < 1 || d > last {
        return None;
    }
    // counted in years that start in March, in eras of 400 years
    let y = if m <= 2 { y - 1 } else { y };
    let year = y.rem_euclid(400);
    let day = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(y.div_euclid(400) * 146_097 + year * 365 + year / 4 - year / 100 + day - 719_468)
}

/// Year, month and day of a number of days since 1970-01-01.
pub(crate) fn date_of(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let (era, day) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let in_year = day - (365 * year + year / 4 - year / 100);
    let m = (5 * in_year + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    (era * 400 + year + i64::from(month <= 2), month, in_year - (153 * m + 2) / 5 + 1)
}

/// Seconds since 1970-01-01T00:00 and the digits of the fraction of a `datetime` or `datetimetz` that fits its type.
pub(crate) fn seconds(v: &str) -> Option<(i64, &str)> {
    let clock = v.get(11..)?;
    let end = clock.find(['Z', '+', '-']).unwrap_or(clock.len());
    let (time, zone) = clock.split_at(end);
    let (time, fraction) = time.split_once('.').unwrap_or((time, ""));
    let count = |s: &str| s.split(':').zip([3600, 60, 1]).map(|(x, n)| x.parse::<i64>().map(|x| x * n).ok()).sum::<Option<i64>>();
    let offset = match zone.as_bytes().first() {
        Some(b'+') => count(&zone[1..])?,
        Some(b'-') => -count(&zone[1..])?,
        _ => 0,
    };
    Some((days(v)? * 86_400 + count(time)? - offset, fraction))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_back() {
        for (text, n) in [("1970-01-01", 0), ("2000-02-29", 11016), ("1969-12-31", -1), ("0001-01-01", -719_162), ("9999-12-31", 2_932_896)] {
            assert_eq!(days(text), Some(n));
            let (y, m, d) = date_of(n);
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), text);
        }
        assert_eq!(days("2026-02-29"), None);
        assert_eq!(days("0000-01-01"), None);
    }

    #[test]
    fn offsets() {
        assert_eq!(seconds("1970-01-01T03:00:00.5+03:00"), Some((0, "5")));
        assert_eq!(seconds("1969-12-31T23:30-00:30"), Some((0, "")));
    }

    #[test]
    fn base64_of_any_length() {
        assert_eq!(base64("AP8Q"), Some(vec![0, 255, 16]));
        assert_eq!(base64("AP8="), Some(vec![0, 255]));
        assert_eq!(base64("AA=="), Some(vec![0]));
        assert_eq!(base64("A"), None);
        assert_eq!((base64_len("AP8="), base64_len("AA=="), base64_len("")), (2, 1, 0));
    }

    #[test]
    fn types() {
        assert_eq!(Type::parse("decimal(12)").map(|t| t.scale), Some(Some(0)));
        assert!(Type::parse("decimal(2,3)").is_none() && Type::parse("int(3)").is_none() && Type::parse("time(10)").is_none());
        assert_eq!(Type::parse("string(4)[]").unwrap().to_string(), "string(4)[]");
        let fits = |t: &str, v: &str| Type::parse(t).unwrap().fits(&Attrs::new(), v);
        assert!(fits("int[]", "[1, null]") && !fits("int[]", "[1.0]") && !fits("int[]", "[\"1\"]") && !fits("int[]", "1"));
        assert!(fits("double[]", "[\"NaN\", 1e5]") && fits("json[]", "[{\"a\": 1.50}]") && !fits("string[]", "[1]"));
        assert!(fits("long", "-9223372036854775808") && !fits("long", "9223372036854775808"));
    }
}
