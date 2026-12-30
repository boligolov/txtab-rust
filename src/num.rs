//! Exact decimal numbers of any length, to compare and to add.

use std::cmp::Ordering;

/// A number in core notation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Num {
    NegInfinity,
    Finite(Decimal),
    Infinity,
    Nan,
}

/// 0.d₁d₂d₃… × 10^exponent; zero has no digits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Decimal {
    negative: bool,
    /// 0 to 9 each, without zeros at either end.
    digits: Vec<u8>,
    exponent: i64,
}

impl Decimal {
    fn new(negative: bool, digits: Vec<u8>, exponent: i64) -> Self {
        let Some(first) = digits.iter().position(|d| *d != 0) else { return Self::default() };
        let last = digits.iter().rposition(|d| *d != 0).unwrap_or(first);
        Self { negative, digits: digits[first..=last].to_vec(), exponent: exponent.saturating_sub(first as i64) }
    }

    /// The digits of `self` on a scale where the first one has the weight 10^(top - 1).
    fn aligned(&self, top: i64, len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        let from = (top - self.exponent) as usize;
        out[from..from + self.digits.len()].copy_from_slice(&self.digits);
        out
    }

    /// Only for numbers without an exponent: with one the sum may have more digits than there is memory.
    pub fn add(&self, other: &Self) -> Self {
        if self.digits.is_empty() {
            return other.clone();
        }
        if other.digits.is_empty() {
            return self.clone();
        }
        let top = self.exponent.max(other.exponent) + 1; // room for a carry
        let low = (self.exponent - self.digits.len() as i64).min(other.exponent - other.digits.len() as i64);
        let len = (top - low) as usize;
        let (mut a, mut b) = (self.aligned(top, len), other.aligned(top, len));
        if self.negative == other.negative {
            let mut carry = 0;
            for (x, y) in a.iter_mut().zip(&b).rev() {
                let n = *x + y + carry;
                (*x, carry) = (n % 10, n / 10);
            }
            return Self::new(self.negative, a, top);
        }
        let mut negative = self.negative;
        if a < b {
            std::mem::swap(&mut a, &mut b);
            negative = other.negative;
        }
        let mut borrow = 0;
        for (x, y) in a.iter_mut().zip(&b).rev() {
            let n = *x + 10 - y - borrow;
            (*x, borrow) = (n % 10, u8::from(n < 10));
        }
        Self::new(negative, a, top)
    }

    pub fn is_negative(&self) -> bool {
        self.negative
    }
}

impl From<usize> for Decimal {
    fn from(n: usize) -> Self {
        let digits: Vec<u8> = n.to_string().bytes().map(|b| b - b'0').collect();
        let exponent = digits.len() as i64;
        Self::new(false, digits, exponent)
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        let sign = |d: &Self| {
            if d.digits.is_empty() {
                0
            } else if d.negative {
                -1
            } else {
                1
            }
        };
        sign(self).cmp(&sign(other)).then_with(|| {
            let size = self.exponent.cmp(&other.exponent).then_with(|| self.digits.cmp(&other.digits));
            if self.negative { size.reverse() } else { size }
        })
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Num {
    /// A text that fits the pattern of a numeric type.
    pub fn parse(s: &str) -> Self {
        match s {
            "NaN" => return Self::Nan,
            "Infinity" => return Self::Infinity,
            "-Infinity" => return Self::NegInfinity,
            _ => {}
        }
        let (negative, s) = s.strip_prefix('-').map_or((false, s), |s| (true, s));
        let (s, exponent) = s.split_once(['e', 'E']).unwrap_or((s, "0"));
        let huge = if exponent.starts_with('-') { i64::MIN / 4 } else { i64::MAX / 4 };
        let exponent = exponent.parse::<i64>().ok().filter(|e| e.abs() < i64::MAX / 4).unwrap_or(huge);
        let (whole, part) = s.split_once('.').unwrap_or((s, ""));
        let digits = whole.bytes().chain(part.bytes()).map(|b| b - b'0').collect();
        Self::Finite(Decimal::new(negative, digits, exponent + whole.len() as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        match Num::parse(s) {
            Num::Finite(d) => d,
            _ => panic!("{s}"),
        }
    }

    #[test]
    fn order() {
        let sorted = ["-1e3", "-999.9", "-1", "-0.5", "0", "0.0001", "0.05", "0.5", "1", "1.01", "9", "10", "1e2", "101", "1e99999999999999999999"];
        for w in sorted.windows(2) {
            assert!(d(w[0]) < d(w[1]), "{w:?}");
        }
        assert_eq!(d("1.50"), d("0015e-1"));
        assert_eq!(d("-0"), d("0.00"));
    }

    #[test]
    fn sums() {
        for (a, b, sum) in [
            ("0.1", "0.2", "0.3"),
            ("999", "1", "1000"),
            ("-5", "3.25", "-1.75"),
            ("5", "-3.25", "1.75"),
            ("1.5", "-1.5", "0"),
            ("-1", "-9.99", "-10.99"),
            ("100000000000000000000000000000000000000", "0.00000000000000000001", "100000000000000000000000000000000000000.00000000000000000001"),
        ] {
            assert_eq!(d(a).add(&d(b)), d(sum), "{a} + {b}");
            assert_eq!(d(b).add(&d(a)), d(sum), "{b} + {a}");
        }
        assert_eq!(Decimal::from(1200), d("1200"));
    }
}
