//! Text Tables (`.txtab`): CSV that describes itself.
//!
//! ```
//! let doc = txtab::parse(b"# texttables=1\n# table name=orders\n# column name=amount type=decimal unit=USD\nid;amount\n1;500.00\n2;\n");
//! assert!(doc.verified());
//! let orders = doc.table("orders").unwrap();
//! assert_eq!(orders.column("amount").unwrap().attrs.get("unit"), Some("USD"));
//! assert_eq!(orders.records[1], [Some("2".into()), None]);
//! ```

mod archive;
mod attrs;
mod check;
mod copy;
pub mod ddl;
mod describe;
mod document;
mod edit;
mod error;
mod ext;
mod files;
mod model;
mod num;
mod parse;
mod reader;
mod types;
mod vocab;
mod write;

pub use attrs::Attrs;
pub use copy::CopiedLines;
pub use describe::{describe, describe_table, identifier};
pub use document::markdown;
pub use edit::{Changes, EditError, EditTable, Editor, Row};
pub use error::{Diagnostic, Severity};
pub use files::{Directory, Files, NoFiles};
pub use indexmap::IndexMap;
pub use model::{Column, Doc, ForeignKey, Note, Parsed, Record, Sql, SqlSource, Table};
pub use reader::{EXTENSIONS, Reader, load, parse, peek};
pub use types::Type;
pub use write::{NewTable, Rows, WriteError, Writer, write, write_file};
