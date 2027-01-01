use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroU32;
use std::sync::{LazyLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use hashbrown::HashTable;

/// Append-only string table: every string lives in one buffer, and a symbol is its 1-based index.
#[derive(Default)]
struct Interner {
    text: String,
    /// End offset in `text` of each interned string, so string `i` spans `ends[i - 1]..ends[i]`.
    ends: Vec<usize>,
    table: HashTable<NonZeroU32>,
    /// Randomly keyed so that attacker-chosen keys (e.g. JSON object keys) cannot be crafted to collide.
    hasher: RandomState,
}

fn span<'a>(text: &'a str, ends: &[usize], sym: NonZeroU32) -> &'a str {
    let i = sym.get() as usize - 1;
    let start = if i == 0 { 0 } else { ends[i - 1] };
    &text[start..ends[i]]
}

/// Byte-wise equality of `s` against the interned string, skipping the char-boundary checks of
/// slicing a `str`.
fn span_eq(text: &str, ends: &[usize], sym: NonZeroU32, s: &str) -> bool {
    let i = sym.get() as usize - 1;
    let start = if i == 0 { 0 } else { ends[i - 1] };
    text.as_bytes().get(start..ends[i]) == Some(s.as_bytes())
}

impl Interner {
    fn get(&self, s: &str) -> Option<NonZeroU32> {
        self.table
            .find(self.hasher.hash_one(s), |&sym| span_eq(&self.text, &self.ends, sym, s))
            .copied()
    }

    fn get_or_intern(&mut self, s: &str) -> NonZeroU32 {
        let Self {
            text,
            ends,
            table,
            hasher,
        } = self;
        let hash = hasher.hash_one(s);
        if let Some(&sym) = table.find(hash, |&sym| span_eq(text, ends, sym, s)) {
            return sym;
        }
        let sym = u32::try_from(ends.len())
            .ok()
            .and_then(|n| n.checked_add(1))
            .and_then(NonZeroU32::new)
            .expect("too many interned identifiers");
        text.push_str(s);
        ends.push(text.len());
        table.insert_unique(hash, sym, |&sym| hasher.hash_one(span(text, ends, sym)));
        sym
    }

    fn resolve(&self, sym: NonZeroU32) -> Option<&str> {
        (sym.get() as usize <= self.ends.len()).then(|| span(&self.text, &self.ends, sym))
    }
}

static STRING_INTERNER: LazyLock<RwLock<Interner>> = LazyLock::new(|| RwLock::new(Interner::default()));

// The interner is append-only, so a panic in an unrelated writer must not take down every later lookup.
fn interner_read() -> RwLockReadGuard<'static, Interner> {
    STRING_INTERNER.read().unwrap_or_else(PoisonError::into_inner)
}

fn interner_write() -> RwLockWriteGuard<'static, Interner> {
    STRING_INTERNER.write().unwrap_or_else(PoisonError::into_inner)
}

/// An interned string identifier for efficient storage and comparison.
///
/// Identifiers are stored in a global string interner, allowing fast equality
/// checks and reduced memory usage for frequently used strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ident(NonZeroU32);

impl Ident {
    /// Creates a new interned identifier from a string slice.
    ///
    /// If the string already exists in the interner, returns the existing identifier.
    pub fn new(s: &str) -> Self {
        // Read-lock fast path for the common repeat-lookup case, avoiding the write lock
        // `get_or_intern` always takes.
        if let Some(sym) = interner_read().get(s) {
            return Self(sym);
        }
        Self(interner_write().get_or_intern(s))
    }

    /// Returns the identifier for `s` only if it is already interned.
    pub fn lookup(s: &str) -> Option<Self> {
        interner_read().get(s).map(Self)
    }

    /// Orders two identifiers by their strings. `Ord` orders them by when they were interned.
    pub fn cmp_str(self, other: Self) -> std::cmp::Ordering {
        let interner = interner_read();
        interner.resolve(self.0).cmp(&interner.resolve(other.0))
    }

    /// Resolves the identifier and passes it to a callback function.
    ///
    /// Use this instead of `to_string()` when the string does not need to be owned.
    pub fn resolve_with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&str) -> R,
    {
        let interner = interner_read();
        let resolved = interner
            .resolve(self.0)
            .expect("identifier symbols come from the global interner");
        f(resolved)
    }
}

impl Default for Ident {
    fn default() -> Self {
        Ident::new("")
    }
}

impl From<&str> for Ident {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for Ident {
    fn from(s: String) -> Self {
        Self::new(&s)
    }
}

impl std::fmt::Display for Ident {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.resolve_with(|s| write!(f, "{}", s))
    }
}

#[cfg(feature = "ast-json")]
impl serde::Serialize for Ident {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Own the string so the interner lock is released before running external serializer code.
        self.to_string().serialize(serializer)
    }
}

#[cfg(feature = "ast-json")]
impl<'de> serde::Deserialize<'de> for Ident {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Ok(Ident::new(&s))
    }
}

/// Returns all interned strings currently in the global string interner.
pub fn all_symbols() -> Vec<String> {
    let interner = interner_read();
    (1..=interner.ends.len())
        .filter_map(|i| NonZeroU32::new(i as u32))
        .map(|sym| span(&interner.text, &interner.ends, sym).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ident_new_and_to_string() {
        let ident = Ident::new("hello");
        assert_eq!(ident.to_string(), "hello");
    }

    #[test]
    fn test_ident_from_str_and_string() {
        let ident1: Ident = "world".into();
        let ident2: Ident = String::from("world").into();
        assert_eq!(ident1, ident2);
        assert_eq!(ident1.to_string(), "world");
    }

    #[test]
    fn test_ident_display_trait() {
        let ident = Ident::new("display_test");
        let s = format!("{}", ident);
        assert_eq!(s, "display_test");
    }

    #[test]
    fn test_ident_resolve_with() {
        let ident = Ident::new("resolve");
        let len = ident.resolve_with(|s| s.len());
        assert_eq!(len, "resolve".len());
    }

    #[test]
    fn test_ident_distinguishes_empty_prefixes_and_unicode() {
        let names = ["", "a", "ab", "abc", "ba", "日本", "日"];
        let idents: Vec<Ident> = names.iter().map(|n| Ident::new(n)).collect();
        for (i, a) in idents.iter().enumerate() {
            assert_eq!(a.to_string(), names[i]);
            assert_eq!(Ident::lookup(names[i]), Some(*a));
            for (j, b) in idents.iter().enumerate() {
                assert_eq!(a == b, i == j);
            }
        }
        assert_eq!(Ident::lookup("not_interned_anywhere"), None);
    }

    #[cfg(feature = "ast-json")]
    #[test]
    fn test_ident_serde() {
        let ident = Ident::new("serde_test");
        let serialized = serde_json::to_string(&ident).unwrap();
        assert_eq!(serialized, "\"serde_test\"");
        let deserialized: Ident = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, ident);
    }
}
