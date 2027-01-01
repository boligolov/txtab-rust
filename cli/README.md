# txtab

The command line for **Text Tables** (`.txtab`), CSV that describes itself.

```sh
cargo install --path cli        # from the root of this repository
```

| Command | |
| --- | --- |
| `txtab verify orders.txtab` | checks the file, its data and the checksum files next to it |
| `txtab peek orders.txtab` | prints the description without the data |
| `txtab doc orders.txtab -o orders.md` | the description as a page of Markdown |
| `txtab describe orders.csv` | writes `orders.txtab`, which describes the CSV file without changing it; takes several files, `*.csv` and directories, with `-o all.txtab` into one description |
| `txtab pack *.csv -o shop.txtab.zip` | writes CSV files and `.txtab` files, with their data, into one file |
| `txtab extract shop.txtab.zip -o dir` | writes each table as a CSV file; `-t orders` only this one, `-c orders.id,orders.amount` only these columns |
| `txtab sum orders.txtab` | writes `orders.txtab.sha256`; `sha256sum -c` reads it too; `-a md5`, `sha1`, `sha512` |
| `txtab ddl postgres orders.txtab` | the SQL that makes the tables, with `--data` also what fills them, with `--schemas` each in its schema |
| `txtab dump DATABASE -o shop.txtab` | the tables of a database, with their description and data |
| `txtab restore shop.txtab DATABASE` | makes these tables in a database and fills them |

`verify` ends with 0 when all is well, 1 when a check fails, 2 when a file cannot be read or is no Text Tables file. The other commands end with 1 when they fail.

`ddl` and `doc` read the description, not the data, so a large file takes them little time. They do read it where they need it: for `ddl --data`, for columns with `identity`, and to count the records of a CSV file without `rows`.

## CSV files

```sh
txtab describe exports                  # a description next to each CSV file; correct it by hand where the guess is wrong
txtab pack exports -o shop.txtab.zip    # all of them, with their data, in one file
txtab extract shop.txtab.zip            # and back, into the directory shop
txtab extract shop.txtab.zip -t orders -c id,amount     # two columns of a table
```

- `pack` takes the description of `orders.csv` from `orders.txtab` next to it, if that describes this file only. Else it guesses one, as `describe` does; `--encoding` and `--delim` are for these files.
- It also joins `.txtab` and `.txtab.zip` files. Notes, keys, comments and other lines come along. What cannot is listed on stderr: SQL in a script next to the file, and a `meta-` line that another file has with another value.
- A file that does not pass `verify` is not packed, and after a failure nothing is left.
- `extract` writes UTF-8 with commas, or what `--delim` says. A null is an empty field; an empty text in a column with nulls is `""`. A marker such as `NA` that was read as a null does not come back.
- `-c` writes the columns in the order they are given. `id` is a column of the only table, or of the one that `-t` names; `orders.id` is one of any table. Checksum files are not checked then, because this reads all of the file; keys and aggregates that need other columns are not either.
- `pack --columns` stores the tables of a `.txtab.zip` [by column](https://github.com/boligolov/txtab/blob/master/spec/extensions/archive.md#tables-stored-by-column). `extract -c` then unpacks only the columns it needs. Programs that take the data for a CSV file cannot read such a table.
- `pack` keeps one of the files in memory at a time, `extract` the tables and columns it writes, and the text of the file.

## Databases

`sqlite:shop.db`, `postgres://user@host/shop`, `mysql://user@host/shop`, `mariadb://user@host/shop`.

- **Passwords** are best left out of the address. They are taken from `PGPASSWORD`, `~/.pgpass` (`%APPDATA%\postgresql\pgpass.conf` on Windows) and `MYSQL_PWD`.
- **Encryption**: a connection is encrypted when the server can do it, but the server is not checked, as in `psql` and `mysql`. Over a network you do not trust, add `?sslmode=verify-full`.
- `dump` only reads, in one transaction. What the format cannot say, such as views and triggers, is listed on stderr. A `CHECK` with bounds, lengths or a list of values becomes `min`, `max`, `len-min`, `len-max` or `enum`; any other is listed too.
- A name that is no identifier, such as `First name`, gets one, and stays in `sql-name`: `restore` gives it back.
- **Schemas** of PostgreSQL: `dump --schema sales --schema hr` writes the tables of both, each with its `schema`; `public` when not given, which is not written. `restore --schemas` puts each table in its schema and makes those that are not there. Without it all tables go where the connection points. In MySQL and MariaDB a schema is a database. Enumerations and domains go where the connection points, unless two have the same name.
- PostgreSQL gets the data with `COPY`, the others with `INSERT`.
- `restore` never drops or changes a table. It checks the file and its checksums first. After a failure the database is as it was, but for MySQL and MariaDB, which cannot take back a `CREATE TABLE`.
- SQL that is written in the file runs only with `--run-sql`. Read it first: it can do anything you can.

`ddl` also writes for SQL Server, Oracle, ClickHouse and DuckDB. Their own programs run it:

```sh
txtab ddl duckdb shop.txtab --data | duckdb shop.duckdb
```
