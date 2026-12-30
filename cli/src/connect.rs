//! Databases by their address: `sqlite:shop.db`, `postgres://user@host/shop`, `mysql://user@host/shop`, `mariadb://…`
//!
//! A password that is not in the address is taken as the database's own programs take it: `PGPASSWORD` and `~/.pgpass`,
//! `MYSQL_PWD`.

use std::path::{Path, PathBuf};

use mysql::prelude::Queryable;
use postgres::SimpleQueryMessage;
use rusqlite::OpenFlags;

use crate::error::{Fail, Result, fail};

/// Records read from the server at a time.
const PART: usize = 5000;

/// Values of a record as text; None is null.
pub type Texts = Vec<Option<String>>;

pub enum Connection {
    Sqlite(rusqlite::Connection),
    Postgres(Box<postgres::Client>),
    MySql(Box<mysql::Conn>),
}

/// The few things that are needed from a connection. Statements run as they are; nothing is committed by itself.
pub struct Database {
    pub dialect: &'static str,
    /// Its name, without the address.
    pub title: String,
    pub connection: Connection,
}

impl Database {
    /// Runs a statement, or a script of several.
    pub fn execute(&mut self, sql: &str) -> Result<()> {
        match &mut self.connection {
            Connection::Sqlite(c) => c.execute_batch(sql)?,
            Connection::Postgres(c) => c.batch_execute(sql)?,
            Connection::MySql(c) => {
                let mut result = c.query_iter(sql)?;
                // an error of a later statement comes with its result
                while let Some(set) = result.iter() {
                    for row in set {
                        row?;
                    }
                }
            }
        }
        Ok(())
    }

    /// All the records of a query. SQLite: only numbers and texts.
    pub fn query(&mut self, sql: &str) -> Result<Vec<Texts>> {
        let mut out = Vec::new();
        match &mut self.connection {
            Connection::Postgres(c) => {
                for m in c.simple_query(sql)? {
                    if let SimpleQueryMessage::Row(r) = m {
                        out.push((0..r.len()).map(|i| r.get(i).map(str::to_owned)).collect());
                    }
                }
            }
            _ => self.stream::<Fail>(sql, |r| {
                out.push(r.iter().map(|v| v.map(str::to_owned)).collect());
                Ok(())
            })?,
        }
        Ok(out)
    }

    /// The first value of a query.
    pub fn one(&mut self, sql: &str) -> Result<Option<String>> {
        Ok(self.query(sql)?.into_iter().next().and_then(|r| r.into_iter().next().flatten()))
    }

    /// Records one by one, without loading them all. PostgreSQL: in a transaction.
    pub fn stream<E: From<Fail>>(&mut self, sql: &str, mut each: impl FnMut(&[Option<&str>]) -> std::result::Result<(), E>) -> std::result::Result<(), E> {
        match &mut self.connection {
            Connection::Sqlite(c) => {
                let mut s = c.prepare(sql).map_err(Fail::from)?;
                let width = s.column_count();
                let mut rows = s.query([]).map_err(Fail::from)?;
                while let Some(r) = rows.next().map_err(Fail::from)? {
                    let texts: Result<Vec<_>> = (0..width).map(|i| lite_text(r.get_ref(i)?)).collect();
                    each(&texts?.iter().map(Option::as_deref).collect::<Vec<_>>())?;
                }
            }
            Connection::Postgres(c) => {
                c.batch_execute(&format!("declare txtab no scroll cursor for {sql}")).map_err(Fail::from)?;
                let done = fetch(c, &mut each);
                // after an error of the server the transaction is over, and the cursor with it
                let closed = c.batch_execute("close txtab").map_err(Fail::from);
                done?;
                closed?;
            }
            Connection::MySql(c) => {
                let mut result = c.query_iter(sql).map_err(Fail::from)?;
                for row in &mut result {
                    let row = row.map_err(Fail::from)?;
                    let texts: Result<Vec<_>> = (0..row.len()).map(|i| row.as_ref(i).map_or(Ok(None), my_text)).collect();
                    each(&texts?.iter().map(Option::as_deref).collect::<Vec<_>>())?;
                }
            }
        }
        Ok(())
    }

    pub fn begin(&mut self) -> Result<()> {
        self.execute(if matches!(self.connection, Connection::MySql(_)) { "start transaction" } else { "begin" })
    }

    pub fn commit(&mut self) -> Result<()> {
        self.execute("commit")
    }

    pub fn rollback(&mut self) -> Result<()> {
        self.execute("rollback")
    }
}

fn fetch<E: From<Fail>>(c: &mut postgres::Client, each: &mut impl FnMut(&[Option<&str>]) -> std::result::Result<(), E>) -> std::result::Result<(), E> {
    loop {
        let mut count = 0;
        for m in c.simple_query(&format!("fetch {PART} from txtab")).map_err(Fail::from)? {
            if let SimpleQueryMessage::Row(r) = m {
                count += 1;
                each(&(0..r.len()).map(|i| r.get(i)).collect::<Vec<_>>())?;
            }
        }
        if count < PART {
            return Ok(());
        }
    }
}

fn lite_text(v: rusqlite::types::ValueRef) -> Result<Option<String>> {
    use rusqlite::types::ValueRef::{Blob, Integer, Null, Real, Text};
    Ok(Some(match v {
        Null => return Ok(None),
        Integer(i) => i.to_string(),
        Real(f) => f.to_string(),
        Text(t) | Blob(t) => utf8(t)?.to_owned(),
    }))
}

fn my_text(v: &mysql::Value) -> Result<Option<String>> {
    Ok(match v {
        mysql::Value::NULL => None,
        mysql::Value::Bytes(b) => Some(utf8(b)?.to_owned()),
        mysql::Value::Int(i) => Some(i.to_string()),
        mysql::Value::UInt(i) => Some(i.to_string()),
        other => return fail(format!("not a text: {other:?}")),
    })
}

pub fn utf8(b: &[u8]) -> Result<&str> {
    std::str::from_utf8(b).map_err(|_| Fail(format!("a text that is not UTF-8: {:?}", String::from_utf8_lossy(&b[..b.len().min(40)]))))
}

/// How the connection is protected, as the databases' own programs name it.
#[derive(Clone, Copy, PartialEq)]
enum Tls {
    /// Encrypted if the server can; the server is not checked.
    Prefer,
    Disable,
    /// Encrypted; the server is not checked.
    Require,
    /// Encrypted, and the certificate has to be a trusted one.
    Ca,
    /// Also the name of the server has to be the one in it.
    Full,
}

/// Takes `sslmode=` (PostgreSQL) or `ssl-mode=` (MySQL) out of an address.
fn tls_of(address: &str) -> Result<(String, Tls)> {
    let Some((base, query)) = address.split_once('?') else { return Ok((address.to_owned(), Tls::Prefer)) };
    let (mut rest, mut tls) = (Vec::new(), Tls::Prefer);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("sslmode" | "ssl-mode", v)) => {
                tls = match &v.to_lowercase().replace('_', "-")[..] {
                    "disable" | "disabled" => Tls::Disable,
                    "prefer" | "preferred" => Tls::Prefer,
                    "require" | "required" => Tls::Require,
                    "verify-ca" => Tls::Ca,
                    "verify-full" | "verify-identity" => Tls::Full,
                    _ => return fail(format!("{v} is no mode of a connection: disable, prefer, require, verify-ca, verify-full")),
                }
            }
            _ => rest.push(pair),
        }
    }
    Ok((if rest.is_empty() { base.to_owned() } else { format!("{base}?{}", rest.join("&")) }, tls))
}

/// Opens a database. `write`: to make tables in it; a SQLite file that is not there is made. Else SQLite opens it for
/// reading only.
pub fn connect(address: &str, write: bool) -> Result<Database> {
    let Some((kind, rest)) = address.split_once(':') else { return fail(ADDRESS) };
    match &kind.to_lowercase()[..] {
        "sqlite" => sqlite(rest.strip_prefix("//").unwrap_or(rest), write),
        "postgres" | "postgresql" => postgres(&format!("postgres:{rest}")),
        "mysql" => my_sql("mysql", &format!("mysql:{rest}")),
        "mariadb" => my_sql("mariadb", &format!("mysql:{rest}")),
        "duckdb" => fail("txtab has no driver for DuckDB; its own program runs the SQL: txtab ddl duckdb FILE --data | duckdb shop.duckdb"),
        _ => fail(ADDRESS),
    }
}

const ADDRESS: &str = "the address has to start with sqlite:, postgres://, mysql:// or mariadb://";

fn sqlite(path: &str, write: bool) -> Result<Database> {
    if path.is_empty() || !write && !Path::new(path).is_file() {
        return fail(format!("no file {path}"));
    }
    let flags = if write { OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let c = rusqlite::Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // records may refer to records of a later table; a restore checks them all at its end
    c.execute_batch("pragma foreign_keys = off")?;
    Ok(Database { dialect: "sqlite", title: crate::sums::base(Path::new(path)), connection: Connection::Sqlite(c) })
}

fn postgres(address: &str) -> Result<Database> {
    let (address, tls) = tls_of(address)?;
    let mut config: postgres::Config = address.parse().map_err(|e: postgres::Error| Fail::from(e))?;
    config.ssl_mode(match tls {
        Tls::Disable => postgres::config::SslMode::Disable,
        Tls::Prefer => postgres::config::SslMode::Prefer,
        _ => postgres::config::SslMode::Require,
    });
    config.application_name("txtab");
    if config.get_password().is_none()
        && let Some(p) = std::env::var("PGPASSWORD").ok().filter(|p| !p.is_empty()).or_else(|| from_pgpass(&config))
    {
        config.password(p);
    }
    let connector = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(!matches!(tls, Tls::Ca | Tls::Full))
        .danger_accept_invalid_hostnames(tls != Tls::Full)
        .build()?;
    let c = config.connect(postgres_native_tls::MakeTlsConnector::new(connector))?;
    let mut db = Database { dialect: "postgres", title: String::new(), connection: Connection::Postgres(Box::new(c)) };
    db.title = db.one("select current_database()")?.unwrap_or_default();
    Ok(db)
}

fn my_sql(dialect: &'static str, address: &str) -> Result<Database> {
    let (address, tls) = tls_of(address)?;
    let opts = mysql::Opts::from_url(&address).map_err(|e| Fail(e.to_string()))?;
    let Some(title) = opts.get_db_name().filter(|n| !n.is_empty()).map(str::to_owned) else {
        return fail(format!("the address has to name a database: {dialect}://user@host/shop"));
    };
    let pass = opts.get_pass().map(str::to_owned).or_else(|| std::env::var("MYSQL_PWD").ok());
    let builder = mysql::OptsBuilder::from_opts(opts).pass(pass);
    let ssl =
        mysql::SslOpts::default().with_danger_accept_invalid_certs(!matches!(tls, Tls::Ca | Tls::Full)).with_danger_skip_domain_validation(tls != Tls::Full);
    let c = match tls {
        Tls::Disable => mysql::Conn::new(builder),
        _ => match mysql::Conn::new(builder.clone().ssl_opts(ssl)) {
            Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported)) if tls == Tls::Prefer => mysql::Conn::new(builder),
            c => c,
        },
    };
    Ok(Database { dialect, title, connection: Connection::MySql(Box::new(c?)) })
}

/// The password from the file that PostgreSQL's own programs read.
fn from_pgpass(config: &postgres::Config) -> Option<String> {
    let path = std::env::var_os("PGPASSFILE").map(PathBuf::from).or_else(|| {
        if cfg!(windows) {
            std::env::var_os("APPDATA").map(|d| Path::new(&d).join("postgresql").join("pgpass.conf"))
        } else {
            std::env::var_os("HOME").map(|d| Path::new(&d).join(".pgpass"))
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(&path).ok()?.permissions().mode() & 0o077 != 0 {
            eprintln!("note: {} was not read: others may read it too", path.display());
            return None;
        }
    }
    let host = match config.get_hosts().first() {
        Some(postgres::config::Host::Tcp(h)) => h.clone(),
        _ => "localhost".to_owned(),
    };
    let port = config.get_ports().first().copied().unwrap_or(5432).to_string();
    let user = config.get_user()?;
    let wanted = [&host[..], &port, config.get_dbname().unwrap_or(user), user];
    pgpass(&std::fs::read_to_string(path).ok()?, &wanted)
}

/// The fifth field of the first line whose first four are `wanted` or `*`.
fn pgpass(text: &str, wanted: &[&str; 4]) -> Option<String> {
    text.lines().filter(|l| !l.starts_with('#')).find_map(|line| {
        let (mut fields, mut chars) = (vec![String::new()], line.chars());
        while let Some(c) = chars.next() {
            match c {
                '\\' => fields.last_mut()?.extend(chars.next()),
                ':' if fields.len() < 5 => fields.push(String::new()),
                c => fields.last_mut()?.push(c),
            }
        }
        let fits = fields.len() == 5 && fields.iter().zip(wanted).all(|(f, w)| f == "*" || f == w);
        fits.then(|| fields.pop())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_from_the_file() {
        let text = "# a comment\nother:5432:*:ann:no\nlocalhost:*:shop:ann:a\\:b:c\\\\\n*:*:*:*:last\n";
        assert_eq!(pgpass(text, &["localhost", "5432", "shop", "ann"]).as_deref(), Some("a:b:c\\"));
        assert_eq!(pgpass(text, &["localhost", "5432", "shop", "bob"]).as_deref(), Some("last"));
        assert_eq!(pgpass("a:1:b:c\n", &["a", "1", "b", "c"]), None);
    }

    #[test]
    fn modes() {
        let (a, t) = tls_of("postgres://h/d?sslmode=verify-full&connect_timeout=5").unwrap();
        assert!(a == "postgres://h/d?connect_timeout=5" && t == Tls::Full);
        assert!(tls_of("mysql://h/d?ssl-mode=VERIFY_IDENTITY").unwrap() == ("mysql://h/d".to_owned(), Tls::Full));
        assert!(tls_of("mysql://h/d?ssl-mode=none").is_err());
    }
}
