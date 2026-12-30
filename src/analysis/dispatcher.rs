//! Routes analysis requests to the appropriate layer (tree-sitter or ECJ bridge).

use super::semantic::ecj_process::next_id;
use super::semantic::protocol::{BridgeDiagnostic, BridgeRange};
use super::semantic::{BridgeRequest, BridgeResponse, EcjProcess, NavKind};
use crate::config::Config;
use crate::document_store::DocumentStore;
use crate::project::Workspace;
use anyhow::{anyhow, Result};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_lsp::lsp_types::Url;

/// Central dispatcher: owns the ECJ process and the document store.
#[derive(Clone)]
pub struct RequestContext {
    pub files: super::semantic::SourceFiles,
    pub classpath: Vec<String>,
    pub source_level: String,
    pub options: BTreeMap<String, String>,
}

type SourceOwnership = HashMap<String, (Option<String>, Option<std::path::PathBuf>)>;

/// The files of one project scope, as built from the documents of
/// `store_generation` and the workspace of `workspace_version`.
struct ScopedFiles {
    store_generation: u64,
    store_structure: u64,
    workspace_version: u64,
    files: super::semantic::SourceFiles,
    /// The uris among `files` that the project itself owns, sorted.
    owned: Arc<Vec<String>>,
}

/// Project (`None`: the default project), every document, main code only.
type ScopeKey = (Option<String>, bool, bool);

/// Result of [`Dispatcher::inlay_hint_data`].
pub struct InlayHintData {
    pub response: BridgeResponse,
    /// The document text the bridge offsets refer to.
    pub source: String,
    /// Package implied by the document's location in a source folder (the
    /// JDT package fragment), when it lies in one.
    pub folder_package: Option<String>,
}

pub struct Dispatcher {
    pub store: Arc<DocumentStore>,
    pub workspace: Arc<super::versioned::VersionedLock<Workspace>>,
    ecj: Arc<RwLock<Option<EcjProcess>>>,
    /// The Lombok agent the bridge runs with, when the projects use Lombok.
    lombok: std::sync::Mutex<Option<std::path::PathBuf>>,
    /// Held while the bridge starts; whether that waits for the project import.
    starting: tokio::sync::Mutex<()>,
    deferred: std::sync::atomic::AtomicBool,
    config: Arc<RwLock<Config>>,
    /// Scoped source sets, reused while the documents and workspace are unchanged.
    scoped_files: std::sync::Mutex<HashMap<ScopeKey, ScopedFiles>>,
    /// Binary handles whose flags have been read. JDT uses the class-file
    /// name to infer a declaring type until its binary element info is open.
    pub binary_element_info: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Dispatcher {
    pub fn new(store: Arc<DocumentStore>, config: Arc<RwLock<Config>>) -> Self {
        Self {
            store,
            workspace: Arc::new(super::versioned::VersionedLock::new(Workspace::default())),
            ecj: Arc::new(RwLock::new(None)),
            lombok: std::sync::Mutex::new(None),
            starting: tokio::sync::Mutex::new(()),
            deferred: std::sync::atomic::AtomicBool::new(false),
            config,
            scoped_files: std::sync::Mutex::new(HashMap::new()),
            binary_element_info: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Connect to the shared ecj-bridge daemon, starting it if not running.
    pub async fn start_ecj(&self) -> Result<()> {
        let java_binary = self.config.read().await.java_binary();
        let jar = ecj_jar_path()?;
        let _starting = self.starting.lock().await;
        let lombok = self.lombok.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let socket = crate::embedded_jar::socket_path(lombok.as_deref());
        let started = EcjProcess::ensure_started(jar, &java_binary, &socket, lombok.as_deref()).await;
        let proc = match (started, lombok) {
            (Err(error), Some(lombok)) => {
                tracing::error!("Lombok support is off: the compiler does not start with {}: {error}", lombok.display());
                let socket = crate::embedded_jar::socket_path(None);
                EcjProcess::ensure_started(jar, &java_binary, &socket, None).await?
            }
            (started, _) => started?,
        };
        if let Some(previous) = self.ecj.write().await.replace(proc) {
            previous.disconnect().await;
        }
        Ok(())
    }

    /// Leave starting the bridge to [`Self::use_lombok`], after the import.
    pub fn defer_ecj(&self) {
        self.deferred.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_ecj_deferred(&self) -> bool {
        self.deferred.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Run the bridge with the Lombok agent `jar` (`None`: without). Requests
    /// wait while a bridge started without it is replaced.
    pub async fn use_lombok(&self, jar: Option<std::path::PathBuf>) -> Result<()> {
        let changed = {
            let mut lombok = self.lombok.lock().unwrap_or_else(|e| e.into_inner());
            // Projects that no longer use Lombok do not need another JVM.
            let changed = jar.is_some() && *lombok != jar;
            if changed {
                tracing::info!("Lombok support: {}", jar.as_ref().unwrap().display());
                *lombok = jar;
            }
            changed
        };
        if self.deferred.swap(false, std::sync::atomic::Ordering::SeqCst) || changed {
            if let Some(previous) = self.ecj.write().await.take() {
                previous.disconnect().await;
            }
            self.start_ecj().await?;
        }
        Ok(())
    }

    /// Drop the current connection and reconnect (or start a fresh daemon if
    /// the socket is stale).  Other clients already connected to the daemon
    /// are unaffected.
    pub async fn restart_ecj(&self) -> Result<()> {
        let old = {
            let mut guard = self.ecj.write().await;
            guard.take()
        };
        if let Some(ecj) = old {
            ecj.shutdown().await;
        }
        // Remove the socket file so ensure_started spawns a fresh daemon
        // rather than reconnecting to a potentially unhealthy one.
        let lombok = self.lombok.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _ = std::fs::remove_file(crate::embedded_jar::socket_path(lombok.as_deref()));
        self.start_ecj().await
    }

    /// Whether `uri` lies in a source folder of an imported project.
    pub fn owns_source_path(&self, uri: &Url) -> bool {
        let ws = self.workspace.read().unwrap_or_else(|e| e.into_inner());
        crate::project::uri_to_path(uri).is_some_and(|p| {
            ws.project_for_path(&p)
                .is_some_and(|proj| proj.source_folder_for(&p).is_some())
        })
    }

    pub async fn is_ecj_ready(&self) -> bool {
        self.ecj.read().await.is_some()
    }

    // ── Helpers ──────────────────────────────────────────────────────────────

    /// Send a raw bridge request (used by feature modules that build their
    /// own requests, e.g. `features::navigation`).
    pub async fn send_request(&self, req: BridgeRequest) -> Result<BridgeResponse> {
        self.send(req).await
    }

    async fn send(&self, req: BridgeRequest) -> Result<BridgeResponse> {
        let guard = self.ecj.read().await;
        let ecj = guard
            .as_ref()
            .ok_or_else(|| anyhow!("ecj-bridge not started"))?;
        ecj.send(req).await
    }

    /// Build the ECJ request context for `uri`: the sources, classpath,
    /// compliance and compiler options of the project owning it.  Documents
    /// outside every imported project (including virtual documents) share the
    /// default project, which uses only the configured classpath/compliance.
    pub async fn context_for(&self, uri: Option<&Url>) -> RequestContext {
        let started = std::time::Instant::now();
        let context = self.context_for_untimed(uri).await;
        crate::perf_trace::record("context", "context_for", started, &format!("files={}", context.files.len()));
        context
    }

    /// The workspace and the version of the lock it was read at.
    fn workspace_snapshot(&self) -> (Workspace, u64) {
        let guard = self.workspace.read().unwrap_or_else(|e| e.into_inner());
        (guard.clone(), self.workspace.version())
    }

    async fn context_for_untimed(&self, uri: Option<&Url>) -> RequestContext {
        let (ws, version) = self.workspace_snapshot();
        if let Some(uri) = uri {
            if let Err(error) = ws.resolve_compilation_unit(uri) {
                tracing::warn!(%uri, %error, "cannot link standalone compilation unit");
            }
        }
        let project = uri.and_then(|u| ws.project_for_uri(u));
        let main_only = project.is_some_and(|p| {
            p.has_test_scope()
                && uri
                    .and_then(|u| crate::project::uri_to_path(u))
                    .is_some_and(|path| p.is_main_source(&path))
        });
        let project = project.map(|p| p.name.clone());
        let mut context = self
            .context_from_store(&ws, version, project.as_deref(), uri.is_none(), main_only)
            .await;
        // The hidden document of a JShell script is only visible to requests about itself.
        if let Some(uri) = uri.filter(|uri| crate::features::jshell::is_synthetic(uri)) {
            if let Some(text) = self.store.get(uri).map(|state| state.content_string()) {
                context.files.insert(uri.to_string(), text);
            }
        }
        context
    }

    /// Context for the workspace project named `name` (the default project
    /// when no such project exists).
    pub async fn context_for_project_name(&self, name: &str) -> RequestContext {
        let (ws, version) = self.workspace_snapshot();
        let project = ws.project(name).map(|p| p.name.clone());
        self.context_from_store(&ws, version, project.as_deref(), false, false)
            .await
    }

    /// Contexts of the other projects whose closure includes the project
    /// owning `uri` (they may reference its elements).
    pub async fn dependent_contexts(&self, uri: &Url) -> Vec<RequestContext> {
        let (ws, version) = self.workspace_snapshot();
        let Some(owner) = ws.project_for_uri(uri).map(|p| p.name.clone()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in &ws.projects {
            if p.name != owner && ws.project_closure(p).iter().any(|c| c.name == owner) {
                out.push(self.context_from_store(&ws, version, Some(&p.name), false, false).await);
            }
        }
        out
    }

    /// One context per imported project plus the default project, each with
    /// the URIs of the files the project itself owns (its closure's other
    /// files are only visible for binding resolution).
    pub async fn project_contexts(&self) -> Vec<(Option<String>, RequestContext, Arc<Vec<String>>)> {
        let (ws, version) = self.workspace_snapshot();
        let mut targets: Vec<Option<String>> =
            ws.projects.iter().map(|p| Some(p.name.clone())).collect();
        targets.push(None);
        let cfg = self.config.read().await.clone();
        // Filesystem aliases and source scopes are resolved once for the
        // snapshot (see `scoped_files`), not once per project and again to
        // identify owned sources.
        let mut ownership = None;
        let mut out = Vec::new();
        for target in targets {
            let (files, owned) = self.scoped_files(&ws, version, target.as_deref(), false, false, &mut ownership);
            let ctx = Self::context_settings(&ws, &cfg, target.as_deref(), false, files);
            out.push((target, ctx, owned));
        }
        out
    }

    /// The source set of a project scope over the store's documents, and the
    /// files among it that the project owns.
    fn scoped_files(
        &self,
        ws: &Workspace,
        workspace_version: u64,
        project: Option<&str>,
        everything: bool,
        main_only: bool,
        ownership: &mut Option<(Arc<HashMap<String, String>>, SourceOwnership)>,
    ) -> (super::semantic::SourceFiles, Arc<Vec<String>>) {
        // Read before the documents: a change made meanwhile leaves this
        // generation stale, and the entry is then rebuilt on the next use.
        let store_generation = self.store.generation();
        let store_structure = self.store.structure();
        let key: ScopeKey = (project.map(str::to_owned), everything, main_only);
        let cached = self.scoped_files.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
            .filter(|cached| cached.workspace_version == workspace_version)
            .map(|cached| (cached.store_generation, cached.store_structure, cached.files.clone(), cached.owned.clone()));
        if let Some((generation, structure, files, owned)) = cached {
            if generation == store_generation {
                return (files, owned);
            }
            // Only texts were edited since: the scope has the same files, and
            // which project owns each has not changed either.
            if structure == store_structure {
                if let Some(files) = self.with_edited_texts(files, generation) {
                    self.scoped_files.lock().unwrap_or_else(|e| e.into_inner()).insert(key, ScopedFiles {
                        store_generation, store_structure, workspace_version, files: files.clone(), owned: owned.clone(),
                    });
                    return (files, owned);
                }
            }
        }
        let (all, ownership) = ownership.get_or_insert_with(|| {
            let all = self.store.all_contents_shared();
            let ownership = self.source_ownership(ws, &all);
            (all, ownership)
        });
        let files = Self::scope_files(ws, project, everything, main_only, (**all).clone(), ownership);
        let target = project.and_then(|name| ws.project(name)).map(|p| p.name.clone());
        let mut owned: Vec<String> = files
            .keys()
            .filter(|u| ownership.get(*u).is_some_and(|(owner, _)| owner == &target))
            .cloned()
            .collect();
        owned.sort();
        let owned = Arc::new(owned);
        let files: super::semantic::SourceFiles = files.into();
        let mut cache = self.scoped_files.lock().unwrap_or_else(|e| e.into_inner());
        // Scopes of projects that no longer exist.
        cache.retain(|_, entry| entry.workspace_version == workspace_version);
        cache.insert(key, ScopedFiles { store_generation, store_structure, workspace_version, files: files.clone(), owned: owned.clone() });
        (files, owned)
    }

    /// `files`, a scope as of `generation` of the store, with the texts edited
    /// since. `None` when the store no longer lists the edits or one of the
    /// edited documents is gone.
    fn with_edited_texts(&self, mut files: super::semantic::SourceFiles, generation: u64) -> Option<super::semantic::SourceFiles> {
        for uri in self.store.text_edits_since(generation)? {
            let key = uri.to_string();
            if files.contains_key(&key) {
                files.insert(key, self.store.java_content(&uri)?);
            }
        }
        Some(files)
    }

    /// Context of a project scope over the store's documents.
    async fn context_from_store(
        &self,
        ws: &Workspace,
        workspace_version: u64,
        project: Option<&str>,
        everything: bool,
        main_only: bool,
    ) -> RequestContext {
        let cfg = self.config.read().await.clone();
        let (files, _) = self.scoped_files(ws, workspace_version, project, everything, main_only, &mut None);
        Self::context_settings(ws, &cfg, project, main_only, files)
    }

    /// `SemanticIndexService` query against `ctx`.
    pub async fn semantic_search(
        &self,
        ctx: &RequestContext,
        query: serde_json::Value,
    ) -> Result<serde_json::Value> {
        match self
            .send(BridgeRequest::SemanticSearch {
                id: next_id(),
                files: ctx.files.clone(),
                classpath: ctx.classpath.clone(),
                source_level: ctx.source_level.clone(),
                options: ctx.options.clone(),
                query,
            })
            .await?
        {
            BridgeResponse::SemanticSearch { result, .. } => Ok(result),
            BridgeResponse::Error { message, .. } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected bridge response {other:?}")),
        }
    }

    /// `CodeAssistService` operation against `ctx` (`query.op`).
    pub async fn code_assist(
        &self,
        ctx: &RequestContext,
        uri: &str,
        offset: usize,
        query: serde_json::Value,
    ) -> Result<serde_json::Value> {
        match self
            .send(BridgeRequest::CodeAssist {
                id: next_id(),
                files: ctx.files.clone(),
                classpath: ctx.classpath.clone(),
                source_level: ctx.source_level.clone(),
                options: ctx.options.clone(),
                uri: uri.to_owned(),
                offset,
                query,
            })
            .await?
        {
            BridgeResponse::CodeAssist { result, .. } => Ok(result),
            BridgeResponse::Error { message, .. } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected bridge response {other:?}")),
        }
    }

    /// Context for the named project, or for the default project when `None`
    /// (`everything`: include all documents, used for workspace-wide queries),
    /// over explicit file contents (e.g. the saved files a build sees, rather
    /// than the open buffers).
    pub async fn context_with_files(
        &self,
        ws: &Workspace,
        project: Option<&str>,
        everything: bool,
        all: HashMap<String, String>,
    ) -> RequestContext {
        self.context_scoped(ws, project, everything, all, false).await
    }

    /// [`Self::context_with_files`] for the main (non-test) code of the
    /// project when `main_only`: test libraries, test project dependencies and
    /// test source files stay out of sight.
    pub async fn context_scoped(
        &self,
        ws: &Workspace,
        project: Option<&str>,
        everything: bool,
        all: HashMap<String, String>,
        main_only: bool,
    ) -> RequestContext {
        let ownership = self.source_ownership(ws, &all);
        self.context_scoped_with_ownership(ws, project, everything, all, main_only, &ownership).await
    }

    fn source_ownership(&self, ws: &Workspace, files: &HashMap<String, String>) -> SourceOwnership {
        files.keys().map(|uri| {
            let path = Url::parse(uri).ok().and_then(|url| self.store.canonical_source_path(&url));
            let owner = path.as_deref().and_then(|path| ws.project_for_path(path));
            (uri.clone(), (owner.map(|project| project.name.clone()), path))
        }).collect()
    }

    async fn context_scoped_with_ownership(
        &self,
        ws: &Workspace,
        project: Option<&str>,
        everything: bool,
        all: HashMap<String, String>,
        main_only: bool,
        ownership: &SourceOwnership,
    ) -> RequestContext {
        let cfg = self.config.read().await.clone();
        let files = Self::scope_files(ws, project, everything, main_only, all, ownership);
        Self::context_settings(ws, &cfg, project, main_only, files.into())
    }

    /// The files of `all` visible in a project scope.
    fn scope_files(
        ws: &Workspace,
        project: Option<&str>,
        everything: bool,
        main_only: bool,
        mut all: HashMap<String, String>,
        ownership: &SourceOwnership,
    ) -> HashMap<String, String> {
        let Some(project) = project.and_then(|n| ws.project(n)) else {
            if !everything {
                all.retain(|u, _| ownership.get(u).is_none_or(|(owner, _)| owner.is_none()));
            }
            return all;
        };
        let closure = ws.project_closure_for_scope(project, main_only);
        let names: std::collections::HashSet<&str> =
            closure.iter().map(|p| p.name.as_str()).collect();
        all.retain(|u, _| {
            let Some((Some(owner), path)) = ownership.get(u) else { return false };
            if !names.contains(owner.as_str()) {
                return false;
            }
            let hides_tests = main_only || *owner != project.name;
            !hides_tests || path.as_deref()
                .and_then(|path| ws.project(owner).and_then(|owner| owner.source_folder_for(path)))
                .is_none_or(|folder| !folder.is_test)
        });
        all
    }

    /// The classpath, compliance and compiler options of a project scope over `all`.
    fn context_settings(
        ws: &Workspace,
        cfg: &Config,
        project: Option<&str>,
        main_only: bool,
        all: super::semantic::SourceFiles,
    ) -> RequestContext {
        let Some(project) = project.and_then(|n| ws.project(n)) else {
            let mut options = crate::project::jdtls_default_options();
        // `StandardProjectsManager.configureSettings`: `java.settings.url`.
        options.extend(crate::features::configuration::settings_url_options(
            crate::features::preferences::current().get_settings_url(),
            &cfg.root_paths,
        ));
            let vm = ws.runtime_registry.as_ref().and_then(|r| r.default_install());
            if let Some(version) = vm.and_then(crate::project::runtime::VmInstall::major_version) {
                for key in [crate::project::SOURCE, crate::project::COMPLIANCE, crate::project::TARGET] {
                    options.insert(key.into(), version.clone());
                }
            }
            options.extend(cfg.compiler_options.clone());
            let mut classpath = cfg.classpath.clone();
            if let Some(vm) = vm {
                classpath.extend(vm.libraries.iter().map(|l| l.path.to_string_lossy().into_owned()));
                options.insert(crate::project::INCLUDE_RUNNING_VM.into(), "false".into());
                options.insert("jdtls.bridge.explicitRuntime".into(), "true".into());
                let mut default = crate::project::default_java_project(&std::path::PathBuf::new());
                crate::project::runtime::configure_project_preview(&mut default, vm);
                options.extend(default.options);
            }
            return RequestContext {
                files: all,
                classpath,
                source_level: vm.and_then(crate::project::runtime::VmInstall::major_version)
                    .unwrap_or_else(|| cfg.source_compatibility.clone()),
                options,
            };
        };
        let closure = ws.project_closure_for_scope(project, main_only);
        let mut classpath: Vec<String> = Vec::new();
        for p in &closure {
            for lib in &p.libraries {
                if lib.is_test && (main_only || p.name != project.name) {
                    continue;
                }
                // A referenced project's system library is not exported onto
                // this project's build path. Use the owning project's VM.
                if p.name != project.name && p.runtime.as_ref().is_some_and(|vm|
                    vm.libraries.iter().any(|runtime| runtime.path == lib.path)) {
                    continue;
                }
                let s = lib.path.to_string_lossy().into_owned();
                if !classpath.contains(&s) {
                    classpath.push(s);
                }
            }
        }
        classpath.extend(cfg.classpath.iter().cloned());
        let mut options = crate::project::jdtls_default_options();
        // `StandardProjectsManager.configureSettings`: `java.settings.url`.
        options.extend(crate::features::configuration::settings_url_options(
            crate::features::preferences::current().get_settings_url(),
            &cfg.root_paths,
        ));
        if let Some(version) = &ws.vm_version {
            for key in [crate::project::SOURCE, crate::project::COMPLIANCE, crate::project::TARGET] {
                options.insert(key.into(), version.clone());
            }
        }
        options.extend(cfg.compiler_options.clone());
        options.extend(project.compiler_options());
        options.insert(
            crate::project::INCLUDE_RUNNING_VM.to_owned(),
            (project.runtime.is_none() && project.classpath.iter().any(|entry| entry.is_jre_container())).to_string(),
        );
        if project.runtime.is_some() {
            options.insert("jdtls.bridge.explicitRuntime".into(), "true".into());
        }
        // `annotationProcessorPaths`; without it, processors come from the class path.
        let processors = if project.processors_disabled { Some(Vec::new()) } else { project.annotation_processor_path.clone() };
        if let Some(path) = processors.and_then(|jars| std::env::join_paths(jars).ok()) {
            options.insert("jdtls.bridge.processorPath".into(), path.to_string_lossy().into_owned());
        }
        let source_level = project
            .compliance()
            .map(str::to_owned)
            .unwrap_or_else(|| ws.vm_version.clone()
                .unwrap_or_else(|| cfg.source_compatibility.clone()));
        RequestContext {
            files: all,
            classpath,
            source_level,
            options,
        }
    }

    // ── Public analysis ops ──────────────────────────────────────────────────

    /// Compile `roots` (every file when `None`) of `ctx` and return the
    /// diagnostics ECJ reports, checking each unit's package against
    /// `expected_packages`.
    pub async fn compile_units(
        &self,
        ctx: RequestContext,
        roots: Option<Vec<String>>,
        expected_packages: HashMap<String, String>,
    ) -> Result<Vec<BridgeDiagnostic>> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = ctx;
        match self
            .send(BridgeRequest::Compile {
                id: next_id(),
                files,
                classpath,
                source_level,
                options,
                uris: roots,
                expected_packages,
                collect_generated_sources: false,
                collect_class_files: false,
            })
            .await?
        {
            BridgeResponse::Diagnostics { items, .. } => Ok(items),
            BridgeResponse::Error { message, .. } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected bridge response {other:?}")),
        }
    }

    /// Compile saved units and return generated sources and bytecode.
    pub async fn build_units(
        &self,
        ctx: RequestContext,
        roots: Vec<String>,
        expected_packages: HashMap<String, String>,
    ) -> Result<(Vec<BridgeDiagnostic>, BTreeMap<String, String>, BTreeMap<String, BTreeMap<String, String>>)> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = ctx;
        match self
            .send(BridgeRequest::Compile {
                id: next_id(),
                files,
                classpath,
                source_level,
                options,
                uris: Some(roots),
                expected_packages,
                collect_generated_sources: true,
                collect_class_files: true,
            })
            .await?
        {
            BridgeResponse::Diagnostics {
                items,
                generated_sources,
                class_files,
                ..
            } => Ok((items, generated_sources, class_files)),
            BridgeResponse::Error { message, .. } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected bridge response {other:?}")),
        }
    }

    /// Compile every project (and the default project) separately and
    /// return the merged diagnostics; each project only reports diagnostics
    /// for its own files.
    pub async fn compile_all(&self) -> Result<BridgeResponse> {
        let (ws, version) = self.workspace_snapshot();
        let mut targets: Vec<Option<String>> =
            ws.projects.iter().map(|p| Some(p.name.clone())).collect();
        targets.push(None);
        let mut items = Vec::new();
        let mut last_id = 0;
        for target in targets {
            // JDT does not build a project whose build path has errors.
            if target
                .as_deref()
                .and_then(|n| ws.project(n))
                .is_some_and(|p| p.has_build_path_errors() || !p.is_java())
            {
                continue;
            }
            let RequestContext {
                files,
                classpath,
                source_level,
                options,
            } = self
                .context_from_store(&ws, version, target.as_deref(), false, false)
                .await;
            if files.is_empty() {
                continue;
            }
            let own: std::collections::HashSet<String> = files
                .keys()
                .filter(|u| {
                    let owner = Url::parse(u)
                        .ok()
                        .and_then(|u| ws.project_for_uri(&u))
                        .map(|p| p.name.clone());
                    owner == target
                })
                .cloned()
                .collect();
            let id = next_id();
            last_id = id;
            match self
                .send(BridgeRequest::Compile {
                    id,
                    files,
                    classpath,
                    source_level,
                    options,
                    uris: None,
                    expected_packages: HashMap::new(),
                    collect_generated_sources: false,
                    collect_class_files: false,
                })
                .await?
            {
                BridgeResponse::Diagnostics { items: diags, .. } => {
                    items.extend(diags.into_iter().filter(|d| own.contains(&d.uri)));
                }
                other => return Ok(other),
            }
        }
        Ok(BridgeResponse::Diagnostics {
            id: last_id,
            items,
            generated_sources: BTreeMap::new(),
            class_files: BTreeMap::new(),
        })
    }

    /// `content_snapshot` is the content of `uri` at the time `offset` was computed.
    /// It overrides the store entry so ECJ sees the same content the offset was derived from,
    /// avoiding a race between `didChange` and `completion`.
    pub async fn complete(
        &self,
        uri: &Url,
        offset: usize,
        import_prefix: Option<String>,
        content_snapshot: String,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            mut files,
            classpath,
            source_level,
            options,
        } = self.context_for(None).await;
        files.insert(uri.to_string(), content_snapshot);
        self.send(BridgeRequest::Complete {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
            import_prefix,
        })
        .await
    }

    /// Element data for hover at a UTF-16 position (see `features::hover`).
    /// `standalone` is the disk content of a file the store does not know
    /// (jdt.ls resolves such files into the default project).
    pub async fn hover_info(
        &self,
        uri: &Url,
        line: u32,
        character: u32,
        standalone: Option<String>,
        class_file: Option<(crate::classfile::ClassFileDesc, String)>,
        source_attachments: HashMap<String, String>,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            mut files,
            classpath,
            source_level,
            options,
        } = match &class_file {
            Some((_, project)) => self.context_for_project_name(project).await,
            None => self.context_for(Some(uri)).await,
        };
        let class_file = class_file.map(|(d, _)| d);
        if let Some(content) = standalone {
            files.insert(uri.to_string(), content);
        }
        self.send(BridgeRequest::HoverInfo {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            line,
            character,
            class_file,
            source_attachments,
        })
        .await
    }

    /// Resolved DOM and bindings of `uri` (data for semantic tokens).
    pub async fn ast_bindings(&self, uri: &Url) -> Result<BridgeResponse> {
        let (target, source_attachments) = {
            let ws = self.workspace.read().unwrap();
            (
                crate::features::navigation::class_file_target(&ws, uri.as_str()),
                crate::features::navigation::source_attachments(&ws),
            )
        };
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = match &target {
            Some((_, reference)) => self.context_for_project_name(&reference.project).await,
            None => self.context_for(Some(uri)).await,
        };
        self.send(BridgeRequest::AstBindings {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            class_file: target.map(|(desc, _)| desc),
            source_attachments,
        })
        .await
    }

    pub async fn navigate(
        &self,
        uri: &Url,
        offset: usize,
        kind: NavKind,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::Navigate {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
            kind,
        })
        .await
    }

    pub async fn find_references(&self, uri: &Url, offset: usize) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::FindReferences {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    pub async fn code_action(
        &self,
        uri: &Url,
        range: BridgeRange,
        diagnostics: Vec<BridgeDiagnostic>,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::CodeAction {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            range,
            diagnostics,
        })
        .await
    }

    pub async fn signature_help_data(
        &self,
        uri: &Url,
        search_offset: Option<usize>,
        context_offset: Option<usize>,
        fallback_name: Option<String>,
        description: bool,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::SignatureHelpData {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            search_offset: search_offset.map_or(-1, |o| o as i64),
            context_offset: context_offset.map_or(-1, |o| o as i64),
            fallback_name,
            description,
        })
        .await
    }

    /// The element at `offset` (UTF-16) in `uri`, resolved against the
    /// project owning `uri`.
    pub async fn rename_target(
        &self,
        uri: &Url,
        offset: usize,
        ctx: &RequestContext,
    ) -> Result<BridgeResponse> {
        self.send(BridgeRequest::RenameTarget {
            id: next_id(),
            files: ctx.files.clone(),
            classpath: ctx.classpath.clone(),
            source_level: ctx.source_level.clone(),
            options: ctx.options.clone(),
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    /// Occurrences of `names` (and of `package_name`) in `uris`.
    pub async fn rename_occurrences(
        &self,
        ctx: &RequestContext,
        uris: Vec<String>,
        names: Vec<String>,
        package_name: Option<String>,
    ) -> Result<BridgeResponse> {
        self.send(BridgeRequest::RenameOccurrences {
            id: next_id(),
            files: ctx.files.clone(),
            classpath: ctx.classpath.clone(),
            source_level: ctx.source_level.clone(),
            options: ctx.options.clone(),
            uris,
            names,
            package_name,
        })
        .await
    }

    pub async fn organize_imports(&self, uri: &Url) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::OrganizeImports {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
        })
        .await
    }

    pub async fn code_lens(&self, uri: &Url) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::CodeLens {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
        })
        .await
    }

    /// Inlay-hint binding data for `uri` (see `features::inlay_hints`).
    pub async fn inlay_hint_data(
        &self,
        uri: &Url,
        format_parameters: bool,
    ) -> Result<InlayHintData> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        let source = files.get(uri.as_str()).cloned().unwrap_or_default();
        let (sourcepath, folder_package) = {
            let ws = self.workspace.read().unwrap_or_else(|e| e.into_inner());
            let path = crate::project::uri_to_path(uri);
            match path
                .as_deref()
                .and_then(|p| ws.project_for_path(p).map(|proj| (p, proj)))
            {
                Some((path, project)) => {
                    let sourcepath = ws
                        .project_closure(project)
                        .iter()
                        .flat_map(|p| p.source_folders.iter())
                        .filter(|sf| sf.path.is_dir())
                        .map(|sf| sf.path.to_string_lossy().into_owned())
                        .collect();
                    let package = project.source_folder_for(path).and_then(|sf| {
                        let dir = path.parent()?.strip_prefix(&sf.path).ok()?;
                        let segments: Vec<String> = dir
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect();
                        Some(segments.join("."))
                    });
                    (sourcepath, package)
                }
                None => (Vec::new(), None),
            }
        };
        let response = self
            .send(BridgeRequest::InlayHints {
                id: next_id(),
                files,
                classpath,
                source_level,
                options,
                uri: uri.to_string(),
                sourcepath,
                format_parameters,
            })
            .await?;
        Ok(InlayHintData {
            response,
            source,
            folder_package,
        })
    }

    /// Run the Eclipse formatter on `source` (see `BridgeRequest::Format`).
    /// `Ok(None)` when the formatter returned `null`.
    pub async fn format_source(
        &self,
        source: &str,
        format_kind: i32,
        offset: usize,
        length: usize,
        line_separator: &str,
        options: BTreeMap<String, String>,
    ) -> Result<Option<Vec<super::semantic::protocol::BridgeFormatEdit>>> {
        match self
            .send(BridgeRequest::Format {
                id: next_id(),
                source: source.to_owned(),
                format_kind,
                offset,
                length,
                indentation_level: 0,
                line_separator: line_separator.to_owned(),
                options,
            })
            .await?
        {
            BridgeResponse::FormatEdits { edits, .. } => Ok(edits),
            BridgeResponse::Error { message, .. } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected format response: {other:?}")),
        }
    }

    /// The JDT options (and source level) of the project owning `uri`,
    /// without collecting its sources: `context_for(..).options`.
    pub async fn options_for(&self, uri: Option<&Url>) -> (BTreeMap<String, String>, String) {
        let cfg = self.config.read().await.clone();
        let ws = self.workspace.read().unwrap_or_else(|e| e.into_inner());
        let mut options = crate::project::jdtls_default_options();
        // `StandardProjectsManager.configureSettings`: `java.settings.url`.
        options.extend(crate::features::configuration::settings_url_options(
            crate::features::preferences::current().get_settings_url(),
            &cfg.root_paths,
        ));
        if let Some(version) = &ws.vm_version {
            for key in [crate::project::SOURCE, crate::project::COMPLIANCE, crate::project::TARGET] {
                options.insert(key.into(), version.clone());
            }
        }
        options.extend(cfg.compiler_options.clone());
        match uri.and_then(|u| ws.project_for_uri(u)) {
            Some(project) => {
                options.extend(project.compiler_options());
                options.insert(
                    crate::project::INCLUDE_RUNNING_VM.to_owned(),
                    (project.runtime.is_none() && project.classpath.iter().any(|entry| entry.is_jre_container())).to_string(),
                );
                if project.runtime.is_some() {
                    options.insert("jdtls.bridge.explicitRuntime".into(), "true".into());
                }
                let level = project
                    .compliance()
                    .map(str::to_owned)
                    .unwrap_or_else(|| ws.vm_version.clone()
                        .unwrap_or_else(|| cfg.source_compatibility.clone()));
                (options, level)
            }
            None => {
                if let Some(vm) = ws.runtime_registry.as_ref().and_then(|r| r.default_install()) {
                    options.insert(crate::project::INCLUDE_RUNNING_VM.into(), "false".into());
                    options.insert("jdtls.bridge.explicitRuntime".into(), "true".into());
                    let mut project = crate::project::default_java_project(&std::path::PathBuf::new());
                    crate::project::runtime::configure_project_preview(&mut project, vm);
                    options.extend(project.options);
                    (options, vm.major_version().unwrap_or_else(|| cfg.source_compatibility.clone()))
                } else { (options, cfg.source_compatibility.clone()) }
            },
        }
    }

    pub async fn type_hierarchy_prepare(&self, uri: &Url, offset: usize) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::TypeHierarchyPrepare {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    pub async fn type_hierarchy_supertypes(&self, data: String) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(None).await;
        self.send(BridgeRequest::TypeHierarchySupertypes {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            data,
        })
        .await
    }

    pub async fn type_hierarchy_subtypes(&self, data: String) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(None).await;
        self.send(BridgeRequest::TypeHierarchySubtypes {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            data,
        })
        .await
    }

    pub async fn call_hierarchy_prepare(&self, uri: &Url, offset: usize) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::CallHierarchyPrepare {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    pub async fn call_hierarchy_incoming(
        &self,
        uri: &Url,
        offset: usize,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::CallHierarchyIncoming {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    pub async fn call_hierarchy_outgoing(
        &self,
        uri: &Url,
        offset: usize,
    ) -> Result<BridgeResponse> {
        let RequestContext {
            files,
            classpath,
            source_level,
            options,
        } = self.context_for(Some(uri)).await;
        self.send(BridgeRequest::CallHierarchyOutgoing {
            id: next_id(),
            files,
            classpath,
            source_level,
            options,
            uri: uri.to_string(),
            offset,
        })
        .await
    }

    pub async fn shutdown_ecj(&self) {
        if let Some(ecj) = self.ecj.read().await.as_ref() {
            ecj.shutdown().await;
        }
    }
}

/// Resolve the path to the ecj-bridge JAR.
///
/// Priority:
/// 1. `JDTLS_ECJ_JAR` env var (explicit override — useful for development)
/// 2. Embedded JAR extracted from the binary (normal production path)
fn ecj_jar_path() -> Result<&'static std::path::Path> {
    // 1. Explicit override
    if let Ok(p) = std::env::var("JDTLS_ECJ_JAR") {
        // Leak so we can return &'static Path
        let path: &'static std::path::Path =
            Box::leak(Box::new(std::path::PathBuf::from(p))).as_path();
        if path.exists() {
            return Ok(path);
        }
    }

    // 2. Extract embedded JAR
    crate::embedded_jar::jar_path()
}
