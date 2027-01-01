# txtab, the command for Text Tables

**[txtab.dev](https://txtab.dev)** · [Guide](https://txtab.dev/guide/) · [Playground](https://txtab.dev/playground/) · [Specification](https://txtab.dev/spec/)

A CSV tells you the rows. It doesn't tell you whether `amount` is in dollars, why one value is empty, or which query made the file. [Text Tables](https://txtab.dev) (`.txtab`) is a CSV with a few `#` lines that do.

`txtab` works with such files from the terminal. It can:

- check that the data is what the file says it is;
- write descriptions for the CSV files you already have, and pack many of them into one file;
- copy tables out of a database into a file, and back.

## Install

**Ready programs** for Windows, Linux and macOS are on the [releases page](https://github.com/boligolov/txtab-rust/releases). Download the archive for your system, unpack it, and put `txtab` in a directory that is in your `PATH`. The programs are not signed yet, so Windows and macOS may ask you to confirm the first start.

**With Rust** 1.89 or later:

```sh
cargo install txtab-cli --version 1.0.0-beta.1
```

Then `txtab --help` lists the commands, and `txtab pack --help` explains one of them.

## Start with a CSV

Take any CSV file, here `orders.csv`:

```
id,placed,amount,customer
1,2026-10-30,500.00,"Smith, Ann"
2,2026-10-31,550.50,"Lee, Bo"
3,2026-11-01,,"Doe, Jo"
```

Ask for a description of it:

```sh
txtab describe orders.csv
```

Now there is a small `orders.txtab` next to it. The CSV itself didn't change. The types are guesses from the data, so open the file in an editor, correct what is wrong, and add what only you know, such as `unit=USD`.

From now on you can check the data against the description:

```sh
txtab verify orders.txtab
```

And make one file with both the data and the description, to send or to keep:

```sh
txtab pack orders.csv -o shop.txtab.zip
```

The other person gets ordinary CSV files back with `txtab extract shop.txtab.zip`.

## Copy tables from a database

```sh
txtab dump postgres://ann@localhost/shop -o shop.txtab
txtab restore shop.txtab postgres://ann@localhost/shop_copy
```

This works with PostgreSQL, MySQL, MariaDB and SQLite, and you can restore into a different one:

| Database | Address |
| --- | --- |
| SQLite | `sqlite:shop.db` |
| PostgreSQL | `postgres://user@host/shop` |
| MySQL | `mysql://user@host/shop` |
| MariaDB | `mariadb://user@host/shop` |

`dump` only reads. `restore` never drops or changes a table that is already there.

It is a copy of tables, not of a whole database: views, triggers and functions stay behind, and `dump` lists what it left out. The guide has a page on [backup and documentation](https://txtab.dev/guide/backup/).

For SQL Server, Oracle, ClickHouse and DuckDB, `txtab` writes the SQL and their own programs run it:

```sh
txtab ddl duckdb shop.txtab --data | duckdb shop.duckdb
```

The SQL for SQL Server has a `GO` after each statement, for `sqlcmd` and Management Studio. Oracle takes an empty text for a null: `ddl` names the columns where that stops the data from loading.

## All commands

| Command | What it does |
| --- | --- |
| `txtab verify orders.txtab` | checks the file, its data and the checksum files next to it |
| `txtab peek orders.txtab` | shows the description without the data |
| `txtab doc orders.txtab -o orders.md` | makes a page of documentation in Markdown |
| `txtab describe orders.csv` | writes `orders.txtab`, a description of the CSV |
| `txtab pack exports -o shop.txtab.zip` | puts CSV and `.txtab` files with their data into one file |
| `txtab extract shop.txtab.zip -o dir` | writes each table as a CSV file |
| `txtab ddl postgres orders.txtab` | prints the SQL that makes the tables |
| `txtab dump DATABASE -o shop.txtab` | copies the tables of a database into a file |
| `txtab restore shop.txtab DATABASE` | makes these tables in a database and fills them |
| `txtab sum orders.txtab` | writes a checksum file, which `sha256sum -c` reads too |

In scripts, `verify` ends with 0 when all is well, 1 when a check fails, and 2 when the file can't be read. The other commands end with 1 when they fail.

## Details

### Describe, pack and extract

`describe` and `pack` take several files, patterns such as `*.csv`, and directories.

```sh
txtab describe exports                               # a description next to each CSV file
txtab describe exports -o exports/all.txtab          # or one description for all of them
txtab pack exports -o shop.txtab.zip                 # everything in one file, with the data
txtab extract shop.txtab.zip                         # back to CSV, into the directory shop
txtab extract shop.txtab.zip -t orders -c id,amount  # two columns of one table
```

- **Your descriptions are used.** `pack` takes the description of `orders.csv` from `orders.txtab` next to it, if that describes this file only. Otherwise it guesses one. `--encoding` and `--delim` are for the files it guesses about.
- **Files can be joined.** `pack` also takes `.txtab` and `.txtab.zip` files. Notes, keys and comments come along. What can't come along is listed: SQL in a script next to the file, and a `meta-` line that another file has with another value.
- **Bad data is not packed.** When a file doesn't pass `verify`, `pack` stops and leaves nothing behind.
- **The packed files stay where they are.** With `--delete-sources`, `pack` deletes them when it is done: the CSV files, their descriptions, and the checksum files of those. First it reads the new file again from the disk and checks it. If anything was left out of it, or a file has changed in the meantime, nothing is deleted. The CSV files you get back with `extract` have the same values, but not always the same bytes: the encoding, the quotes and marks such as `NA` may differ.
- **Empty values** become empty fields in the extracted CSV, and an empty text in a column with nulls becomes `""`. A mark such as `NA` that was read as a null doesn't come back.
- **Choosing columns:** `-c` keeps the order you give. `id` is a column of the only table or of the one that `-t` names, and `orders.id` is a column of any table. Checksum files, and keys and totals that need other columns, are not checked then.
- **Large tables:** `pack --columns` stores a `.txtab.zip` [by column](https://github.com/boligolov/txtab/blob/master/spec/extensions/archive.md#tables-stored-by-column), and `extract -c` then unpacks only what it needs. Programs that expect a CSV inside the archive can't read such a table.
- **Memory:** `pack` keeps one of the files in memory at a time. `extract` keeps the text of the file and the tables and columns it writes.

### Databases

- **For git:** `dump --no-data --no-time` writes the schema without the rows and the time of the export, so the file changes only when the schema does.
- **Passwords** are best left out of the address. `txtab` takes them from `PGPASSWORD`, `~/.pgpass` (`%APPDATA%\postgresql\pgpass.conf` on Windows) and `MYSQL_PWD`.
- **Encryption:** the connection is encrypted when the server can do it, but the server's identity is not checked, as in `psql` and `mysql`. Over a network you don't trust, add `?sslmode=verify-full`.
- **SQL inside a file** runs only with `--run-sql`. Read it first: it can do anything you can.
- **When `restore` fails**, the database is as it was. The exceptions are MySQL and MariaDB, which can't take back a `CREATE TABLE`. The file and its checksums are checked before anything is written.
- **Checks:** a `CHECK` with bounds, lengths or a list of values becomes `min`, `max`, `len-min`, `len-max` or `enum`. Any other is listed as left out.
- **Names** that are not identifiers, such as `First name`, get one in the file. The original stays in `sql-name`, and `restore` gives it back.
- **Schemas of PostgreSQL:** `dump --schema sales --schema hr` writes the tables of both; without it, those of `public`. `restore --schemas` puts each table in its schema and makes the missing ones; without it, all tables go where the connection points. Enumerations and domains go there too, unless two have the same name. In MySQL and MariaDB a schema is a database.
- **Speed:** PostgreSQL gets the data with `COPY`, the others with `INSERT`.

`ddl` and `doc` read the description and not the data, so they are quick on large files. They read the data only when they need it: for `ddl --data`, for columns with `identity`, and to count the records of a CSV file without `rows`. `ddl --schemas` puts each table in its schema.

## Questions and problems

[The guide](https://txtab.dev/guide/) explains the format. If something is unclear or broken, [open an issue](https://github.com/boligolov/txtab-rust/issues).

The format and the command are in beta: details may still change before 1.0, so keep your originals. License: MIT.
