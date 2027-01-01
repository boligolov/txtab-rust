# txtab-rust

Rust library for **Text Tables** (`.txtab`), CSV that describes itself. It reads all of [Text Tables 1](https://github.com/boligolov/txtab) with its extensions, checks files, writes new ones, changes existing ones, and makes SQL tables from them. It has no database drivers and never runs SQL.

The [`txtab` command line](cli/README.md) is here too. It has the drivers, and works on top of the library.

```sh
cargo add txtab@1.0.0-beta.1
```

## Read and check

```rust
let doc = txtab::load("orders.txtab")?;          // or .txtab.zip; the error is that of the disk
if !doc.verified() {
    for d in &doc.diagnostics {
        println!("{d}");                         // line 2: rows-mismatch: rows= is not the number of records: …
    }
}
let orders = doc.table("orders").unwrap();
let unit = orders.column("amount").unwrap().attrs.get("unit");   // Some("USD")
for amount in orders.values("amount").unwrap() { /* Option<&str>, None is null */ }
```

`doc.ok()` says that the file was read, `doc.verified()` that nothing in it breaks its own description. Values stay text, as they are written. `Reader` reads bytes, with the extensions you choose, and with files that are not on a disk: implement `Files`. `Reader::new().without_data()` reads the description and the header rows only, and `only(…)` some tables and columns.

## Write

```rust
use txtab::{Attrs, NewTable};

let columns = vec![
    Attrs::new().with("name", "id").with("type", "long"),
    Attrs::new().with("name", "amount").with("type", "decimal(12,2)").with("unit", "USD"),
];
let rows = vec![vec![Some("1".to_string()), Some("5.00".to_string())], vec![Some("2".to_string()), None]];
let mut orders = NewTable::new("orders", columns, rows);
orders.keys.set("primary-key", "id");
txtab::write_file("orders.txtab", &mut [orders], &["meta-source crm export"])?;
```

Null markers, escapes and quotes are chosen by the data. For data that does not fit in memory, such as the result of a query, implement `Rows`. `Writer` writes one table at a time, and stores tables by column after `by_column()`. `doc.into_tables(…)` and `doc.file_lines()` give what was read in the form for writing, to put several files into one.

## Change

```rust
let mut file = txtab::Editor::load("orders.txtab")?;
let orders = file.table("orders").unwrap();
orders.set_value(0, "amount", Some("7.50"))?;
orders.add(&[("id", Some("3"))], None)?;
orders.rows.retain(|r| r.values[1].is_some());
orders.set_column("amount", &[("description", &["With VAT"])])?;
std::fs::write("orders.txtab", file.bytes()?)?;
```

Comments, notes, unknown lines and the quotes of other values stay. `rows=`, aggregates and the addresses of notes follow the data.

## SQL

```rust
let s = txtab::ddl::script(&doc, "postgres")?;       // CREATE TABLE, keys, checks, indexes, comments
s.before; s.after;                                   // statements before and after the data
s.notes;                                             // what the database cannot do
let s = txtab::ddl::script_in_schemas(&doc, "postgres")?;       // each table in its schema=, not where the connection points
let written = txtab::ddl::sql_for(&doc, "postgres-17", None)?;   // the SQL that is in the file
```

Dialects: postgres, mysql, mariadb, mssql, oracle, clickhouse, duckdb, sqlite.

## Vocabularies

The code is driven by the vocabularies of the specification: [core.json](https://texttables.dev/spec/core.json), [extensions.json](https://texttables.dev/spec/extensions.json) and [ddl.json](https://texttables.dev/spec/ddl.json). Copies of them are in `src/data`. To take new versions when the specification changes:

```sh
scripts/fetch-spec.sh
powershell -ExecutionPolicy Bypass -File scripts/fetch-spec.ps1   # Windows
```

## Tests

`cargo test` runs the shared fixtures of the specification. It looks for them in `../texttables`, or where `TXTAB_SPEC` points.
