//! Runs the program as a user does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// A directory of its own for a test, gone at its end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("txtab-cli-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) -> String {
        std::fs::write(self.at(name), text).unwrap();
        name.to_owned()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at(name)).unwrap()
    }

    fn names(&self) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    /// Exit code, stdout, stderr of the program in this directory.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let done = Command::new(env!("CARGO_BIN_EXE_txtab")).args(args).current_dir(&self.0).output().unwrap();
        (done.status.code().unwrap(), String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
    }

    /// Runs what has to succeed.
    fn ok(&self, args: &[&str]) -> (String, String) {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?}\n{out}{err}");
        (out, err)
    }

    /// Runs what has to fail with a text in its message.
    fn fails(&self, args: &[&str], with: &str) {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 1, "{args:?}\n{out}{err}");
        assert!(format!("{out}{err}").contains(with), "{with:?} is not in\n{out}{err}");
    }

    fn sql(&self, db: &str, sql: &str) {
        rusqlite::Connection::open(self.at(db)).unwrap().execute_batch(sql).unwrap();
    }

    fn rows(&self, db: &str, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let c = rusqlite::Connection::open(self.at(db)).unwrap();
        let mut s = c.prepare(sql).unwrap();
        let width = s.column_count();
        s.query_map([], |r| (0..width).map(|i| r.get(i)).collect()).unwrap().collect::<Result<_, _>>().unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MAIN: &str = "# texttables=1
# table name=orders reference=orders.csv delim=comma encoding=windows-1251 rows=1
# column name=id type=long
# column name=client type=string
";

fn orders() -> Dir {
    let d = Dir::new();
    d.write("shop.txtab", MAIN);
    d.write("orders.csv", b"id,client\n1,\xc0\xed\xed\xe0\n");
    d
}

#[test]
fn verify() {
    let d = orders();
    assert!(d.ok(&["verify", "shop.txtab"]).0.contains("ok: orders (1 records)"));
    d.write("shop.txtab", MAIN.replace("rows=1", "rows=2"));
    d.fails(&["verify", "shop.txtab"], ":2: FAIL rows-mismatch: rows= is not the number of records: rows=2, records 1");
    assert_eq!(d.run(&["verify", "orders.csv"]).0, 2);
    assert_eq!(d.run(&["verify", "absent.txtab"]).0, 2);
}

#[test]
fn sums() {
    let d = orders();
    let known = [("md5", "md5sum", 32), ("sha1", "sha1sum", 40), ("sha256", "sha256sum", 64), ("sha512", "sha512sum", 128)];
    for (algorithm, tool, digits) in known {
        let file = format!("shop.txtab.{algorithm}");
        d.ok(&["sum", "shop.txtab", "-a", algorithm]);
        assert_eq!(d.read(&file).split_whitespace().next().unwrap().len(), digits);
        assert!(d.ok(&["verify", "shop.txtab"]).0.contains(&format!("{file} matches")));
        // the usual program reads it too
        if let Ok(o) = Command::new(tool).args(["-c", &file]).current_dir(&d.0).output() {
            assert!(o.status.success(), "{tool}");
        }
    }
    d.write("orders.csv", b"id,client\n1,\xc8\xed\xed\xe0\n");
    d.fails(&["verify", "shop.txtab"], "FAIL orders.csv: the checksum differs (shop.txtab.md5)");
}

#[test]
fn sums_default_and_several() {
    let d = orders();
    d.ok(&["sum", "shop.txtab"]);
    assert_eq!(d.names(), ["orders.csv", "shop.txtab", "shop.txtab.sha256"]);
    d.ok(&["sum", "shop.txtab", "-a", "md5", "-a", "sha1"]);
    assert_eq!(d.names(), ["orders.csv", "shop.txtab", "shop.txtab.md5", "shop.txtab.sha1", "shop.txtab.sha256"]);
}

#[test]
fn sums_of_other_programs() {
    let d = orders();
    d.ok(&["sum", "shop.txtab"]);
    let ours = d.read("shop.txtab.sha256");
    let hashes: Vec<String> = ours.lines().map(|l| l.split(' ').next().unwrap().to_uppercase()).collect();
    d.write("shop.txtab.sha256", format!("{} *shop.txtab\r\n{} *orders.csv\r\n", hashes[0], hashes[1]));
    d.ok(&["verify", "shop.txtab"]);
    d.write("shop.txtab.sha256", format!("{}  shop.txtab\n{}  ../secret\nhello\n", hashes[0], "0".repeat(64)));
    for with in ["../secret: outside the directory", "line 3: not a sha256 hash", "orders.csv: has no checksum"] {
        d.fails(&["verify", "shop.txtab"], with);
    }
}

#[test]
fn sum_without_a_file_it_needs() {
    let d = orders();
    std::fs::remove_file(d.at("orders.csv")).unwrap();
    d.fails(&["sum", "shop.txtab"], "orders.csv");
    assert_eq!(d.names(), ["shop.txtab"]);
}

#[test]
fn doc() {
    let d = Dir::new();
    d.write(
        "shop.txtab",
        "# texttables=1
# meta-as-of 2026-11-01
# table name=orders primary-key=id description=\"A <b>bold</b> | text\"
# column name=id type=long
# column name=status type=byte unit=@id enum=1|2
# value col=status 1 New
# note key=5 col=status author=ann Ask *her*
id;status;`x|y`
5;1;
",
    );
    let (out, _) = d.ok(&["doc", "shop.txtab"]);
    assert!(out.starts_with("# shop\n\n- As of: 2026-11-01\n"), "{out}");
    for with in [
        r"A \<b\>bold\</b\> \| text",
        "| `status` | `byte` | see `id` | one of `1`, `2` |",
        "| `1` | New |",
        r"| `` `x\|y` `` |",
        r"- `id` = `5`, `status`: Ask \*her\* (ann)",
    ] {
        assert!(out.contains(with), "{with}\n{out}");
    }
}

#[test]
fn ddl_and_peek() {
    let d = orders();
    let sql = "create table \"orders\" (\n  \"id\" bigint,\n  \"client\" text\n);\n";
    assert_eq!(d.ok(&["ddl", "postgres", "shop.txtab"]).0, sql);
    d.ok(&["ddl", "postgres", "shop.txtab", "-o", "shop.sql"]);
    assert_eq!(d.read("shop.sql"), sql);
    d.fails(&["ddl", "nothing", "shop.txtab"], "nothing");
    assert_eq!(d.ok(&["peek", "shop.txtab"]).0, MAIN);
    assert_eq!(d.run(&["peek", "orders.csv"]).0, 2);
}

const SHOP: &str = r#"
create table clients (id integer primary key, "First name" varchar(20) not null, vip boolean default 0, note text default 'it''s; #1');
create table orders (id integer primary key autoincrement, client integer references clients on delete cascade, amount decimal(10,2), placed datetime default current_timestamp,
  file blob, rate real, line text, odd date, unique (client, amount), check (amount > 0));
create index by_client on orders (client);
create index part on orders (client) where amount > 5;
create view v as select 1;
insert into clients values (1, 'Анна', 1, null), (2, '', 0, ''), (3, '\N', null, 'a' || char(10) || 'b\n;"q"');
insert into orders values (1, 1, 5.5, '2026-01-02 03:04:05', x'00ff', 0.1, null, '2026-01-01'), (2, 2, 7, null, null, 1e300, '', 'yesterday'), (9, null, null, null, x'', null, '# x', null);
"#;

fn shop() -> Dir {
    let d = Dir::new();
    d.sql("shop.db", SHOP);
    d
}

fn text(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| (*v != "-").then(|| (*v).to_owned())).collect()
}

#[test]
fn there_and_back() {
    for file in ["shop.txtab", "shop.txtab.zip"] {
        let d = shop();
        let (out, err) = d.ok(&["dump", "sqlite:shop.db", "-o", file]);
        assert!(out.contains("2 tables, 6 records"));
        for x in ["CHECK", "view", "index of another kind", "orders.odd: a value is no date (\"yesterday\")"] {
            assert!(err.contains(x), "{x}\n{err}");
        }
        assert!(d.ok(&["verify", file]).0.contains("sha256 matches"));
        let doc = txtab::load(d.at(file)).unwrap();
        assert_eq!(doc.warnings().count(), 0);
        let t = doc.table("orders").unwrap();
        assert_eq!((&t.unique[..], &t.index[..]), (&[vec!["client".to_owned(), "amount".to_owned()]][..], &[vec!["client".to_owned()]][..]));
        let k = &t.foreign_keys[0];
        assert_eq!((&k.table[..], &k.target[..], k.on_delete.as_deref()), ("clients", &["id".to_owned()][..], Some("cascade")));
        assert_eq!(t.records[0], text(&["1", "1", "5.5", "2026-01-02T03:04:05", "AP8=", "0.1", "-", "2026-01-01"]));
        let notes: Vec<_> = doc.table("clients").unwrap().records.iter().map(|r| r[3].clone()).collect();
        assert_eq!(notes, text(&["-", "", "a\nb\\n;\"q\""]));

        d.ok(&["restore", file, "sqlite:new.db"]);
        for table in ["clients", "orders"] {
            let all = format!("select * from {table} order by 1");
            assert_eq!(d.rows("new.db", &all), d.rows("shop.db", &all));
        }
        d.fails(&["restore", file, "sqlite:new.db"], "already exists"); // never on top of tables that are there
        assert_eq!(d.rows("new.db", "select * from orders").len(), 3);
    }
}

#[test]
fn dump_again_is_the_same() {
    let d = shop();
    d.ok(&["dump", "sqlite:shop.db", "-o", "a.txtab"]);
    d.ok(&["restore", "a.txtab", "sqlite:new.db"]);
    d.ok(&["dump", "sqlite:new.db", "-o", "b.txtab"]);
    let lines = |f| d.read(f).lines().filter(|s| !s.starts_with("# meta-")).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(lines("a.txtab"), lines("b.txtab"));
}

#[test]
fn choices() {
    let d = shop();
    d.ok(&["dump", "sqlite:shop.db", "-o", "x.txtab", "-t", "orders", "--no-data", "-a", "md5"]);
    let doc = txtab::load(d.at("x.txtab")).unwrap();
    assert_eq!(doc.tables.len(), 1);
    assert!(doc.tables[0].name.as_deref() == Some("orders") && doc.tables[0].records.is_empty() && doc.tables[0].foreign_keys.is_empty());
    d.fails(&["dump", "sqlite:shop.db", "-o", "x.txtab"], "--force");
    d.fails(&["dump", "sqlite:shop.db", "-o", "y.txtab", "-t", "nothing"], "no table nothing");
    d.fails(&["dump", "sqlite:absent.db", "-o", "y.txtab"], "no file absent.db");
    d.fails(&["dump", "oracle:x", "-o", "y.txtab"], "the address has to start with");
    d.fails(&["dump", "sqlite:shop.db", "-o", "y.txtab", "--schema", "x"], "PostgreSQL");
    assert_eq!(d.names(), ["shop.db", "x.txtab", "x.txtab.md5"]);
}

#[test]
fn restore_checks_first() {
    let d = shop();
    d.ok(&["dump", "sqlite:shop.db", "-o", "shop.txtab"]);
    d.write("shop.txtab", d.read("shop.txtab").replace("Анна", "Инна"));
    d.fails(&["restore", "shop.txtab", "sqlite:new.db"], "the checksum differs");
    assert!(!d.at("new.db").exists());
    d.ok(&["restore", "shop.txtab", "sqlite:new.db", "--force"]);
    assert_eq!(d.rows("new.db", "select * from clients order by 1")[0][1], "Инна".to_owned().into());
}

#[test]
fn sql_of_the_file_needs_a_word() {
    let d = Dir::new();
    d.write("a.txtab", "# texttables=1\n# sql-post-data sqlite create view v as select 'a;b' as x, a from t\n# table name=t\n# column name=a type=int\na\n1\n");
    d.fails(&["restore", "a.txtab", "sqlite:new.db"], "create view v");
    assert!(!d.at("new.db").exists());
    d.ok(&["restore", "a.txtab", "sqlite:new.db", "--run-sql"]);
    assert_eq!(d.rows("new.db", "select * from v"), [["a;b".to_owned().into(), 1.into()]]);
}

#[test]
fn failure_leaves_nothing() {
    let d = Dir::new();
    d.write(
        "a.txtab",
        "# texttables=1\n# table name=a primary-key=id\n# column name=id type=int\nid\n1\n# table name=b\n# column name=a type=int references=a\na\n5\n",
    );
    d.fails(&["restore", "a.txtab", "sqlite:new.db"], "refer to nothing");
    assert_eq!(d.rows("new.db", "select count(*) from sqlite_master"), [[0.into()]]);
}

#[test]
fn ddl_with_data() {
    let d = Dir::new();
    d.write("a.txtab", "# texttables=1\n# table name=t\n# column name=a type=boolean true=Y false=N\n# column name=b type=string null=\"\"\na;b\nY;it's\nN;\n");
    d.sql("a.db", &d.ok(&["ddl", "sqlite", "a.txtab", "--data"]).0);
    assert_eq!(d.rows("a.db", "select * from t"), [[1.into(), "it's".to_owned().into()], [0.into(), rusqlite::types::Value::Null]]);
}

#[test]
fn mixed_values_are_refused() {
    let d = Dir::new();
    d.sql("a.db", "create table t (a text, b blob); insert into t values (x'01', 'text'), (x'02', null);");
    d.ok(&["dump", "sqlite:a.db", "-o", "a.txtab"]);
    let doc = txtab::load(d.at("a.txtab")).unwrap();
    assert_eq!(doc.tables[0].records, [text(&["AQ==", "text"]), text(&["Ag==", "-"])]);
    d.sql("a.db", "insert into t values ('text', null)");
    d.fails(&["dump", "sqlite:a.db", "-o", "b.txtab"], "t.a has both");
    assert!(!d.at("b.txtab").exists());
}

#[test]
fn describe() {
    let d = Dir::new();
    d.write("Orders 2026.csv", b"Order ID;\xd1\xf3\xec\xec\xe0;zip;when;ok;note\n1;1.50;00123;2026-01-02;true;\"a;\nb\"\n2;NA;12345;;false;\n");
    d.fails(&["describe", "Orders 2026.csv"], "encoding");
    d.ok(&["describe", "Orders 2026.csv", "--encoding", "windows-1251"]);
    let expected = "# texttables=1
# table name=Orders_2026 reference=\"Orders 2026.csv\" delim=semicolon encoding=windows-1251 rows=2
# column name=Order_ID title=\"Order ID\" type=int
# column name=column_1 title=Сумма type=decimal null=NA
# column name=zip type=string
# column name=when type=date
# column name=ok type=boolean
# column name=note type=string
";
    assert_eq!(d.read("Orders 2026.txtab"), expected);
    assert_eq!(d.ok(&["describe", "Orders 2026.csv", "--encoding", "windows-1251", "-o", "-"]).0, expected);
    d.ok(&["verify", "Orders 2026.txtab"]);
    d.fails(&["describe", "Orders 2026.csv", "--encoding", "windows-1251"], "--force"); // it is there already
    std::fs::create_dir(d.at("other")).unwrap();
    d.fails(&["describe", "Orders 2026.csv", "--encoding", "windows-1251", "-o", "other/a.txtab"], "directory");
}

#[test]
fn a_password_is_not_shown() {
    let d = Dir::new();
    for address in [
        "postgres://ann:secret@127.0.0.1:1/shop",
        "mysql://ann:secret@127.0.0.1:1/shop",
        "mariadb://ann:secret@127.0.0.1:1/",
        "postgres://ann:secret@127.0.0.1:x/shop",
    ] {
        let (code, out, err) = d.run(&["dump", address, "-o", "a.txtab"]);
        assert!(code == 1 && !format!("{out}{err}").contains("secret"), "{out}{err}");
    }
    assert!(Path::new(&d.0).read_dir().unwrap().next().is_none());
}

#[test]
fn names_actions_and_checks_come_back() {
    let d = Dir::new();
    d.sql(
        "a.db",
        "create table \"Order Items\" (\"Item No\" integer primary key, n integer check (n between 1 and 5), s varchar(9) check (length(s) >= 2 and s in ('ab', 'abc')),
           up integer references \"Order Items\" on delete set null on update cascade, day date check (day >= '2026-01-01'), odd int check (odd % 2 = 1));
         insert into \"Order Items\" values (1, 5, 'ab', null, 'later', 3), (2, 1, null, 1, null, 1);",
    );
    let (_, err) = d.ok(&["dump", "sqlite:a.db", "-o", "a.txtab"]);
    assert!(err.contains("CHECK (2)"), "{err}"); // odd, and the one of a day that is no date
    let doc = txtab::load(d.at("a.txtab")).unwrap();
    assert!(doc.verified(), "{:?}", doc.diagnostics);
    let t = doc.table("Order_Items").unwrap();
    assert_eq!((t.keys.get("sql-name"), t.foreign_keys[0].on_update.as_deref()), (Some("Order Items"), Some("cascade")));
    let get = |c: &str, k: &str| t.column(c).unwrap().attrs.get(k).map(str::to_owned);
    let all = [("Item_No", "sql-name"), ("n", "min"), ("n", "max"), ("s", "len-min"), ("s", "enum"), ("day", "min")].map(|(c, k)| get(c, k));
    assert_eq!(all, ["Item No", "1", "5", "2", "ab|abc"].map(|x| Some(x.to_owned())).into_iter().chain([None]).collect::<Vec<_>>()[..]);

    d.ok(&["restore", "a.txtab", "sqlite:b.db"]);
    let of = "select * from \"Order Items\" order by \"Item No\"";
    assert_eq!(d.rows("b.db", of), d.rows("a.db", of));
    let b = rusqlite::Connection::open(d.at("b.db")).unwrap();
    assert!(b.execute("update \"Order Items\" set n = 6", []).is_err());
}

#[test]
fn schemas() {
    let d = Dir::new();
    d.write(
        "a.txtab",
        "# texttables=1\n# table name=a schema=x sql-name=t\n# column name=i type=int\ni\n1\n\n# table name=b schema=y sql-name=t\n# column name=i type=int\ni\n2\n",
    );
    d.fails(&["ddl", "postgres", "a.txtab"], "ask for schemas");
    let (sql, _) = d.ok(&["ddl", "postgres", "a.txtab", "--schemas", "--data"]);
    for x in ["create schema if not exists \"x\";", "create table \"y\".\"t\" (", "insert into \"y\".\"t\" (\"i\") values\n(2);"] {
        assert!(sql.contains(x), "{x}\n{sql}");
    }
}
