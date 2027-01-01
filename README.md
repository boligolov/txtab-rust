# Text Tables for Rust

**[txtab.dev](https://txtab.dev)** · [Guide](https://txtab.dev/guide/) · [Playground](https://txtab.dev/playground/) · [Specification](https://txtab.dev/spec/)

A CSV tells you the rows. It doesn't tell you whether `amount` is in dollars, why one value is empty, or which query made the file.

[Text Tables](https://txtab.dev) (`.txtab`) is a CSV with a few `#` lines that do. This repository has two things:

- **The `txtab` command**, to check, describe and pack files and to copy tables from and to databases. You don't have to know Rust to use it: [start here](https://github.com/boligolov/txtab-rust/blob/master/cli/README.md).
- **The `txtab` library** for Rust programs, described below.

Here is a whole file, `orders.txtab`. The examples below use it:

```
# texttables=1
# meta-source shop database
# table name=orders primary-key=id
# column name=id type=long
# column name=placed type=date
# column name=amount type=decimal(12,2) unit=USD
# column name=customer type=string
# note col=amount Empty until the invoice is issued
id;placed;amount;customer
1;2026-10-30;500.00;Smith, Ann
2;2026-10-31;550.50;Lee, Bo
# note Paid twice, refund pending
3;2026-11-01;;Doe, Jo
```

## Install

```sh
cargo add txtab@1.0.0-beta.2
```

It needs Rust 1.89 or later.

## Read and check a file

```rust
let doc = txtab::load("orders.txtab")?; // .txtab.zip works too

// does the data agree with what the file says about itself?
for d in &doc.diagnostics {
    println!("{d}");
}
println!("{}", doc.verified()); // true

let orders = doc.table("orders").unwrap();
println!("{:?}", orders.column("amount").unwrap().attrs.get("unit")); // Some("USD")
for amount in orders.values("amount").unwrap() {
    println!("{amount:?}"); // Some("500.00"), Some("550.50"), None
}
```

If somebody types the letter O instead of a zero, the diagnostics tell you which column it breaks and how:

```
line 6: type-mismatch: a value that does not fit the type: amount decimal(12,2) has "55O.50"
```

The line is that of the description which the data breaks, here the one of `amount`.

Values are texts, exactly as written, so a decimal doesn't lose digits. The `type` of a column tells you what to convert them to.

`load` fails only when the file can't be opened. `doc.ok()` says whether the contents could be read.

For more control there is `Reader`. It reads bytes, takes only the tables and columns you want with `only(…)`, or only the description with `without_data()`. Implement `Files` when the files are not on a disk.

## Write a file

```rust
use txtab::{Attrs, NewTable};

let columns = vec![
    Attrs::new().with("name", "id").with("type", "long"),
    Attrs::new().with("name", "height").with("type", "decimal(5,1)").with("unit", "cm"),
];
let rows = vec![
    vec![Some("1".to_string()), Some("172.5".to_string())],
    vec![Some("2".to_string()), None],
];
let mut people = NewTable::new("people", columns, rows);
people.keys.set("primary-key", "id");
txtab::write_file("people.txtab", &mut [people], &["meta-source survey"])?;
```

Quotes, escapes and the mark for an empty value are chosen for you. If the rows don't fit in memory, such as the result of a query, implement `Rows`.

`Writer` writes one table at a time, and can store tables by column with `by_column()`. To join several files into one, `doc.into_tables(…)` and `doc.file_lines()` give you what was read, ready to be written.

## Change a file

```rust
let mut file = txtab::Editor::load("orders.txtab")?;
let orders = file.table("orders").unwrap();

orders.set_value(2, "amount", Some("75.00"))?;
orders.add(&[("id", Some("4")), ("customer", Some("Roe, Sam"))], None)?;
orders.set_column("amount", &[("description", &["With VAT"])])?;

std::fs::write("orders.txtab", file.bytes()?)?;
```

Comments, notes and the way other values are written stay as they were. A note moves together with its record.

## Make a database table

```rust
let script = txtab::ddl::script(&doc, "postgres")?;
println!("{}", script.before[0]); // the CREATE TABLE statement
println!("{:?}", script.notes);   // what this database can't do
```

`script.before` runs before the data is loaded and `script.after` after it. You can use `postgres`, `mysql`, `mariadb`, `mssql`, `oracle`, `clickhouse`, `duckdb` and `sqlite`. The library only gives you the statements: it has no database drivers and never runs SQL. `script_in_schemas` puts each table in the schema that the file names.

A file can also carry its own SQL. `txtab::ddl::sql_for(&doc, "postgres", None)` gives it to you. Read it before you run it: a file may come from anyone.

## Learn more

- [The reference](https://docs.rs/txtab) lists every type and function.
- [The guide](https://txtab.dev/guide/) explains the format, and the [playground](https://txtab.dev/playground/) lets you try it in the browser.
- Something is unclear or broken? [Open an issue](https://github.com/boligolov/txtab-rust/issues).
- Want to change the library? See [CONTRIBUTING.md](https://github.com/boligolov/txtab-rust/blob/master/CONTRIBUTING.md).

The format and the library are in beta: details may still change before 1.0. License: MIT.
