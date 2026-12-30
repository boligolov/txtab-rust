//! One error for everything: a line that tells the user what is wrong.

use std::fmt;

use txtab::WriteError;
use txtab::ddl::DdlError;

#[derive(Debug)]
pub struct Fail(pub String);

pub type Result<T> = std::result::Result<T, Fail>;

pub fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(Fail(why.into()))
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fail {}

impl From<&str> for Fail {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

macro_rules! from {
    ($($error:ty),*) => {$(
        impl From<$error> for Fail {
            fn from(e: $error) -> Self {
                Self(one_line(&e.to_string()))
            }
        }
    )*};
}
from!(std::io::Error, WriteError, DdlError, rusqlite::Error, native_tls::Error);

impl From<mysql::Error> for Fail {
    fn from(e: mysql::Error) -> Self {
        Self(one_line(&match e {
            mysql::Error::MySqlError(e) => format!("{} ({})", e.message, e.code),
            mysql::Error::IoError(e) => e.to_string(),
            mysql::Error::TlsError(e) => e.to_string(),
            mysql::Error::DriverError(e) => e.to_string(),
            e => e.to_string(),
        }))
    }
}

impl From<postgres::Error> for Fail {
    fn from(e: postgres::Error) -> Self {
        let text = match e.as_db_error() {
            Some(d) => format!("{}{}", d.message(), d.detail().map(|x| format!(" ({x})")).unwrap_or_default()),
            None => match std::error::Error::source(&e) {
                Some(s) => format!("{e}: {s}"),
                None => e.to_string(),
            },
        };
        Self(one_line(&text))
    }
}

/// An error of a query while a file is written.
impl From<Fail> for WriteError {
    fn from(e: Fail) -> Self {
        Self::Rows(Box::new(e))
    }
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
