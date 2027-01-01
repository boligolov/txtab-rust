//! Checksum files next to the data, as `sha256sum` and `md5sum` write them: `orders.txtab.sha256`.
//!
//! A line has the hash, two characters (a space, and a space or `*`) and the name of a file in the same directory. The
//! file lists the `.txtab` and every file it refers to, so `sha256sum -c orders.txtab.sha256` checks them all without
//! this program.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::Digest;
use txtab::Doc;

use crate::error::Fail;

/// The name is also the extension of the file.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Algorithm {
    Sha256,
    Sha512,
    Sha1,
    Md5,
}

impl Algorithm {
    pub const ALL: [Self; 4] = [Self::Sha256, Self::Sha512, Self::Sha1, Self::Md5];

    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
            Self::Sha1 => "sha1",
            Self::Md5 => "md5",
        }
    }

    fn digits(self) -> usize {
        match self {
            Self::Sha256 => 64,
            Self::Sha512 => 128,
            Self::Sha1 => 40,
            Self::Md5 => 32,
        }
    }

    fn digest(self, path: &Path) -> io::Result<String> {
        match self {
            Self::Sha256 => digest(sha2::Sha256::new(), path),
            Self::Sha512 => digest(sha2::Sha512::new(), path),
            Self::Sha1 => digest(sha1::Sha1::new(), path),
            Self::Md5 => digest(md5::Md5::new(), path),
        }
    }

    /// Where the checksums of a file are.
    pub fn file_of(self, path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}", self.name()));
        name.into()
    }
}

fn digest(mut hash: impl Digest, path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut block = vec![0; 1 << 20];
    loop {
        match file.read(&mut block)? {
            0 => break,
            n => hash.update(&block[..n]),
        }
    }
    Ok(hash.finalize().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// The name of a file without its directory.
pub fn base(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The file and those it refers to, relative to its directory.
fn names(path: &Path, doc: &Doc) -> Vec<String> {
    let mut out = vec![base(path)];
    if !out[0].to_lowercase().ends_with(".zip") {
        out.extend(doc.references());
    }
    out
}

/// Writes the checksum file next to `path`. Returns its path and the files in it.
pub fn write(path: &Path, doc: &Doc, algorithm: Algorithm) -> Result<(PathBuf, Vec<String>), Fail> {
    let names = names(path, doc);
    let mut out = String::new();
    for n in &names {
        if n.contains(['\n', '\r']) {
            return Err(Fail::from("a file name with a line break"));
        }
        let hash = algorithm.digest(&path.with_file_name(n)).map_err(|e| Fail(format!("{n}: {e}")))?;
        let _ = writeln!(out, "{hash}  {n}");
    }
    let target = algorithm.file_of(path);
    std::fs::write(&target, out)?;
    Ok((target, names))
}

/// A name from a checksum file, if it is below the directory.
fn inside(name: &str) -> Option<String> {
    let name = if cfg!(windows) { name.replace('\\', "/") } else { name.to_owned() };
    if name.starts_with('/') || name.contains(':') {
        return None;
    }
    let mut out = Vec::new();
    for s in name.split('/') {
        match s {
            "" | "." => {}
            ".." => drop(out.pop()?),
            _ => out.push(s),
        }
    }
    Some(out.join("/"))
}

/// The checksum files next to `path`.
pub fn files(path: &Path) -> Vec<String> {
    Algorithm::ALL.into_iter().map(|a| a.file_of(path)).filter(|f| f.is_file()).map(|f| base(&f)).collect()
}

/// Checks every checksum file next to `path`. Returns the checksum files found, and what is wrong.
pub fn check(path: &Path, doc: &Doc) -> (Vec<String>, Vec<String>) {
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    for algorithm in Algorithm::ALL {
        let file = algorithm.file_of(path);
        if !file.is_file() {
            continue;
        }
        let title = base(&file);
        let mut wrong = |name: &str, what: &str| problems.push(format!("{name}: {what} ({title})"));
        found.push(title.clone());
        let raw = match std::fs::read(&file) {
            Ok(raw) => raw,
            Err(e) => {
                wrong(&title, &e.to_string());
                continue;
            }
        };
        let text = String::from_utf8_lossy(&raw);
        let mut listed = HashSet::new();
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            let parts = line.split_at_checked(algorithm.digits()).filter(|(h, _)| h.bytes().all(|b| b.is_ascii_hexdigit()));
            let parts = parts.and_then(|(h, rest)| Some((h, rest.strip_prefix("  ").or(rest.strip_prefix(" *"))?)));
            let Some((hash, written)) = parts.filter(|p| !p.1.is_empty()) else {
                wrong(&format!("line {}", i + 1), &format!("not a {} hash and a file name", algorithm.name()));
                continue;
            };
            let Some(name) = inside(written) else {
                wrong(written, "outside the directory: not checked");
                continue;
            };
            match algorithm.digest(&path.with_file_name(&name)) {
                Ok(h) if h.eq_ignore_ascii_case(hash) => {}
                Ok(_) => wrong(&name, "the checksum differs"),
                Err(_) => wrong(&name, "cannot be read"),
            }
            listed.insert(name);
        }
        for name in names(path, doc).iter().filter(|n| !listed.contains(*n)) {
            wrong(name, "has no checksum");
        }
    }
    (found, problems)
}
