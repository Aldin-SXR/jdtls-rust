use crate::analysis::syntax::parser::JavaParser;
use crate::handlers::text_document::pos_to_char;
use dashmap::DashMap;
use tower_lsp::lsp_types::{TextDocumentContentChangeEvent, Url};
use ropey::Rope;
use std::sync::{Arc, Mutex};
use tree_sitter::Tree;

/// Reads a source file like Eclipse does: decoded with the project encoding (UTF-8), where
/// malformed bytes (for example the ISO-8859-1 sources inside `junit-3.8.1-sources.jar`) become
/// U+FFFD instead of making the whole file unreadable.
pub fn read_source_file(path: &std::path::Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// The syntax tree of one text of a document. It is parsed when something
/// reads it: while a document is typed in, most of its texts are replaced by
/// the next before anything does, and an edit does not wait for a parse.
#[derive(Clone, Default)]
struct SyntaxTree(Arc<std::sync::OnceLock<Option<Arc<Tree>>>>);

/// All state associated with one document known to the server.
#[derive(Clone)]
pub struct FileState {
    pub uri: Url,
    pub content: Rope,
    pub version: i32,
    pub language_id: String,
    /// The tree-sitter tree of `content` (see [`FileState::tree`]).
    tree: SyntaxTree,
    /// `true` when the client opened the document (`didOpen`); `false` for
    /// workspace files loaded from disk on demand.
    pub open: bool,
}

impl FileState {
    pub fn content_string(&self) -> String {
        self.content.to_string()
    }

    /// The tree-sitter tree of the document's text, parsed on the first call.
    pub fn tree(&self) -> Option<Arc<Tree>> {
        thread_local! {
            static PARSER: std::cell::RefCell<JavaParser> = std::cell::RefCell::new(JavaParser::new());
        }
        self.tree.0
            .get_or_init(|| PARSER.with(|parser| parser.borrow_mut().parse_fresh(&self.content.to_string())).map(Arc::new))
            .clone()
    }
}

/// Thread-safe registry of documents.
///
/// Two layers:
/// * documents opened by the client — authoritative, and may be *virtual*
///   (no backing file: `untitled:`, `inmemory://`, or a nonexistent path);
/// * workspace `.java` files discovered by project import, read from disk
///   lazily and refreshed when the client reports file changes.
pub struct DocumentStore {
    files: Arc<DashMap<Url, FileState>>,
    /// Known workspace source files (from project import).
    workspace: Arc<DashMap<Url, ()>>,
    /// CoreASTProvider's active Java element; closing a buffer does not clear it.
    active_java_uri: Mutex<Option<Url>>,
    /// `BaseDocumentLifeCycleHandler.documentVersions`: the client's version
    /// of each open document (`didOpen`/`didChange`), removed on `didClose`.
    document_versions: DashMap<Url, i32>,
    source_paths: Mutex<SourcePaths>,
    /// Changes whenever a document's text, the set of documents or a source
    /// path may have changed (see [`DocumentStore::generation`]).
    generation: std::sync::atomic::AtomicU64,
    /// Changes with `generation`, except when only the text of a document was
    /// edited (see [`DocumentStore::structure`]).
    structure: std::sync::atomic::AtomicU64,
    text_edits: Mutex<TextEdits>,
    /// [`DocumentStore::all_contents`] of the generation it was built for.
    contents: Mutex<Option<(u64, Arc<std::collections::HashMap<String, String>>)>>,
}

/// The latest edits of document texts, each with the generation it ended at.
#[derive(Default)]
struct TextEdits {
    /// Edits that ended at or before this generation are no longer listed.
    floor: u64,
    edits: std::collections::VecDeque<(u64, Url)>,
}

/// Edits listed: a request rarely follows more than a few of them.
const LISTED_TEXT_EDITS: usize = 32;

#[derive(Default)]
struct SourcePaths {
    generation: u64,
    paths: std::collections::HashMap<Url, std::path::PathBuf>,
}

#[cfg(all(test, unix))]
mod source_path_cache_tests {
    use super::*;

    #[test]
    fn filesystem_events_refresh_paths_for_retargeted_source_aliases() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        for path in [&first, &second] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("A.java"), "class A {}\n").unwrap();
        }
        let alias = directory.path().join("linked");
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let uri = Url::from_file_path(alias.join("A.java")).unwrap();
        let store = DocumentStore::new();
        store.set_workspace_files([uri.clone()]);
        assert_eq!(store.canonical_source_path(&uri), Some(first.join("A.java")));
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&second, &alias).unwrap();
        // The same URI can now belong to a different project. A folder-level
        // watcher event must invalidate descendants, including open buffers.
        store.invalidate_source_paths();
        assert_eq!(store.canonical_source_path(&uri), Some(second.join("A.java")));
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        store.invalidate_disk(&uri);
        assert_eq!(store.canonical_source_path(&uri), Some(first.join("A.java")));
    }

    #[test]
    fn source_paths_are_refreshed_when_a_document_is_reopened() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("First.java");
        let second = directory.path().join("Second.java");
        std::fs::write(&first, "class A {}\n").unwrap();
        std::fs::write(&second, "class A {}\n").unwrap();
        let alias = directory.path().join("A.java");
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let uri = Url::from_file_path(&alias).unwrap();
        let store = DocumentStore::new();
        let mut parser = JavaParser::new();
        store.open(uri.clone(), "java".into(), 1, "class A {}\n".into(), &mut parser);
        assert_eq!(store.canonical_source_path(&uri), Some(first));
        store.close(&uri);
        std::fs::remove_file(alias).unwrap();
        std::os::unix::fs::symlink(&second, uri.to_file_path().unwrap()).unwrap();
        store.open(uri.clone(), "java".into(), 2, "class A {}\n".into(), &mut parser);
        assert_eq!(store.canonical_source_path(&uri), Some(second));
    }
}

/// `BaseDocumentLifeCycleHandler.DocumentMonitor`: detects that a document
/// changed while a request was being computed.
pub struct DocumentMonitor<'a> {
    store: &'a DocumentStore,
    uri: Url,
    initial_version: Option<i32>,
}

impl DocumentMonitor<'_> {
    /// `true` if the document has changed since the creation of this monitor.
    /// A document that is not open (no version before and now) is assumed not
    /// to have changed.
    pub fn has_changed(&self) -> bool {
        self.initial_version != self.store.document_version(&self.uri)
    }

    /// `checkChanged()`: a `ContentModified` response error if the document
    /// [`has_changed`](Self::has_changed).
    pub fn check_changed(&self) -> Result<(), tower_lsp::jsonrpc::Error> {
        if self.has_changed() {
            return Err(tower_lsp::jsonrpc::Error {
                code: tower_lsp::jsonrpc::ErrorCode::ServerError(-32801),
                message: "Document changed, request invalid".into(),
                data: None,
            });
        }
        Ok(())
    }
}

impl DocumentStore {
    /// `new DocumentMonitor(uri)`.
    pub fn monitor(&self, uri: &Url) -> DocumentMonitor<'_> {
        DocumentMonitor { store: self, uri: uri.clone(), initial_version: self.document_version(uri) }
    }

    fn document_version(&self, uri: &Url) -> Option<i32> {
        self.document_versions.get(uri).map(|v| *v)
    }

    pub fn new() -> Self {
        Self {
            files: Arc::new(DashMap::new()),
            workspace: Arc::new(DashMap::new()),
            active_java_uri: Mutex::new(None),
            document_versions: DashMap::new(),
            source_paths: Mutex::new(SourcePaths::default()),
            generation: std::sync::atomic::AtomicU64::new(0),
            structure: std::sync::atomic::AtomicU64::new(0),
            text_edits: Mutex::new(TextEdits::default()),
            contents: Mutex::new(None),
        }
    }

    /// A counter that differs between two calls whenever the documents may
    /// have changed in between. Data derived from the store can be reused
    /// while the generation read *before* deriving it is still current.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// A counter that stays the same while the set of documents and their
    /// source paths do: between two generations with the same structure only
    /// texts were edited, and [`Self::text_edits_since`] may say which.
    pub fn structure(&self) -> u64 {
        self.structure.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Mutators call this before and after changing the documents: a reader
    /// that started in between holds a generation that is no longer current.
    fn touch(&self) {
        // First, so that whoever reads the new generation reads the new structure.
        self.structure.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// [`Self::touch`] before an edit of a document's text.
    fn begin_text_edit(&self) {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// [`Self::touch`] after an edit of the text of `uri`.
    fn end_text_edit(&self, uri: &Url) {
        let mut log = self.text_edits.lock().unwrap_or_else(|error| error.into_inner());
        // Under the lock: whoever reads the new generation finds the edit listed.
        let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        if log.edits.len() == LISTED_TEXT_EDITS {
            if let Some((dropped, _)) = log.edits.pop_front() {
                log.floor = dropped;
            }
        }
        log.edits.push_back((generation, uri.clone()));
    }

    /// The documents whose text was edited after `generation`, unless edits
    /// that old are no longer listed. Says nothing about other changes: those
    /// show in [`Self::structure`].
    pub fn text_edits_since(&self, generation: u64) -> Option<Vec<Url>> {
        let log = self.text_edits.lock().unwrap_or_else(|error| error.into_inner());
        if generation < log.floor {
            return None;
        }
        let mut uris: Vec<Url> = Vec::new();
        for (ended, uri) in &log.edits {
            if *ended > generation && !uris.contains(uri) {
                uris.push(uri.clone());
            }
        }
        Some(uris)
    }

    /// Resolve filesystem aliases once while a source remains unchanged.
    /// Lifecycle and resource events invalidate this data independently of
    /// compiler snapshots; ownership is still computed from the current model.
    pub fn canonical_source_path(&self, uri: &Url) -> Option<std::path::PathBuf> {
        if !self.files.contains_key(uri) && !self.workspace.contains_key(uri) {
            return crate::project::uri_to_path(uri);
        }
        loop {
            let generation = {
                let cache = self.source_paths.lock().unwrap_or_else(|error| error.into_inner());
                if let Some(path) = cache.paths.get(uri) { return Some(path.clone()); }
                cache.generation
            };
            let path = crate::project::uri_to_path(uri)?;
            let mut cache = self.source_paths.lock().unwrap_or_else(|error| error.into_inner());
            if cache.generation != generation { continue; }
            cache.paths.insert(uri.clone(), path.clone());
            return Some(path);
        }
    }

    pub fn invalidate_source_paths(&self) {
        self.touch();
        let mut cache = self.source_paths.lock().unwrap_or_else(|error| error.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.paths.clear();
    }

    fn invalidate_source_path(&self, uri: &Url) {
        self.touch();
        self.forget_source_path(uri);
    }

    fn forget_source_path(&self, uri: &Url) {
        let mut cache = self.source_paths.lock().unwrap_or_else(|error| error.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.paths.remove(uri);
    }

    pub fn set_active_java_uri(&self, uri: &Url) {
        *self.active_java_uri.lock().unwrap_or_else(|e| e.into_inner()) = Some(uri.clone());
    }

    pub fn is_active_java_uri(&self, uri: &Url) -> bool {
        self.active_java_uri.lock().unwrap_or_else(|e| e.into_inner()).as_ref() == Some(uri)
    }

    pub fn open(&self, uri: Url, language_id: String, version: i32, text: String, _parser: &mut JavaParser) {
        self.invalidate_source_path(&uri);
        self.document_versions.insert(uri.clone(), version);
        let rope = Rope::from_str(&text);
        if self.files.get(&uri).is_some_and(|s| s.open) {
            tracing::debug!("Re-opening already-tracked document: {}", uri);
        }
        self.files.insert(uri.clone(), FileState {
            uri,
            content: rope,
            version,
            language_id,
            tree: SyntaxTree::default(),
            open: true,
        });
        self.touch();
    }

    /// Close a client document.  Workspace files fall back to their disk
    /// content; virtual documents are forgotten.
    pub fn close(&self, uri: &Url) {
        self.invalidate_source_path(uri);
        self.document_versions.remove(uri);
        self.files.remove(uri);
        if self.workspace.contains_key(uri) {
            self.load_from_disk(uri);
        }
        self.touch();
    }

    /// Forget a document entirely (file deleted).
    pub fn remove(&self, uri: &Url) {
        self.invalidate_source_path(uri);
        self.files.remove(uri);
        self.workspace.remove(uri);
        self.touch();
    }

    /// The workspace files at or below `uri`, in URI order.
    pub fn workspace_files_under(&self, uri: &Url) -> Vec<Url> {
        let path = uri.to_file_path().ok();
        let mut files: Vec<Url> = self
            .workspace
            .iter()
            .map(|e| e.key().clone())
            .filter(|candidate| {
                candidate == uri || path.as_ref().is_some_and(|root| candidate.to_file_path().is_ok_and(|p| p.starts_with(root)))
            })
            .collect();
        files.sort();
        files
    }

    /// A saved file or directory was deleted. Forget the disk-backed units
    /// below it, preserving working copies until the client closes them.
    pub fn remove_workspace_path(&self, uri: &Url) {
        self.invalidate_source_paths();
        let path = uri.to_file_path().ok();
        let removed: Vec<Url> = self.workspace.iter().map(|e| e.key().clone()).filter(|candidate| {
            candidate == uri || path.as_ref().is_some_and(|root| {
                candidate.to_file_path().is_ok_and(|p| p.starts_with(root))
            })
        }).collect();
        for candidate in removed {
            self.workspace.remove(&candidate);
            if self.files.get(&candidate).is_some_and(|s| !s.open) {
                self.files.remove(&candidate);
            }
        }
        self.touch();
    }

    pub fn rename(&self, old_uri: &Url, new_uri: Url) {
        self.invalidate_source_paths();
        let was_workspace = self.workspace.remove(old_uri).is_some();
        if let Some((_, mut state)) = self.files.remove(old_uri) {
            state.uri = new_uri.clone();
            self.files.insert(new_uri.clone(), state);
        }
        if was_workspace {
            self.workspace.insert(new_uri, ());
        }
        self.touch();
    }

    /// Replace the set of known workspace source files.
    pub fn set_workspace_files(&self, uris: impl IntoIterator<Item = Url>) {
        self.invalidate_source_paths();
        let new: std::collections::HashSet<Url> = uris.into_iter().collect();
        let stale: Vec<Url> = self
            .workspace
            .iter()
            .map(|e| e.key().clone())
            .filter(|u| !new.contains(u))
            .collect();
        for u in stale {
            self.workspace.remove(&u);
            if self.files.get(&u).is_some_and(|s| !s.open) {
                self.files.remove(&u);
            }
        }
        for u in new {
            self.workspace.insert(u, ());
        }
        self.touch();
    }

    /// Register one new workspace file (created on disk).
    pub fn add_workspace_file(&self, uri: Url) {
        self.invalidate_source_path(&uri);
        self.workspace.insert(uri.clone(), ());
        if self.files.get(&uri).is_some_and(|s| !s.open) {
            self.files.remove(&uri);
        }
        self.touch();
    }

    /// The file changed on disk: drop the cached content unless it is open.
    pub fn invalidate_disk(&self, uri: &Url) {
        self.invalidate_source_path(uri);
        if self.files.get(uri).is_some_and(|s| !s.open) {
            self.files.remove(uri);
        }
        self.touch();
    }

    pub fn is_workspace_file(&self, uri: &Url) -> bool {
        self.workspace.contains_key(uri)
    }

    fn load_from_disk(&self, uri: &Url) -> bool {
        let Some(path) = uri.to_file_path().ok() else { return false };
        let Ok(text) = read_source_file(&path) else { return false };
        // Never replace a document opened meanwhile (loads race with didOpen).
        self.touch();
        self.files.entry(uri.clone()).or_insert(FileState {
            uri: uri.clone(),
            content: Rope::from_str(&text),
            version: 0,
            language_id: "java".to_owned(),
            tree: SyntaxTree::default(),
            open: false,
        });
        self.touch();
        true
    }

    /// Apply incremental changes from `textDocument/didChange`, re-parse.
    pub fn apply_changes(
        &self,
        uri: &Url,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
        _parser: &mut JavaParser,
    ) {
        // The documents and their places stay what they are: only a text changes.
        self.begin_text_edit();
        self.forget_source_path(uri);
        self.document_versions.insert(uri.clone(), version);
        if let Some(mut state) = self.files.get_mut(uri) {
            for change in changes {
                match change.range {
                    None => {
                        // Full replacement
                        state.content = Rope::from_str(&change.text);
                    }
                    Some(range) => {
                        let start = pos_to_char(&state.content, range.start)
                            .unwrap_or_else(|| state.content.len_chars());
                        let end = pos_to_char(&state.content, range.end)
                            .unwrap_or_else(|| state.content.len_chars());
                        state.content.remove(start..end);
                        state.content.insert(start, &change.text);
                    }
                }
            }
            state.version = version;
            // The tree of the old text does not describe the new one (its byte ranges
            // can lie beyond it); that of the new text is parsed when it is read.
            state.tree = SyntaxTree::default();
        }
        self.end_text_edit(uri);
    }

    /// The text of the Java document `uri`, as [`Self::all_contents`] has it.
    pub fn java_content(&self, uri: &Url) -> Option<String> {
        let state = self.files.get(uri)?;
        (state.language_id == "java").then(|| state.content.to_string())
    }

    /// Look up a document: open documents first, then workspace files (loaded
    /// from disk on first access).
    pub fn get(&self, uri: &Url) -> Option<dashmap::mapref::one::Ref<'_, Url, FileState>> {
        if let Some(r) = self.files.get(uri) {
            return Some(r);
        }
        if self.workspace.contains_key(uri) && self.load_from_disk(uri) {
            return self.files.get(uri);
        }
        None
    }

    fn ensure_workspace_loaded(&self) {
        let missing: Vec<Url> = self
            .workspace
            .iter()
            .filter(|e| !self.files.contains_key(e.key()))
            .map(|e| e.key().clone())
            .collect();
        for u in missing {
            self.load_from_disk(&u);
        }
    }

    /// Snapshot of all Java file contents (open + workspace), keyed by URI string.
    /// Only Java files are sent to ecj-bridge; other language files are skipped.
    pub fn all_contents(&self) -> std::collections::HashMap<String, String> {
        (*self.all_contents_shared()).clone()
    }

    /// [`Self::all_contents`], shared by callers while the documents are unchanged.
    pub fn all_contents_shared(&self) -> Arc<std::collections::HashMap<String, String>> {
        self.ensure_workspace_loaded();
        let generation = self.generation();
        if let Some((cached, contents)) = self.contents.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *cached == generation {
                return contents.clone();
            }
        }
        let contents: Arc<std::collections::HashMap<String, String>> = Arc::new(
            self.files
                .iter()
                .filter(|e| e.language_id == "java")
                .map(|e| (e.uri.to_string(), e.content.to_string()))
                .collect(),
        );
        // A change made while collecting leaves `generation` stale, so the
        // next caller collects again.
        *self.contents.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, contents.clone()));
        contents
    }

    /// Contents of every workspace file as saved on disk: open buffers are
    /// ignored (what a build of the saved files sees).
    pub fn disk_contents(&self) -> std::collections::HashMap<String, String> {
        self.ensure_workspace_loaded();
        let mut out = std::collections::HashMap::new();
        for e in self.workspace.iter() {
            let uri = e.key();
            let text = match self.files.get(uri) {
                Some(f) if !f.open => Some(f.content.to_string()),
                _ => uri.to_file_path().ok().and_then(|p| read_source_file(&p).ok()),
            };
            if let Some(t) = text {
                out.insert(uri.to_string(), t);
            }
        }
        out
    }

    /// URIs of the documents the client has open.
    pub fn open_uris(&self) -> Vec<Url> {
        let mut out: Vec<Url> = self.files.iter().filter(|e| e.open).map(|e| e.key().clone()).collect();
        out.sort();
        out
    }

    /// Snapshot of documents.  Includes workspace files loaded from disk.
    pub fn snapshots(&self) -> Vec<FileState> {
        self.ensure_workspace_loaded();
        self.files.iter().map(|entry| entry.value().clone()).collect()
    }

    /// Snapshot of client-opened documents only.
    pub fn open_snapshots(&self) -> Vec<FileState> {
        self.files.iter().filter(|e| e.open).map(|entry| entry.value().clone()).collect()
    }

    pub fn contains(&self, uri: &Url) -> bool {
        self.files.contains_key(uri) || self.workspace.contains_key(uri)
    }

    pub fn is_open(&self, uri: &Url) -> bool {
        self.files.get(uri).is_some_and(|s| s.open)
    }
}

impl Default for DocumentStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod document_life_cycle_handler_test {
    //! The `DocumentMonitor` cases of
    //! `org.eclipse.jdt.ls.core.internal.handlers.DocumentLifeCycleHandlerTest`
    //! (the others are in `tests/handlers_document_life_cycle_handler_test.rs`).

    use super::*;

    fn open_document(store: &DocumentStore, uri: &Url, content: &str, version: i32) {
        store.open(uri.clone(), "java".into(), version, content.into(), &mut JavaParser::new());
    }

    fn change_document_full(store: &DocumentStore, uri: &Url, content: &str, version: i32) {
        let change = TextDocumentContentChangeEvent { range: None, range_length: None, text: content.into() };
        store.apply_changes(uri, version, vec![change], &mut JavaParser::new());
    }

    fn assert_changed(monitor: &DocumentMonitor<'_>) {
        let error = monitor.check_changed().expect_err("ResponseErrorException expected");
        assert_eq!(tower_lsp::jsonrpc::ErrorCode::ServerError(-32801), error.code);
        assert_eq!("Document changed, request invalid", error.message);
    }

    fn cu() -> Url {
        Url::parse("file:///tmp/TestProject/src/foo/Foo.java").unwrap()
    }

    #[test]
    fn test_document_monitor() {
        let store = DocumentStore::new();
        let content = "package foo;\n";
        let cu = cu();

        open_document(&store, &cu, content, 1);
        let document_monitor = store.monitor(&cu);
        document_monitor.check_changed().unwrap();
        change_document_full(&store, &cu, content, 2);
        assert_changed(&document_monitor);
        store.close(&cu);
    }

    #[test]
    fn text_edits_are_listed_and_leave_the_structure_as_it_is() {
        let store = DocumentStore::new();
        let (first, second) = (cu(), Url::parse("file:///tmp/TestProject/src/foo/Bar.java").unwrap());
        open_document(&store, &first, "package foo;\n", 1);
        open_document(&store, &second, "package foo;\n", 1);
        let (generation, structure) = (store.generation(), store.structure());
        assert_eq!(store.text_edits_since(generation), Some(Vec::new()));
        change_document_full(&store, &first, "package foo; class Foo {}\n", 2);
        change_document_full(&store, &first, "package foo; class Foo { }\n", 3);
        assert_ne!(store.generation(), generation);
        assert_eq!(store.structure(), structure);
        assert_eq!(store.text_edits_since(generation), Some(vec![first.clone()]));
        assert_eq!(store.java_content(&first).as_deref(), Some("package foo; class Foo { }\n"));
        // The tree is that of the text it is asked of.
        let tree = store.get(&first).and_then(|state| state.tree()).expect("a tree");
        assert_eq!(tree.root_node().end_byte(), "package foo; class Foo { }\n".len());
        let edited = store.generation();
        change_document_full(&store, &second, "package foo; class Bar {}\n", 2);
        assert_eq!(store.text_edits_since(edited), Some(vec![second.clone()]));
        // Opening or closing a document is not an edit of a text.
        store.close(&second);
        assert_ne!(store.structure(), structure);
        // Edits older than the list reaches are not told apart.
        for version in 0..LISTED_TEXT_EDITS as i32 + 1 {
            change_document_full(&store, &first, &format!("package foo; // {version}\n"), 4 + version);
        }
        assert_eq!(store.text_edits_since(generation), None);
    }

    #[test]
    fn test_document_monitor_closed_document() {
        let store = DocumentStore::new();
        let content = "package foo;\n";
        let cu = cu();

        let document_monitor_before_open = store.monitor(&cu);
        open_document(&store, &cu, content, 1);
        change_document_full(&store, &cu, content, 2);
        assert_changed(&document_monitor_before_open); // Version changed (null -> 2)
        store.close(&cu);

        let document_monitor_after_close = store.monitor(&cu);
        document_monitor_after_close.check_changed().unwrap(); // Version not changed (null -> null)
    }
}
