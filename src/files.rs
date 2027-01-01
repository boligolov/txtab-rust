//! The files a document refers to: data, column files, SQL scripts.

use std::io::Read;
use std::path::{Path, PathBuf};

/// Where the files are that a `.txtab` refers to with `reference=`. Paths have `/` between segments and no `.` or `..`.
pub trait Files: Send + Sync {
    /// The bytes of a file; None when there is none or it cannot be read.
    fn read(&self, path: &str) -> Option<Vec<u8>>;

    /// The first `length` bytes of a file, all of them when it is shorter. Only a reader without the data needs it.
    fn start(&self, path: &str, length: usize) -> Option<Vec<u8>> {
        let mut all = self.read(path)?;
        all.truncate(length);
        Some(all)
    }

    /// The files below a directory (`""` is the top one), relative to it. Only a table stored by column needs it.
    fn list(&self, _directory: &str) -> Vec<String> {
        Vec::new()
    }
}

/// No access to files: each one is reported as not found.
pub struct NoFiles;

impl Files for NoFiles {
    fn read(&self, _: &str) -> Option<Vec<u8>> {
        None
    }
}

/// Files of a directory on a disk.
pub struct Directory(pub PathBuf);

impl Directory {
    fn at(&self, path: &str) -> PathBuf {
        path.split('/').filter(|s| !s.is_empty()).fold(self.0.clone(), |at, s| at.join(s))
    }
}

impl Files for Directory {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let path = self.at(path);
        path.is_file().then(|| std::fs::read(path).ok())?
    }

    fn start(&self, path: &str, length: usize) -> Option<Vec<u8>> {
        let path = self.at(path);
        let mut out = Vec::new();
        path.is_file().then(|| std::fs::File::open(path)?.take(length as u64).read_to_end(&mut out).map(|_| out)).and_then(Result::ok)
    }

    fn list(&self, directory: &str) -> Vec<String> {
        // column files are at most one directory deep
        fn walk(at: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) {
            for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
                let Ok(name) = e.file_name().into_string() else { continue };
                let (path, name) = (e.path(), format!("{prefix}{name}"));
                if path.is_file() {
                    out.push(name);
                } else if depth > 0 {
                    walk(&path, &format!("{name}/"), depth - 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.at(directory), "", 1, &mut out);
        out.sort();
        out
    }
}

/// `a/../b.csv` is `b.csv`, whether or not `a` exists.
pub(crate) fn resolve(reference: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for s in reference.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(s),
        }
    }
    out.join("/")
}

pub(crate) fn open(files: &dyn Files, reference: &str) -> Option<Vec<u8>> {
    if reference.ends_with('/') { None } else { files.read(&resolve(reference)) }
}
