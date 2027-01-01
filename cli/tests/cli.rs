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
fn dump_without_the_time() {
    let d = shop();
    d.ok(&["dump", "sqlite:shop.db", "-o", "a.txtab"]);
    assert!(d.read("a.txtab").contains("# meta-exported "));
    d.ok(&["dump", "sqlite:shop.db", "-o", "a.txtab", "--no-time", "--force"]);
    let first = d.read("a.txtab");
    assert!(first.contains("# meta-source sqlite") && !first.contains("meta-exported"), "{first}");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    d.ok(&["dump", "sqlite:shop.db", "-o", "a.txtab", "--no-time", "--force"]);
    assert_eq!(d.read("a.txtab"), first);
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
fn ddl_for_sql_server_has_batches() {
    let d = Dir::new();
    d.write("a.txtab", "# texttables=1\n# table name=t\n# column name=a type=int\n# index columns=a\na\n1\n");
    for args in [&["ddl", "mssql", "a.txtab", "--data"][..], &["ddl", "mssql-2022", "a.txtab"]] {
        let sql = d.ok(args).0;
        assert!(sql.ends_with(";\nGO\n") && sql.matches(";\n").count() == sql.matches(";\nGO\n").count(), "{sql}");
    }
    assert!(d.ok(&["ddl", "mssql", "a.txtab", "--data"]).0.contains("values\n(1);\nGO\n"));
    assert!(!d.ok(&["ddl", "postgres", "a.txtab", "--data"]).0.contains("GO"));
}

#[test]
fn ddl_for_oracle_tells_of_empty_texts() {
    let d = Dir::new();
    d.write(
        "a.txtab",
        "# texttables=1\n# table name=t primary-key=k\n# column name=k type=string(5)\n# column name=a type=string(5) required=1\n# column name=b type=string(5) required=1\n# column name=c type=string(5)\n# column name=n type=int required=1\nk;a;b;c;n\nx;;y;;1\n",
    );
    let notes = d.ok(&["ddl", "oracle", "a.txtab", "--data"]).1;
    assert!(notes.contains("t: a: no nulls allowed, but it has empty texts"), "{notes}");
    assert_eq!(notes.matches("no nulls allowed").count(), 1, "{notes}");
    let notes = d.ok(&["ddl", "oracle-23", "a.txtab"]).1;
    assert_eq!(notes.matches("no nulls allowed").count(), 3, "{notes}");
    assert!(!d.ok(&["ddl", "postgres", "a.txtab"]).1.contains("no nulls allowed"));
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
        "create table \"Order Items\" (\"Item No\" integer primary key, n int check (n between 1 and 5), s varchar(9) check (length(s) >= 2 and s in ('ab', 'abc')),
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

#[test]
fn describe_several() {
    let d = Dir::new();
    std::fs::create_dir(d.at("in")).unwrap();
    for (name, text) in [("in/a.csv", "x,y\n1,b\n"), ("in/b.tsv", "x\ty\n1\tb\n"), ("in/c.csv", "x,x\n1,2\n"), ("in/d.txt", "no")] {
        d.write(name, text);
    }
    // a pattern, which the program reads itself, and a bad file among the good ones
    d.fails(&["describe", "in/*.csv"], "two columns have the same header");
    assert!(d.at("in/a.txtab").exists() && !d.at("in/c.txtab").exists());
    d.fails(&["describe", "in/z*.csv"], "no such files");
    std::fs::remove_file(d.at("in/c.csv")).unwrap();
    d.ok(&["describe", "in", "-o", "in/all.txtab"]);
    let all = d.read("in/all.txtab");
    assert!(all.contains("name=a reference=a.csv") && all.contains("name=b reference=b.tsv") && all.matches("texttables=1").count() == 1, "{all}");
    d.ok(&["verify", "in/all.txtab"]);
    d.fails(&["describe", "in/a.csv", "-o", "in/a.txtab.zip"], "txtab pack");
    assert!(!d.at("in/a.txtab.zip").exists());
}

#[test]
fn pack_and_extract() {
    let d = Dir::new();
    let clients = "id,Name,note\n1,Анна,\"a\nb\"\n2,\"B, \"\"C\"\"\",\n3,,x\n";
    d.write("clients.csv", clients);
    d.write("orders.csv", "id,client,when\n1,2,2026-01-02\n2,,\n");
    // a description that was made better by hand is used
    d.write("orders.txtab", "# texttables=1\n# meta-source crm\n# table name=sales reference=orders.csv delim=comma primary-key=id\n# column name=id type=long\n# column name=client type=int references=clients.id\n# column name=when type=date description=Day\n");
    for file in ["all.txtab", "all.txtab.zip"] {
        let out = d.ok(&["pack", "*.csv", "-o", file]).0;
        assert!(out.contains("2 tables, 5 records") && out.contains(&format!("{file}.sha256")), "{out}");
        d.ok(&["verify", file]);
        let doc = txtab::load(d.at(file)).unwrap();
        assert_eq!(doc.table("clients").unwrap().records[0], text(&["1", "Анна", "a\nb"]));
        let sales = doc.table("sales").unwrap();
        assert_eq!((sales.column("when").unwrap().attrs.get("description"), &sales.meta["source"][..]), (Some("Day"), "crm"));
        assert!(sales.reference.is_none() && sales.primary_key == ["id"] && sales.foreign_keys.len() == 1);
        d.ok(&["extract", file, "-o", "out", "--force"]);
        assert_eq!(d.read("out/clients.csv"), clients);
        assert_eq!(d.read("out/sales.csv"), "id,client,when\n1,2,2026-01-02\n2,,\n");
    }
    d.fails(&["pack", "clients.csv", "-o", "all.txtab"], "--force");
    d.fails(&["extract", "all.txtab", "-o", "out"], "--force");
    d.ok(&["extract", "all.txtab", "-t", "sales", "--delim", "tab"]);
    assert_eq!(d.read("all/sales.tsv"), "id\tclient\twhen\n1\t2\t2026-01-02\n2\t\t\n");
    assert!(!d.at("all/clients.tsv").exists());
    d.fails(&["extract", "all.txtab", "-t", "absent"], "no table absent");
    // files of both kinds into one
    d.write("more.csv", "a\n1\n");
    d.ok(&["pack", "all.txtab.zip", "more.csv", "-o", "two.txtab"]);
    assert_eq!(txtab::load(d.at("two.txtab")).unwrap().tables.len(), 3);
    d.fails(&["pack", "orders.csv", "-o", "alone.txtab"], "references-unresolved");
    d.fails(&["pack", "all.txtab", "orders.csv", "-o", "three.txtab"], "a table sales in another file too");
}

/// A CSV file without a description and one with it, which has a checksum file.
fn to_pack() -> Dir {
    let d = Dir::new();
    d.write("a.csv", "id,name\n1,Ann\n");
    d.write("b.csv", "id,a\n1,1\n");
    d.write("b.txtab", "# texttables=1\n# table name=b reference=b.csv delim=comma primary-key=id\n# column name=id type=int\n");
    d.ok(&["sum", "b.txtab"]);
    d.write("other.txt", "x");
    d
}

#[test]
fn pack_deletes_the_sources_when_asked() {
    let d = to_pack();
    let out = d.ok(&["pack", "*.csv", "-o", "all.txtab.zip", "--no-sum"]).0;
    assert!(!out.contains("deleted"), "{out}");
    assert_eq!(d.names(), ["a.csv", "all.txtab.zip", "b.csv", "b.txtab", "b.txtab.sha256", "other.txt"]);
    let out = d.ok(&["pack", "*.csv", "-o", "all.txtab.zip", "--force", "--delete-sources"]).0;
    assert_eq!(out.matches("deleted ").count(), 4, "{out}");
    assert_eq!(d.names(), ["all.txtab.zip", "all.txtab.zip.sha256", "other.txt"]);
    d.ok(&["extract", "all.txtab.zip", "-o", "out"]);
    assert_eq!((d.read("out/a.csv"), d.read("out/b.csv")), ("id,name\n1,Ann\n".to_owned(), "id,a\n1,1\n".to_owned()));
    // an archive is a source too, and what it refers to is inside it
    d.ok(&["pack", "all.txtab.zip", "-o", "one.txtab", "--delete-sources"]);
    assert_eq!(d.names(), ["one.txtab", "one.txtab.sha256", "other.txt", "out"]);
}

#[test]
fn pack_does_not_delete_the_new_file() {
    let d = to_pack();
    d.ok(&["pack", "b.txtab", "-o", "b.txtab", "--force", "--delete-sources"]);
    assert_eq!(d.names(), ["a.csv", "b.txtab", "b.txtab.sha256", "other.txt"]);
    d.ok(&["verify", "b.txtab"]);
    let path = d.at("b.txtab");
    d.ok(&["pack", path.to_str().unwrap(), "-o", "./b.txtab", "--force", "--delete-sources"]);
    assert_eq!(txtab::load(path).unwrap().tables[0].records.len(), 1);
}

#[test]
fn pack_keeps_the_sources_when_something_is_wrong() {
    let keeps = |d: &Dir, args: &[&str], why: &str| {
        let before = d.names();
        d.fails(&[&["pack"], args, &["--delete-sources", "--no-sum"]].concat(), why);
        let now = d.names();
        assert!(before.iter().all(|n| now.contains(n)), "{before:?} {now:?}");
    };
    let d = to_pack();
    // what is not in the new file would be lost
    d.write("s.sql", "create view v as select 1");
    d.write("s.txtab", "# texttables=1\n# table name=s\n# sql-post-data sqlite reference=s.sql\nid\n1\n");
    let args = ["s.txtab", "-o", "s_all.txtab"];
    assert!(d.ok(&["pack", "s.txtab", "-o", "script.txtab"]).1.contains("not in the file"));
    keeps(&d, &args, "the sources were not deleted: not all of them is in the new file");
    // a key to a table of a file that was not packed
    d.write("k.csv", "id,b\n1,1\n");
    d.write("k.txtab", "# texttables=1\n# table name=k reference=k.csv delim=comma\n# column name=b references=b.id\n");
    keeps(&d, &["k.csv", "-o", "k_all.txtab"], "the sources were not deleted: a key leads");
    // the pack itself fails
    keeps(&d, &["a.csv", "absent.csv", "-o", "x.txtab"], "absent.csv");
    keeps(&d, &["a.csv", "-o", "s.txtab"], "--force");
    // a checksum file of another program for the file that was there before
    d.write("old.txtab", "# texttables=1\na\n1\n");
    d.ok(&["sum", "old.txtab"]);
    keeps(&d, &["a.csv", "-o", "old.txtab", "--force"], "the checksum differs");
}

#[test]
fn pack_leaves_nothing_after_a_failure() {
    let d = orders();
    d.write("shop.txtab", MAIN.replace("rows=1", "rows=2"));
    d.write("a.csv", "a\n1\n");
    d.fails(&["pack", "a.csv", "shop.txtab", "-o", "all.txtab"], "rows-mismatch");
    d.fails(&["pack", "a.csv", "absent.csv", "-o", "all.txtab"], "absent.csv");
    d.fails(&["pack", "a.csv", "-o", "all.csv"], ".txtab");
    assert_eq!(d.names(), ["a.csv", "orders.csv", "shop.txtab"]);
}

#[test]
fn nulls_and_empty_texts_in_csv() {
    let d = Dir::new();
    d.write("a.txtab", "# texttables=1\n# column name=a type=string null=-\n# column name=b type=string\na;b\n-;\n\"\";x\n");
    d.ok(&["extract", "a.txtab"]);
    assert_eq!(d.read("a/table_0.csv"), "a,b\n,\n\"\",x\n");
    d.write("a.txtab.sha256", format!("{}  a.txtab\n", "0".repeat(64)));
    d.fails(&["extract", "a.txtab", "--force"], "the checksum differs");
}

#[test]
fn ddl_and_doc_do_not_read_the_data() {
    let d = Dir::new();
    // the last record is broken; the header row is longer than what is read at first
    let long = "x".repeat(70_000);
    d.write("a.csv", format!("id,{long}\n1,2\nbroken\n"));
    d.write("a.txtab", "# texttables=1\n# table name=t reference=a.csv delim=comma rows=2\n# column name=id type=long\n");
    let (sql, notes) = d.ok(&["ddl", "sqlite", "a.txtab"]);
    assert!(sql.contains(&long) && notes.contains("not described"));
    assert!(d.ok(&["doc", "a.txtab"]).0.contains("2 records, in `a.csv`"));
    d.fails(&["ddl", "sqlite", "a.txtab", "--data"], "record-arity-mismatch");
    // here the numbers of new records follow from the data
    d.write("b.txtab", "# texttables=1\n# table name=t primary-key=id\n# column name=id type=long identity=1\nid\n41\n");
    assert!(d.ok(&["ddl", "duckdb", "b.txtab"]).0.contains("42"));
    d.write("c.txtab", "# texttables=1\n# column name=a type=int\na\n1\n# note attached\n2\n");
    let page = d.ok(&["doc", "c.txtab"]).0;
    assert!(page.contains("2 records.") && page.contains("record 1: attached"), "{page}");
}

#[test]
fn many_notes_are_one_line() {
    let d = Dir::new();
    d.write("a.csv", "a,b,c,d,e\n,,,,\n");
    d.ok(&["describe", "a.csv"]);
    let notes = d.ok(&["ddl", "postgres", "a.txtab"]).1;
    assert_eq!(notes, "note: no type: taken for a text: a.a, a.b, a.c and 2 more\n");
}

const TWO: &str = "# texttables=1
# table name=t primary-key=id
# column name=id type=int
# column name=sum title=\"The sum\" type=decimal(5,2) min=0
# column name=note type=string null=- escape=backslash
# agg-sum ;3.50;
# note col=note row=1 about the second
id;The sum;note;other one
1;1.50;a\\nb;x
2;2.00;-;\"#;\"
3;;;
# table name=u
# column name=id type=int
id
7
";

#[test]
fn some_columns() {
    let d = Dir::new();
    d.write("a.txtab", TWO);
    d.ok(&["pack", "a.txtab", "--columns", "-o", "c.txtab.zip"]);
    d.ok(&["verify", "c.txtab.zip"]);
    d.fails(&["pack", "a.txtab", "--columns", "-o", "c.txtab"], "only in a .txtab.zip");
    let doc = txtab::load(d.at("c.txtab.zip")).unwrap();
    assert_eq!(doc.references(), ["t/00-id.col", "t/01-sum.col", "t/02-note.col", "t/03-other_one.col", "u/00-id.col"]);
    assert_eq!(doc.tables[0].aggregates["sum"], ["", "3.50", ""]);
    for file in ["a.txtab", "c.txtab.zip"] {
        // everything is the same as from the rows
        d.ok(&["extract", file, "-o", "out", "--force"]);
        assert_eq!(d.read("out/t.csv"), "id,The sum,note,other one\n1,1.50,\"a\nb\",x\n2,2.00,,#;\n3,,\"\",\n", "{file}");
        // in the order they are asked for
        let (_, err) = d.ok(&["extract", file, "-t", "t", "-c", "note,id", "-c", "t.id", "-o", "some", "--force"]);
        assert_eq!(d.read("some/t.csv"), "note,id\n\"a\nb\",1\n,2\n\"\",3\n", "{file}");
        assert_eq!(err.contains("c.txtab.zip.sha256 was not checked"), file != "a.txtab", "{err}");
        assert!(!d.at("some/u.csv").exists());
        d.ok(&["extract", file, "-c", "u.id,t.sum", "-o", "two", "--force"]);
        assert_eq!((&d.read("two/u.csv")[..], &d.read("two/t.csv")[..]), ("id\n7\n", "The sum\n1.50\n2.00\n\"\"\n"));
        d.fails(&["extract", file, "-c", "id", "-o", "no"], "name its table too, as in t.id");
        d.fails(&["extract", file, "-t", "t", "-c", "nothing", "-o", "no"], "no column nothing in t");
        d.fails(&["extract", file, "-c", "v.id", "-o", "no"], "no table v");
        assert!(!d.at("no").exists());
    }
    // by column and back into rows
    d.ok(&["pack", "c.txtab.zip", "-o", "b.txtab"]);
    d.ok(&["verify", "b.txtab"]);
    d.ok(&["extract", "b.txtab", "-o", "back"]);
    assert_eq!(d.read("back/t.csv"), d.read("out/t.csv"));
}

#[test]
fn other_columns_are_not_read() {
    let d = Dir::new();
    std::fs::create_dir(d.at("t")).unwrap();
    d.write("t/00-a.col", "1\n2\n");
    d.write("t/01-b.col", b"\xff\n");
    d.write(
        "a.txtab",
        "# texttables=1\n# table name=t reference=t/ storage=columns delim=comma rows=2 primary-key=a,b\n# column name=a type=int\n# column name=b type=int\n",
    );
    d.fails(&["extract", "a.txtab"], "encoding-invalid-bytes");
    d.ok(&["extract", "a.txtab", "-c", "a"]);
    assert_eq!(d.read("a/t.csv"), "a\n1\n2\n");
    assert!(d.ok(&["ddl", "sqlite", "a.txtab"]).0.contains("\"b\""));
}

#[test]
fn what_is_wrong_in_a_column() {
    let d = Dir::new();
    d.write("a.txtab", "# texttables=1\n# column name=a type=int\n# column name=b type=int\na;b\nx;1\n");
    d.fails(&["extract", "a.txtab", "-c", "a"], "type-mismatch");
    d.ok(&["extract", "a.txtab", "-c", "b", "--force"]);
    assert_eq!(d.read("a/table_0.csv"), "b\n1\n");
}

#[test]
fn columns_by_their_number() {
    let text = b"# texttables=1\n# table name=t header=0\n# column index=2 name=c type=int\na;b;3\n";
    let doc = txtab::Reader::new().only([(0, Some(vec![2, 0]))]).parse(text);
    assert!(doc.verified(), "{:?}", doc.diagnostics);
    assert_eq!(doc.tables[0].records, [text_of(&["3", "a"])]);
    assert_eq!(doc.tables[0].position_of("c"), Some(0));
}

fn text_of(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some((*v).to_owned())).collect()
}
