//! Pluggable sync serializers: the mapping between a file's bytes and the item(s)
//! it serializes (design D24). A synced file is a *serialization* of items; the
//! serializer owns only the file boundary — parsing bytes into a [`SyncDoc`] and
//! rendering a [`SyncDoc`] back — never the stored knowledge, so one can be swapped
//! or added without risking data.
//!
//! One serializer ships: [`document`] — the whole file is one item's text
//! ([`DocumentSerializer`]). The `tasks` serializer is retired
//! ([`jkb_core::mount::RETIRED_SERIALIZERS`]): [`resolve`] refuses its name.
//!
//! The engine (`engine.rs`) owns everything DB-side: binding a file to its item and the
//! three-way comparison against the last-synced base. A serializer is a pure function over
//! bytes, so it is trivially testable and cannot corrupt the store.

mod document;

pub use document::DocumentSerializer;

use jkb_types::Error as TypeError;

use crate::{Error, Result};

/// A parsed file: the one item it serializes (none for a file the KB has lost).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncDoc {
    /// The item the file serializes.
    pub items: Vec<SyncItem>,
}

/// The item a file serializes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncItem {
    /// Identity within the file: empty for a whole-file document, which is bound to the bare
    /// `file://<path>` uri.
    pub local_id: String,
    /// Item kind: `document` for a file read from disk; the KB side keeps the bound item's own.
    pub kind: String,
    /// The whole file's text.
    pub content: String,
    /// Order within the file's namespace, stored as `placements.position` — a KB-side concern,
    /// never consulted when rendering the file.
    pub position: i64,
}

impl SyncItem {
    /// An item with the given identity, kind, and content, at position 0.
    #[must_use]
    pub fn new(local_id: impl Into<String>, kind: &str, content: impl Into<String>) -> Self {
        Self {
            local_id: local_id.into(),
            kind: kind.to_owned(),
            content: content.into(),
            position: 0,
        }
    }
}

/// A file-format serializer: parse bytes into a [`SyncDoc`] and render it back.
///
/// `Send + Sync` so a boxed serializer can cross into the writer thread.
pub trait SyncSerializer: Send + Sync {
    /// The stable name recorded on the mount/binding (`mounts.serializer`).
    fn name(&self) -> &'static str;

    /// Parse raw file bytes into the [`SyncDoc`] they represent.
    ///
    /// # Errors
    /// Returns a validation error if the bytes cannot be parsed for this format.
    fn parse(&self, bytes: &[u8]) -> Result<SyncDoc>;

    /// Render a [`SyncDoc`] back into file bytes. Must be idempotent:
    /// `render(parse(render(doc)))` equals `render(doc)`.
    ///
    /// # Errors
    /// Returns an error if the document cannot be rendered for this format.
    fn render(&self, doc: &SyncDoc) -> Result<Vec<u8>>;
}

/// The serializer names available in this build.
pub const AVAILABLE: &[&str] = &["document"];

/// Resolve a serializer by name, rejecting unknown names with an actionable error that
/// lists what *is* available (design D24: "unknown serializer rejected"), and a retired name
/// ([`jkb_core::mount::RETIRED_SERIALIZERS`]) with the retirement — never falling back to another.
///
/// # Errors
/// Returns a validation error if `name` is not a serializer in this build.
pub fn resolve(name: &str) -> Result<Box<dyn SyncSerializer>> {
    if name == "document" {
        return Ok(Box::new(DocumentSerializer));
    }
    let available = AVAILABLE.join(", ");
    Err(Error::Types(TypeError::Validation(
        match jkb_core::mount::retired(name) {
            Some(r) => format!(
                "the {name} serializer was retired on {}: {} (jkb task …). A mount or binding \
                 that still names it is unbound by jkb doctor --fix. Available: {available}",
                r.since,
                r.why.split(" (").next().unwrap_or(r.why),
            ),
            None => format!("unknown serializer `{name}`; available: {available}"),
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::resolve;

    fn refusal(name: &str) -> String {
        match resolve(name) {
            Ok(_) => panic!("`{name}` must not resolve"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn resolve_known_and_unknown() {
        assert_eq!(resolve("document").unwrap().name(), "document");
        let err = refusal("spec");
        assert!(err.contains("unknown serializer `spec`"), "{err}");
        assert!(err.ends_with("available: document"), "{err}");
    }

    #[test]
    fn resolve_refuses_a_retired_serializer_by_name() {
        let err = refusal("tasks");
        assert!(err.contains("retired"), "{err}");
        assert!(err.contains("jkb doctor --fix"), "{err}");
        assert!(err.contains("tasks are managed in jkb only"), "{err}");
        assert!(!err.contains("unknown serializer"), "{err}");
        assert!(err.ends_with("Available: document"), "{err}");
    }
}
