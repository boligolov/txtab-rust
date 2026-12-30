//! Keys and values of a line, in their order.

use indexmap::IndexMap;

/// The keys of a system line as they are written: `name=amount null=NA null=-`.
///
/// A key that may be repeated (`null`, `true`, `false`, `sql-type`) has all its values, any other has one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attrs {
    map: IndexMap<String, Vec<String>>,
}

impl Attrs {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value of a key; the last one, when it has several.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key)?.last().map(String::as_str)
    }

    /// All values of a key that may be repeated.
    pub fn all(&self, key: &str) -> &[String] {
        self.map.get(key).map_or(&[], Vec::as_slice)
    }

    pub fn has(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    /// Is a flag such as `required` set to 1?
    pub fn flag(&self, key: &str) -> bool {
        self.get(key) == Some("1")
    }

    /// Replaces the value of a key; a new key goes to the end.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.map.insert(key.into(), vec![value.into()]);
    }

    /// Adds one more value to a key.
    pub fn push(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.map.entry(key.into()).or_default().push(value.into());
    }

    pub fn set_all(&mut self, key: impl Into<String>, values: Vec<String>) {
        self.map.insert(key.into(), values);
    }

    pub fn remove(&mut self, key: &str) -> bool {
        self.map.shift_remove(key).is_some()
    }

    /// The same with one more key: `Attrs::new().with("name", "id").with("type", "long")`.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.push(key, value);
        self
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.map.iter().map(|(k, v)| (k.as_str(), v.as_slice()))
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for Attrs {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(items: I) -> Self {
        let mut out = Self::new();
        for (k, v) in items {
            out.push(k, v);
        }
        out
    }
}
