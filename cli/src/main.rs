//! The `txtab` command line: verify, peek, doc, ddl, dump, restore, describe, pack,
//! extract, sum.

mod connect;
mod convert;
mod dump;
mod error;
mod restore;
mod sums;

use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use txtab::{Doc, IndexMap, Reader, ddl};

use error::{Fail, Result, fail};
use sums::{Algorithm, base};

/// Tools for Text Tables (.txtab), CSV that describes itself.
#[derive(Parser)]
#[command(name = "txtab", version = concat!(env!("CARGO_PKG_VERSION"), " (Text Tables 1)"))]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check files, their data and the checksum files next to them
    Verify {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Print the description without the data
    Peek { file: PathBuf },
    /// Write the description as a page of Markdown
    Doc {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        title: Option<String>,
    },
    /// Print the SQL that makes the tables; what the database cannot do goes to stderr
    Ddl(Ddl),
    /// Write the tables of a database, with their description and data, into a file
    Dump(Dump),
    /// Make the tables of a file in a database and fill them; never drops or changes a table
    Restore(Restore),
    /// Write a .txtab that describes CSV files next to it, without their data
    Describe(Describe),
    /// Write CSV files and .txtab files, with their data, into one .txtab or .txtab.zip
    Pack(Pack),
    /// Write the tables of a file as CSV files
    Extract(Extract),
    /// Write a checksum file for a file and those it refers to
    Sum {
        file: PathBuf,
        /// sha256 when not given; may repeat
        #[arg(short, long)]
        algorithm: Vec<Algorithm>,
    },
}

#[derive(Args)]
struct Ddl {
    /// postgres, mysql, mariadb, mssql, oracle, clickhouse, duckdb, sqlite; a version may follow: postgres-17
    dialect: String,
    file: PathBuf,
    /// Only what comes before or after the data
    #[arg(long)]
    section: Option<Section>,
    /// With INSERT statements for the data
    #[arg(long, conflicts_with = "section")]
    data: bool,
    /// Each table in the schema= of the file, not where the connection points
    #[arg(long)]
    schemas: bool,
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Section {
    PreData,
    PostData,
}

#[derive(Args)]
struct Dump {
    /// sqlite:shop.db, postgres://user@host/shop, mysql://user@host/shop or mariadb://user@host/shop
    database: String,
    /// A .txtab, or a .txtab.zip
    #[arg(short, long)]
    output: PathBuf,
    /// Only this table; may repeat
    #[arg(short, long)]
    table: Vec<String>,
    /// Of PostgreSQL; public when not given; may repeat
    #[arg(long)]
    schema: Vec<String>,
    /// The description only
    #[arg(long)]
    no_data: bool,
    /// Do not write the time of the export: when nothing changed in the database, the file is the same. For git
    #[arg(long)]
    no_time: bool,
    /// Replace the file if it is there
    #[arg(long)]
    force: bool,
    /// Of the checksum file: sha256 when not given; may repeat
    #[arg(short, long)]
    algorithm: Vec<Algorithm>,
    /// No checksum file
    #[arg(long, conflicts_with = "algorithm")]
    no_sum: bool,
}

#[derive(Args)]
struct Restore {
    file: PathBuf,
    /// sqlite:shop.db, postgres://user@host/shop, mysql://user@host/shop or mariadb://user@host/shop
    database: String,
    /// Also run the SQL that is written in the file
    #[arg(long)]
    run_sql: bool,
    /// Each table in the schema= of the file, not where the connection points; makes the schemas that are not there
    #[arg(long)]
    schemas: bool,
    /// Also when a checksum differs or a check fails
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct Describe {
    /// CSV files, patterns such as *.csv, or directories with .csv and .tsv files
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// One .txtab for all the files; - is the screen. When not given, each file gets its own: orders.csv, orders.txtab
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// utf-8 when not given
    #[arg(long)]
    encoding: Option<String>,
    /// A character, or comma, tab, semicolon, pipe; guessed when not given
    #[arg(long)]
    delim: Option<String>,
    /// Replace the file if it is there
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct Pack {
    /// CSV files, .txtab and .txtab.zip files, patterns such as *.csv, or directories with .csv and .tsv files. The
    /// description of orders.csv is taken from orders.txtab next to it, and guessed when there is none
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// A .txtab, or a .txtab.zip
    #[arg(short, long)]
    output: PathBuf,
    /// Store the tables by column: extract -c then reads only the columns it needs. Only in a .txtab.zip
    #[arg(long)]
    columns: bool,
    /// Delete the files that were packed, with their descriptions and checksum files. Only after the new file was
    /// written and read again, and only when nothing was left out of it
    #[arg(long)]
    delete_sources: bool,
    /// Of the CSV files without a description; utf-8 when not given
    #[arg(long)]
    encoding: Option<String>,
    /// Of the CSV files without a description: a character, or comma, tab, semicolon, pipe; guessed when not given
    #[arg(long)]
    delim: Option<String>,
    /// Replace the file if it is there
    #[arg(long)]
    force: bool,
    /// Of the checksum file: sha256 when not given; may repeat
    #[arg(short, long)]
    algorithm: Vec<Algorithm>,
    /// No checksum file
    #[arg(long, conflicts_with = "algorithm")]
    no_sum: bool,
}

#[derive(Args)]
struct Extract {
    /// A .txtab, or a .txtab.zip
    file: PathBuf,
    /// The directory for the CSV files; the name of the file without .txtab when not given
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Only this table; may repeat
    #[arg(short, long)]
    table: Vec<String>,
    /// Only these columns, in this order: id,amount of the only table or that of -t, orders.id of any; may repeat
    #[arg(short, long, value_delimiter = ',')]
    column: Vec<String>,
    /// A character, or comma, tab, semicolon, pipe
    #[arg(long, default_value = "comma")]
    delim: String,
    /// Replace files that are there
    #[arg(long)]
    force: bool,
}

fn main() -> ExitCode {
    let done = match Cli::parse().command {
        Command::Verify { files } => verify(&files),
        Command::Peek { file } => peek(&file),
        Command::Doc { file, output, title } => document(&file, output.as_deref(), title),
        Command::Ddl(a) => make_ddl(&a),
        Command::Dump(a) => make_dump(&a),
        Command::Restore(a) => make_restore(&a),
        Command::Describe(a) => describe(&a),
        Command::Pack(a) => make_pack(&a),
        Command::Extract(a) => make_extract(&a),
        Command::Sum { file, algorithm } => sum(&file, &algorithm),
    };
    match done {
        Ok(code) => ExitCode::from(code),
        Err(e) if e.0.is_empty() => ExitCode::SUCCESS, // the reader of the output went away
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// Prints to the screen. A reader that has seen enough, such as `head`, ends the program quietly.
fn screen(write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    struct Out {
        to: BufWriter<io::StdoutLock<'static>>,
        gone: bool,
    }
    impl Out {
        fn note<T>(&mut self, r: io::Result<T>) -> io::Result<T> {
            self.gone |= r.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe);
            r
        }
    }
    impl Write for Out {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let r = self.to.write(b);
            self.note(r)
        }
        fn flush(&mut self) -> io::Result<()> {
            let r = self.to.flush();
            self.note(r)
        }
    }
    let mut out = Out { to: BufWriter::new(io::stdout().lock()), gone: false };
    let done = write(&mut out).and_then(|()| Ok(out.flush()?));
    if out.gone { fail("") } else { done }
}

fn say(line: &str) -> Result<()> {
    screen(|out| Ok(writeln!(out, "{line}")?))
}

/// To a file, which is written when all of it is there, or to the screen.
fn output(path: Option<&Path>, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let Some(path) = path else { return screen(write) };
    let mut all = Vec::new();
    write(&mut all)?;
    std::fs::write(path, all).map_err(|e| at(path, e))
}

fn at(path: &Path, e: impl std::fmt::Display) -> Fail {
    Fail(format!("{}: {e}", path.display()))
}

/// The file, if it can be read to its end.
fn opened(path: &Path) -> Result<Doc> {
    opened_with(&Reader::new(), path)
}

fn opened_with(reader: &Reader, path: &Path) -> Result<Doc> {
    let doc = reader.load(path).map_err(|e| at(path, e))?;
    match &doc.error {
        Some(e) => Err(at(path, e)),
        None if !doc.recognized => Err(at(path, "not a Text Tables file")),
        None => Ok(doc),
    }
}

/// Notes that say the same of many columns are one line.
fn tell(notes: &[String]) {
    const FEW: usize = 3;
    let mut groups: IndexMap<&str, IndexMap<String, ()>> = IndexMap::new();
    for n in notes {
        let mut parts = n.splitn(3, ": ");
        let (text, place) = match (parts.next(), parts.next(), parts.next()) {
            (Some(t), Some(c), Some(text)) if !t.contains(' ') && !c.contains(' ') => (text, format!("{t}.{c}")),
            _ => (&n[..], String::new()),
        };
        groups.entry(text).or_default().insert(place, ());
    }
    for (text, places) in &groups {
        if places.len() > FEW {
            let some: Vec<&str> = places.keys().take(FEW).map(String::as_str).collect();
            eprintln!("note: {text}: {} and {} more", some.join(", "), places.len() - FEW);
            continue;
        }
        for p in places.keys() {
            eprintln!("note: {}{text}", if p.is_empty() { String::new() } else { format!("{}: ", p.replacen('.', ": ", 1)) });
        }
    }
}

fn algorithms(asked: &[Algorithm]) -> Vec<Algorithm> {
    if asked.is_empty() {
        return vec![Algorithm::Sha256];
    }
    let mut out = Vec::new();
    for a in asked {
        if !out.contains(a) {
            out.push(*a);
        }
    }
    out
}

fn verify(files: &[PathBuf]) -> Result<u8> {
    let mut worst = 0;
    for path in files {
        let name = path.display();
        let doc = match txtab::load(path) {
            Ok(doc) => doc,
            Err(e) => {
                eprintln!("{name}: {e}");
                worst = 2;
                continue;
            }
        };
        if !doc.recognized && doc.error.is_none() {
            say(&format!("{name}: not a Text Tables file"))?;
            worst = 2;
            continue;
        }
        let mut diagnostics: Vec<_> = doc.diagnostics.iter().collect();
        diagnostics.sort_by_key(|d| d.line);
        for d in diagnostics {
            let line = if d.line > 0 { format!(":{}", d.line) } else { String::new() };
            say(&format!("{name}{line}: {} {}: {}", if d.fails_verify() { "FAIL" } else { "WARN" }, d.code, d.message()))?;
        }
        let (found, problems) = if doc.ok() { sums::check(path, &doc) } else { Default::default() };
        for p in &problems {
            say(&format!("{name}: FAIL {p}"))?;
        }
        if !doc.verified() || !problems.is_empty() {
            say(&format!("{name}: FAIL"))?;
            worst = worst.max(1);
            continue;
        }
        let table = |t: &txtab::Table| if t.read { format!("{} ({} records)", t.label(), t.records.len()) } else { format!("{} (data not read)", t.label()) };
        let tables = if doc.tables.is_empty() { "no tables".to_owned() } else { doc.tables.iter().map(table).collect::<Vec<_>>().join(", ") };
        say(&format!("{name}: ok: {tables}{}", found.iter().map(|f| format!("; {f} matches")).collect::<String>()))?;
    }
    Ok(worst)
}

fn peek(path: &Path) -> Result<u8> {
    let told = std::fs::read(path).map(txtab::peek);
    match told {
        Ok(Ok(Some(text))) => {
            screen(|out| Ok(out.write_all(text.as_bytes())?))?;
            Ok(0)
        }
        Ok(Err(e)) => Err(at(path, e)),
        Ok(Ok(None)) => {
            eprintln!("{}: not a Text Tables file", path.display());
            Ok(2)
        }
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            Ok(2)
        }
    }
}

fn document(path: &Path, to: Option<&Path>, title: Option<String>) -> Result<u8> {
    let mut doc = opened_with(&Reader::new().without_data(), path)?;
    if doc.tables.iter().any(|t| !t.read && t.rows.is_none()) {
        doc = opened(path)?; // to count the records
    }
    let name = base(path);
    let name = name.strip_suffix(".zip").unwrap_or(&name);
    let title = title.unwrap_or_else(|| name.strip_suffix(".txtab").unwrap_or(name).to_owned());
    output(to, |out| Ok(out.write_all(txtab::markdown(&doc, &title).as_bytes())?))?;
    Ok(0)
}

fn make_ddl(a: &Ddl) -> Result<u8> {
    let mut doc = if a.data { opened(&a.file)? } else { opened_with(&Reader::new().without_data(), &a.file)? };
    if !a.data && doc.tables.iter().flat_map(|t| &t.columns).any(|c| c.attrs.flag("identity")) {
        doc = opened(&a.file)?; // new records are numbered from the last one on
    }
    let make = if a.schemas { ddl::script_in_schemas } else { ddl::script };
    let script = make(&doc, &a.dialect).map_err(|e| at(&a.file, e))?;
    // sqlcmd sends everything up to a GO as one batch: a large table in one is more than the server has memory for
    let end = if a.dialect.split('-').next() == Some("mssql") { ";\nGO" } else { ";" };
    output(a.output.as_deref(), |out| {
        if a.data {
            return ddl::statements::<Fail>(&doc, &a.dialect, &script, |q| Ok(writeln!(out, "{q}{end}")?))
                .map_err(|e| if e.0.is_empty() { e } else { at(&a.file, e) });
        }
        let (before, after) = (a.section != Some(Section::PostData), a.section != Some(Section::PreData));
        for q in script.before.iter().filter(|_| before) {
            writeln!(out, "{q}{end}")?;
        }
        if before && after && !script.before.is_empty() && !script.after.is_empty() {
            writeln!(out, "-- the data goes here")?;
        }
        for q in script.after.iter().filter(|_| after) {
            writeln!(out, "{q}{end}")?;
        }
        Ok(())
    })?;
    let mut notes = script.notes;
    if a.dialect.split('-').next() == Some("oracle") {
        notes.extend(no_empty_texts(&doc, a.data));
    }
    tell(&notes);
    Ok(0)
}

/// An empty text is a null in Oracle, so a column that allows no nulls takes none. With the data: the columns that have one.
fn no_empty_texts(doc: &Doc, data: bool) -> Vec<String> {
    let mut notes = Vec::new();
    for t in &doc.tables {
        for c in &t.columns {
            let (Some(table), Some(name)) = (&t.name, c.name()) else { continue };
            let text = c.typ().is_none_or(|t| !t.array && matches!(t.name(), "string" | "binary"));
            if !text || !(c.attrs.flag("required") || t.primary_key.iter().any(|k| k == name)) {
                continue;
            }
            let empty = || t.values(name).is_some_and(|mut all| all.any(|v| v == Some("")));
            if !data {
                notes.push(format!("{table}: {name}: no nulls allowed, and an empty text is one in Oracle: records with one will not load"));
            } else if empty() {
                notes.push(format!("{table}: {name}: no nulls allowed, but it has empty texts, which are nulls in Oracle: they will not load"));
            }
        }
    }
    notes
}

fn make_dump(a: &Dump) -> Result<u8> {
    let path = &a.output;
    if path.exists() && !a.force {
        return fail(format!("{} is there already; --force replaces it", path.display()));
    }
    // the address may have a password: messages have only its beginning
    let kind = a.database.split(':').next().unwrap_or_default();
    let source = dump::Source::new(connect::connect(&a.database, false).map_err(|e| Fail(format!("{kind}: {e}")))?);
    let counts = dump::dump(&source, &a.table, &a.schema, !a.no_data, !a.no_time).and_then(|mut d| {
        let lines: Vec<&str> = d.lines.iter().map(String::as_str).collect();
        Ok(txtab::write_file(path, &mut d.tables, &lines)?)
    });
    let counts = counts.map_err(|e| Fail(format!("{kind}: {e}")))?;
    say(&format!("{}: {} tables, {} records", path.display(), counts.len(), counts.iter().sum::<usize>()))?;
    for (what, n) in source.left_out() {
        eprintln!("not in the file: {what}{}", if n > 1 { format!(" ({n})") } else { String::new() });
    }
    write_sums(path, &a.algorithm, a.no_sum, a.force)
}

/// The checksum files of a file that was just written.
fn write_sums(path: &Path, asked: &[Algorithm], none: bool, force: bool) -> Result<u8> {
    let chosen = if none { Vec::new() } else { algorithms(asked) };
    for old in Algorithm::ALL.into_iter().filter(|o| force && !chosen.contains(o)) {
        let file = old.file_of(path);
        if file.is_file() {
            eprintln!("{} is about the file that was here before", file.display());
        }
    }
    for algorithm in chosen {
        let (file, _) = sums::write(path, &Doc::default(), algorithm).map_err(|e| at(path, e))?;
        say(&file.display().to_string())?;
    }
    Ok(0)
}

fn make_restore(a: &Restore) -> Result<u8> {
    let (doc, name) = (opened(&a.file)?, a.file.display());
    let (found, problems) = sums::check(&a.file, &doc);
    let mut wrong = problems.clone();
    wrong.extend(doc.diagnostics.iter().filter(|d| d.fails_verify()).map(ToString::to_string));
    for w in &wrong {
        eprintln!("{name}: {w}");
    }
    if !wrong.is_empty() && !a.force {
        return fail("nothing was done; --force restores it all the same");
    }
    for f in found.iter().filter(|_| problems.is_empty()) {
        say(&format!("{f} matches"))?;
    }
    let kind = a.database.split(':').next().unwrap_or_default().to_lowercase();
    let own = restore::own_sql(&doc, if kind == "postgresql" { "postgres" } else { &kind });
    if !own.is_empty() && !a.run_sql {
        eprintln!("{name} has SQL of its own. Read it, then allow it with --run-sql:");
        for s in own {
            eprintln!("  line {}: {}", s.line, restore::shown(s));
        }
        return Ok(1);
    }
    let made = connect::connect(&a.database, true).and_then(|mut db| restore::restore(&doc, &mut db, a.schemas)).map_err(|e| at(&a.file, e))?;
    let records: usize = made.counts.iter().map(|c| c.1).sum();
    let each: Vec<String> = made.counts.iter().map(|(n, c)| format!("{n} ({c})")).collect();
    say(&format!("{} tables, {records} records: {}", made.counts.len(), each.join(", ")))?;
    tell(&made.notes);
    Ok(0)
}

/// Writes the description of `files` into `path`, or to the screen.
fn describe_into(a: &Describe, files: &[PathBuf], path: &Path) -> Result<()> {
    let screen_only = path == Path::new("-");
    if !screen_only {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txtab")) {
            return Err(at(path, "the name of a description has to end with .txtab; txtab pack writes a .txtab.zip with the data"));
        }
        if path.exists() && !a.force {
            return fail(format!("{} is there already; --force replaces it", path.display()));
        }
        let directory = |p: &Path| std::path::absolute(p).ok().and_then(|p| p.parent().and_then(|d| d.canonicalize().ok()));
        if directory(path).is_none() || files.iter().any(|f| directory(path) != directory(f)) {
            return fail("the description has to be in the directory of the file it describes");
        }
    }
    let text = convert::describe(files, a.encoding.as_deref(), a.delim.as_deref())?;
    if screen_only {
        return screen(|out| Ok(out.write_all(text.as_bytes())?));
    }
    std::fs::write(path, text).map_err(|e| at(path, e))?;
    say(&path.display().to_string())
}

fn describe(a: &Describe) -> Result<u8> {
    let files = convert::expand(&a.files)?;
    if let Some(path) = &a.output {
        describe_into(a, &files, path)?;
        return Ok(0);
    }
    let mut worst = 0;
    for f in &files {
        // one bad file does not stop the others
        if let Err(e) = describe_into(a, std::slice::from_ref(f), &f.with_extension("txtab")) {
            if files.len() == 1 || e.0.is_empty() {
                return Err(e);
            }
            eprintln!("{e}");
            worst = 1;
        }
    }
    Ok(worst)
}

fn make_pack(a: &Pack) -> Result<u8> {
    let path = &a.output;
    if path.exists() && !a.force {
        return fail(format!("{} is there already; --force replaces it", path.display()));
    }
    let done = convert::pack(&a.files, path, a.encoding.as_deref(), a.delim.as_deref(), a.columns)?;
    say(&format!("{}: {} tables, {} records", path.display(), done.tables, done.records))?;
    for s in &done.left_out {
        eprintln!("not in the file: {s}");
    }
    for s in &done.unresolved {
        eprintln!("{}: {s}", path.display());
    }
    write_sums(path, &a.algorithm, a.no_sum, a.force)?;
    if a.delete_sources {
        for f in convert::delete_sources(&done, path)? {
            say(&format!("deleted {}", f.display()))?;
        }
    }
    Ok(u8::from(!done.unresolved.is_empty()))
}

fn make_extract(a: &Extract) -> Result<u8> {
    let delim = convert::delimiter(&a.delim)?;
    let mut choice = convert::Choice::new();
    let mut reader = Reader::new();
    if !(a.table.is_empty() && a.column.is_empty()) {
        let doc = opened_with(&Reader::new().without_data(), &a.file)?;
        choice = convert::choose(&doc, &a.table, &a.column).map_err(|e| at(&a.file, e))?;
        reader = reader.only(choice.clone());
    }
    let doc = opened_with(&reader, &a.file)?;
    let mut wrong: Vec<String> = doc.diagnostics.iter().filter(|d| d.fails_verify()).map(ToString::to_string).collect();
    if a.column.is_empty() {
        wrong.extend(sums::check(&a.file, &doc).1);
    } else {
        // this would read all of the file
        for f in sums::files(&a.file) {
            eprintln!("{f} was not checked: txtab verify does it");
        }
    }
    let directory = a.output.clone().unwrap_or_else(|| convert::directory_for(&a.file));
    for (path, records) in convert::extract(&doc, &directory, &choice, delim, a.force).map_err(|e| at(&a.file, e))? {
        say(&format!("{}: {records} records", path.display()))?;
    }
    // what is there is written all the same
    for w in &wrong {
        eprintln!("{}: {w}", a.file.display());
    }
    Ok(u8::from(!wrong.is_empty()))
}

fn sum(path: &Path, asked: &[Algorithm]) -> Result<u8> {
    let doc = opened(path)?;
    for algorithm in algorithms(asked) {
        let (file, names) = sums::write(path, &doc, algorithm).map_err(|e| at(path, e))?;
        say(&format!("{}: {}", file.display(), names.join(", ")))?;
    }
    Ok(0)
}
