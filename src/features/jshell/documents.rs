//! `JshDocumentManager`: the open scripts, each backed by a hidden Java
//! document that holds its wrapped source.

use super::snippets::{wrap, Wrapped, SCRATCHPAD_CLASS_NAME};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tower_lsp::lsp_types::{Position, Range, TextDocumentContentChangeEvent, Url};

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct Document {
    pub class_name: String,
    /// The hidden Java document.
    pub synthetic: Url,
    /// The source folder it belongs to.
    pub folder: PathBuf,
    text: String,
    pub wrapped: Wrapped,
}

/// `JsonRpcHelpers.toOffset`: `None` when the line does not exist; the
/// character is not checked against the length of the line.
fn offset_at(text: &str, position: Position) -> Option<usize> {
    let mut offset = 0;
    for _ in 0..position.line {
        let rest = &text[offset..];
        let end = rest.find(['\n', '\r'])?;
        offset += end + if rest[end..].starts_with("\r\n") { 2 } else { 1 };
    }
    let mut left = position.character as usize;
    for (i, c) in text[offset..].char_indices() {
        if left == 0 {
            return Some(offset + i);
        }
        left = left.checked_sub(c.len_utf16())?;
    }
    (left == 0).then_some(text.len())
}

fn position_at(text: &str, offset: usize) -> Position {
    let before = &text[..offset];
    let mut line = 0;
    let mut start = 0;
    let bytes = before.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' || (*b == b'\r' && text.as_bytes().get(i + 1) != Some(&b'\n')) {
            line += 1;
            start = i + 1;
        }
    }
    Position::new(line, before[start..].encode_utf16().count() as u32)
}

impl Document {
    fn new(text: String, folder: &Path) -> Option<Self> {
        let class_name = format!("{SCRATCHPAD_CLASS_NAME}_{}", COUNTER.fetch_add(1, Ordering::Relaxed) + 1);
        // The file must be named after its public class.
        let synthetic = Url::from_file_path(folder.join(format!("{class_name}.java"))).ok()?;
        let wrapped = wrap(&text, &class_name);
        Some(Self { class_name, synthetic, folder: folder.to_owned(), text, wrapped })
    }

    fn apply_changes(&mut self, changes: &[TextDocumentContentChangeEvent]) {
        for change in changes {
            let Some(range) = change.range else {
                self.text = change.text.clone();
                continue;
            };
            let (Some(start), Some(end)) = (offset_at(&self.text, range.start), offset_at(&self.text, range.end)) else {
                tracing::warn!(?range, "Failed to apply .jsh document changes");
                break;
            };
            self.text.replace_range(start..end.max(start), &change.text);
        }
        self.wrapped = wrap(&self.text, &self.class_name);
    }

    /// The position in the wrapped source of a position in the script.
    pub fn to_synthetic(&self, position: Position) -> Option<Position> {
        let offset = self.wrapped.to_synthetic(offset_at(&self.text, position)?)?;
        Some(position_at(&self.wrapped.source, offset))
    }

    /// `toOriginalPosition`; `None` inside generated text.
    pub fn to_original(&self, position: Position) -> Option<Position> {
        let offset = self.wrapped.to_original(offset_at(&self.wrapped.source, position)?)?;
        Some(position_at(&self.text, offset))
    }

    /// `toOriginalRange`.
    pub fn to_original_range(&self, range: Range) -> Option<Range> {
        let start = self.to_original(range.start)?;
        let end = self.wrapped.to_original_end(offset_at(&self.wrapped.source, range.end)?)?;
        Some(Range::new(start, position_at(&self.text, end)))
    }

    /// [`Self::to_original_range`] of an LSP `Range` in JSON.
    pub fn json_range(&self, range: &Value) -> Option<Value> {
        let range = self.to_original_range(serde_json::from_value(range.clone()).ok()?)?;
        Some(json!(range))
    }
}

#[derive(Default)]
pub struct Manager {
    documents: HashMap<String, Document>,
    /// Texts of scripts that could not be opened yet.
    pending: HashMap<String, String>,
}

impl Manager {
    /// Opens (or reopens) a script in `folder`; without a source folder its
    /// text is kept for the next attempt. Returns the document it replaces.
    pub fn did_open(&mut self, uri: &str, text: String, folder: Option<&Path>) -> Option<Document> {
        match folder.and_then(|folder| Document::new(text.clone(), folder)) {
            Some(document) => {
                self.pending.remove(uri);
                self.documents.insert(uri.to_owned(), document)
            }
            None => {
                tracing::error!("Could not find a source package fragment to host .jsh scratchpad for {uri}");
                self.pending.insert(uri.to_owned(), text);
                None
            }
        }
    }

    /// Applies changes. A script that is not open is opened first, with the
    /// text its failed `didOpen` had.
    pub fn did_change(&mut self, uri: &str, changes: &[TextDocumentContentChangeEvent], folder: Option<&Path>) {
        if !self.documents.contains_key(uri) {
            let text = self.pending.get(uri).cloned().unwrap_or_default();
            self.did_open(uri, text, folder);
        }
        if let Some(document) = self.documents.get_mut(uri) {
            document.apply_changes(changes);
        }
    }

    pub fn did_close(&mut self, uri: &str) -> Option<Document> {
        self.pending.remove(uri);
        self.documents.remove(uri)
    }

    /// Moves a script to another source folder (its project was imported after it was opened).
    pub fn rehost(&mut self, uri: &str, folder: &Path) -> Option<Document> {
        let text = self.documents.get(uri).filter(|d| d.folder != folder)?.text.clone();
        self.did_open(uri, text, Some(folder))
    }

    pub fn get(&self, uri: &str) -> Option<&Document> {
        self.documents.get(uri)
    }

    pub fn is_known(&self, uri: &str) -> bool {
        self.documents.contains_key(uri) || self.pending.contains_key(uri)
    }

    /// `findUri`: the script behind a hidden document.
    pub fn find_uri(&self, synthetic: &Url) -> Option<(&str, &Document)> {
        self.documents.iter().find(|(_, d)| d.synthetic == *synthetic).map(|(uri, d)| (uri.as_str(), d))
    }
}
