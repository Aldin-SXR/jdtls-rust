//! The source set of a bridge request, shared between requests while it is
//! unchanged and sent to the bridge as a difference from a set the bridge
//! already has.
//!
//! A request context used to own a copy of every source text and each bridge
//! call serialized all of them. `SourceFiles` shares one immutable map between
//! the contexts built from an unchanged workspace, so the connection can tell
//! by identity that the bridge already holds a set and send only its id, or
//! the files that differ from the closest set it holds.

use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, OnceLock, Weak};

#[derive(Default)]
struct Inner {
    map: HashMap<String, String>,
    fingerprint: OnceLock<u64>,
    /// The set this one was made from by [`SourceFiles::insert`], and the uris
    /// inserted since: the difference between the two without comparing them.
    origin: Option<(Weak<Inner>, Vec<String>)>,
}

impl Clone for Inner {
    fn clone(&self) -> Self {
        Inner { map: self.map.clone(), fingerprint: OnceLock::new(), origin: None }
    }
}

/// What one file adds to [`SourceFiles::fingerprint`].
fn entry_hash(uri: &str, text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

/// URI → source text. Cloning shares the map; mutation copies it first.
#[derive(Clone, Default)]
pub struct SourceFiles(Arc<Inner>);

impl SourceFiles {
    /// Set the text of `uri`, keeping the shared map when it already has that text.
    pub fn insert(&mut self, uri: String, text: String) -> Option<String> {
        if self.0.map.get(&uri) == Some(&text) {
            return Some(text);
        }
        let parent = (Arc::strong_count(&self.0) > 1).then(|| Arc::downgrade(&self.0));
        let fingerprint = self.0.fingerprint.get().copied();
        let inner = Arc::make_mut(&mut self.0);
        // A sum over the entries: it follows the change without visiting the others.
        inner.fingerprint = fingerprint
            .map(|sum| match inner.map.get(&uri) {
                Some(replaced) => sum.wrapping_sub(entry_hash(&uri, replaced)),
                None => sum.wrapping_add(1),
            })
            .map(|sum| OnceLock::from(sum.wrapping_add(entry_hash(&uri, &text))))
            .unwrap_or_default();
        match parent {
            Some(parent) => inner.origin = Some((parent, vec![uri.clone()])),
            None => {
                if let Some((_, inserted)) = &mut inner.origin {
                    if !inserted.contains(&uri) {
                        inserted.push(uri.clone());
                    }
                }
            }
        }
        inner.map.insert(uri, text)
    }

    /// The uris whose texts differ from those of `base`, when this set was made
    /// from `base` by [`Self::insert`] alone (the two then have the same uris).
    fn inserted_since(&self, base: &SourceFiles) -> Option<&Vec<String>> {
        let (parent, inserted) = self.0.origin.as_ref()?;
        // `parent` keeps the allocation it points to from being used again.
        std::ptr::eq(parent.as_ptr(), Arc::as_ptr(&base.0)).then_some(inserted)
    }

    /// Order-independent hash of the uris and texts, computed once per set.
    pub fn fingerprint(&self) -> u64 {
        *self.0.fingerprint.get_or_init(|| {
            let mut sum = self.0.map.len() as u64;
            for (uri, text) in &self.0.map {
                sum = sum.wrapping_add(entry_hash(uri, text));
            }
            sum
        })
    }

    pub fn into_map(self) -> HashMap<String, String> {
        match Arc::try_unwrap(self.0) {
            Ok(inner) => inner.map,
            Err(shared) => shared.map.clone(),
        }
    }

    fn same_set(&self, other: &SourceFiles) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Deref for SourceFiles {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0.map
    }
}

impl DerefMut for SourceFiles {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let inner = Arc::make_mut(&mut self.0);
        inner.fingerprint = OnceLock::new();
        // Any change may follow: what was inserted is no longer the difference.
        inner.origin = None;
        &mut inner.map
    }
}

impl std::fmt::Debug for SourceFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SourceFiles({} files)", self.0.map.len())
    }
}

impl PartialEq for SourceFiles {
    fn eq(&self, other: &Self) -> bool {
        self.same_set(other) || self.0.map == other.0.map
    }
}

impl From<HashMap<String, String>> for SourceFiles {
    fn from(map: HashMap<String, String>) -> Self {
        SourceFiles(Arc::new(Inner { map, fingerprint: OnceLock::new(), origin: None }))
    }
}

impl From<SourceFiles> for HashMap<String, String> {
    fn from(files: SourceFiles) -> Self {
        files.into_map()
    }
}

impl FromIterator<(String, String)> for SourceFiles {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        iter.into_iter().collect::<HashMap<_, _>>().into()
    }
}

impl IntoIterator for SourceFiles {
    type Item = (String, String);
    type IntoIter = std::collections::hash_map::IntoIter<String, String>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_map().into_iter()
    }
}

impl<'a> IntoIterator for &'a SourceFiles {
    type Item = (&'a String, &'a String);
    type IntoIter = std::collections::hash_map::Iter<'a, String, String>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.map.iter()
    }
}

// ── Wire form ────────────────────────────────────────────────────────────────

/// Source sets the bridge holds for one connection, as the client knows them.
/// The client names each set and says which ones the bridge may forget, so both
/// sides hold the same sets without a protocol round trip.
pub struct SyncState {
    next_id: u64,
    /// Sets the bridge holds, oldest first.
    sent: VecDeque<(u64, SourceFiles)>,
    /// The bridge may hold sets this end no longer knows: the next set sent
    /// tells it to forget them all.
    reset: bool,
}

/// Sets kept per connection: the contexts of a few projects and scopes, plus
/// the revision before an edit.
const RETAINED_SETS: usize = 8;
/// Recent sets compared with a new one to find the smallest difference.
const BASE_CANDIDATES: usize = 3;

impl Default for SyncState {
    fn default() -> Self {
        SyncState { next_id: 1, sent: VecDeque::new(), reset: false }
    }
}

thread_local! {
    static SYNC: RefCell<Option<SyncState>> = const { RefCell::new(None) };
}

impl SyncState {
    /// Serialize `value` with its source sets encoded against this connection's
    /// state. On failure the state is unchanged apart from set ids already
    /// assigned, which are then never referenced.
    pub fn serialize<T: Serialize>(&mut self, value: &T) -> serde_json::Result<String> {
        let state = std::mem::take(self);
        SYNC.with(|slot| *slot.borrow_mut() = Some(state));
        let result = serde_json::to_string(value);
        let state = SYNC.with(|slot| slot.borrow_mut().take()).unwrap_or_default();
        *self = state;
        if result.is_err() {
            // The bridge never saw the sets announced by the failed message.
            self.reset();
        }
        result
    }

    /// Forget what the bridge holds (it disagreed, or a message was lost):
    /// the next set is sent whole and the bridge starts over with it.
    pub fn reset(&mut self) {
        self.sent.clear();
        self.reset = true;
    }

    fn encode<S: Serializer>(&mut self, files: &SourceFiles, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(index) = self.sent.iter().position(|(_, sent)| sent.same_set(files)) {
            let entry = self.sent.remove(index).expect("index in range");
            let id = entry.0;
            self.sent.push_back(entry);
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("$ref", &id)?;
            return map.end();
        }
        // The set it was made from, or the closest of the most recent sets.
        let mut best: Option<(usize, Vec<&String>, Vec<String>)> = self.sent.iter().enumerate()
            .find_map(|(index, (_, sent))| Some((index, files.inserted_since(sent)?.iter().collect(), Vec::new())));
        let candidates = if best.is_some() { 0 } else { BASE_CANDIDATES };
        for index in (0..self.sent.len()).rev().take(candidates) {
            let base = &self.sent[index].1;
            let limit = best.as_ref().map_or(usize::MAX, |(_, set, del)| set.len() + del.len());
            let mut changed = Vec::new();
            let mut removed = Vec::new();
            for (uri, text) in files.iter() {
                if base.get(uri) != Some(text) {
                    changed.push(uri);
                    if changed.len() >= limit {
                        break;
                    }
                }
            }
            if changed.len() < limit && base.len() + changed.len() > files.len() {
                removed.extend(base.keys().filter(|uri| !files.contains_key(*uri)).cloned());
            }
            if changed.len() + removed.len() < limit {
                let exact = changed.is_empty() && removed.is_empty();
                best = Some((index, changed, removed));
                if exact {
                    break;
                }
            }
        }
        if let Some((index, changed, removed)) = &best {
            if changed.is_empty() && removed.is_empty() {
                // Equal content under a new identity: remember the identity.
                let (id, _) = self.sent.remove(*index).expect("index in range");
                self.sent.push_back((id, files.clone()));
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("$ref", &id)?;
                return map.end();
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut dropped = Vec::new();
        let base = best.filter(|(_, changed, removed)| (changed.len() + removed.len()) * 2 <= files.len())
            .map(|(index, changed, removed)| (self.sent[index].0, changed, removed));
        while self.sent.len() >= RETAINED_SETS {
            // Never the base of this message.
            let victim = self.sent.iter().position(|(sent, _)| base.as_ref().is_none_or(|(base, _, _)| base != sent))
                .expect("more sets than one base");
            dropped.push(self.sent.remove(victim).expect("index in range").0);
        }
        let mut map = serializer.serialize_map(None)?;
        if std::mem::take(&mut self.reset) {
            map.serialize_entry("$reset", &true)?;
        }
        map.serialize_entry("$id", &id)?;
        match &base {
            Some((base, changed, removed)) => {
                map.serialize_entry("$base", base)?;
                map.serialize_entry("$set", &Texts(files, changed))?;
                if !removed.is_empty() {
                    map.serialize_entry("$del", removed)?;
                }
            }
            None => map.serialize_entry("$full", &**files)?,
        }
        if !dropped.is_empty() {
            map.serialize_entry("$drop", &dropped)?;
        }
        self.sent.push_back((id, files.clone()));
        map.end()
    }
}

struct Texts<'a>(&'a SourceFiles, &'a [&'a String]);

impl Serialize for Texts<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.1.len()))?;
        for uri in self.1 {
            map.serialize_entry(uri, &self.0[*uri])?;
        }
        map.end()
    }
}

impl Serialize for SourceFiles {
    /// Inside [`SyncState::serialize`] the set is encoded against the
    /// connection's state; anywhere else it is a plain uri → text object.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let state = SYNC.with(|slot| slot.borrow_mut().take());
        match state {
            Some(mut state) => {
                let result = state.encode(self, serializer);
                SYNC.with(|slot| *slot.borrow_mut() = Some(state));
                result
            }
            None => self.0.map.serialize(serializer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct Message {
        files: SourceFiles,
    }

    fn files(entries: &[(&str, &str)]) -> SourceFiles {
        entries.iter().map(|(uri, text)| ((*uri).to_owned(), (*text).to_owned())).collect()
    }

    fn send(state: &mut SyncState, files: &SourceFiles) -> serde_json::Value {
        let line = state.serialize(&Message { files: files.clone() }).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["files"].clone()
    }

    #[test]
    fn sends_a_set_once_then_its_id_then_differences() {
        let mut state = SyncState::default();
        let all = [("a", "1"), ("b", "2"), ("c", "3"), ("d", "4"), ("e", "5"), ("f", "6")];
        let first = files(&all);
        assert_eq!(send(&mut state, &first), serde_json::json!({"$id": 1,
            "$full": {"a": "1", "b": "2", "c": "3", "d": "4", "e": "5", "f": "6"}}));
        assert_eq!(send(&mut state, &first), serde_json::json!({"$ref": 1}));
        // Equal content under another identity is the same set.
        assert_eq!(send(&mut state, &files(&all)), serde_json::json!({"$ref": 1}));
        let mut edited = first.clone();
        edited.insert("b".into(), "two".into());
        edited.remove("d");
        assert_eq!(send(&mut state, &edited), serde_json::json!({"$id": 2, "$base": 1, "$set": {"b": "two"}, "$del": ["d"]}));
        // Returning to the first text refers to the set the bridge still holds.
        assert_eq!(send(&mut state, &first), serde_json::json!({"$ref": 1}));
    }

    #[test]
    fn a_set_that_differs_in_most_files_is_sent_whole() {
        let mut state = SyncState::default();
        send(&mut state, &files(&[("a", "1"), ("b", "2"), ("c", "3")]));
        let sent = send(&mut state, &files(&[("a", "1"), ("b", "two"), ("c", "three")]));
        assert_eq!(sent, serde_json::json!({"$id": 2, "$full": {"a": "1", "b": "two", "c": "three"}}));
    }

    #[test]
    fn unrelated_sets_are_sent_whole_and_old_sets_are_dropped() {
        let mut state = SyncState::default();
        for index in 0..RETAINED_SETS {
            let text = index.to_string();
            send(&mut state, &files(&[("a", text.as_str())]));
        }
        let sent = send(&mut state, &files(&[("x", "1"), ("y", "2")]));
        assert_eq!(sent["$full"], serde_json::json!({"x": "1", "y": "2"}));
        assert_eq!(sent["$drop"], serde_json::json!([1]));
    }

    #[test]
    fn a_reset_sends_the_next_set_whole() {
        let mut state = SyncState::default();
        let first = files(&[("a", "1"), ("b", "2")]);
        send(&mut state, &first);
        state.reset();
        assert_eq!(send(&mut state, &first), serde_json::json!({"$reset": true, "$id": 2, "$full": {"a": "1", "b": "2"}}));
        assert_eq!(send(&mut state, &first), serde_json::json!({"$ref": 2}));
    }

    #[test]
    fn plain_serialization_outside_a_connection() {
        let value = serde_json::to_value(files(&[("a", "1")])).unwrap();
        assert_eq!(value, serde_json::json!({"a": "1"}));
    }

    #[test]
    fn a_set_made_by_insert_is_sent_as_what_was_inserted() {
        let mut state = SyncState::default();
        let first = files(&[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4"), ("e", "5"), ("f", "6")]);
        send(&mut state, &first);
        let mut edited = first.clone();
        edited.insert("b".into(), "two".into());
        assert_eq!(edited.inserted_since(&first), Some(&vec!["b".to_owned()]));
        assert_eq!(send(&mut state, &edited), serde_json::json!({"$id": 2, "$base": 1, "$set": {"b": "two"}}));
        // Inserted into again before it is sent: still the difference from the first.
        let mut twice = first.clone();
        twice.insert("b".into(), "II".into());
        twice.insert("c".into(), "III".into());
        twice.insert("b".into(), "ii".into());
        assert_eq!(twice.inserted_since(&first), Some(&vec!["b".to_owned(), "c".to_owned()]));
        assert_eq!(send(&mut state, &twice), serde_json::json!({"$id": 3, "$base": 1, "$set": {"b": "ii", "c": "III"}}));
        // Any other change, and the sets are compared as before.
        let mut removed = edited.clone();
        removed.insert("a".into(), "one".into());
        removed.remove("d");
        assert_eq!(removed.inserted_since(&edited), None);
        assert_eq!(send(&mut state, &removed), serde_json::json!({"$id": 4, "$base": 2, "$set": {"a": "one"}, "$del": ["d"]}));
    }

    #[test]
    fn the_fingerprint_follows_inserts() {
        let first = files(&[("a", "1"), ("b", "2")]);
        first.fingerprint();
        let mut edited = first.clone();
        edited.insert("b".into(), "two".into());
        edited.insert("c".into(), "3".into());
        assert_eq!(edited.fingerprint(), files(&[("a", "1"), ("b", "two"), ("c", "3")]).fingerprint());
        assert_ne!(edited.fingerprint(), first.fingerprint());
        edited.insert("b".into(), "2".into());
        edited.remove("c");
        assert_eq!(edited.fingerprint(), first.fingerprint());
    }

    #[test]
    fn insert_of_the_same_text_keeps_the_shared_set() {
        let first = files(&[("a", "1")]);
        let mut second = first.clone();
        second.insert("a".into(), "1".into());
        assert!(first.same_set(&second));
        second.insert("a".into(), "2".into());
        assert!(!first.same_set(&second));
        assert_eq!(first["a"], "1");
    }
}
