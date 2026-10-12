//! Syntax server mode of the server (`SyntaxLanguageServer`,
//! `SyntaxDocumentLifeCycleHandler.resolveCompilationUnit`, `SyntaxProjectsManager`).
//! A child module of `server` so it can reach the server state.

use super::*;
use std::path::{Path, PathBuf};
use crate::features::syntax_server as syntax;

impl JavaLanguageServer {
    /// `SyntaxDocumentLifeCycleHandler.resolveCompilationUnit`: a file that is not on the classpath
    /// of a project gets the source folders of the workspace-invisible project of its root
    /// (`tryUpdateClasspath`); anything else is a fake compilation unit of the default project.
    pub(crate) async fn syntax_resolve_unit(&self, uri: &Url) {
        use crate::features::lifecycle::{classify, UnitKind};
        let Some(path) = crate::project::uri_to_path(uri) else {
            self.ensure_default_project_for(uri).await;
            return;
        };
        if path.is_file()
            && path.extension().is_some_and(|e| e == "java")
            && !matches!(classify(&self.workspace_snapshot(), uri), UnitKind::OnClasspath { .. })
        {
            // The file is not on the classpath: look for the root it belongs to.
            let roots = self.roots.read().await.clone();
            if let Some(root) = roots.iter().map(|r| crate::project::canonicalize_lenient(r)).find(|r| path.starts_with(r)) {
                self.syntax_try_update_classpath(&path, &root, &roots).await;
            }
        }
        self.ensure_default_project_for(uri).await;
    }

    /// `SyntaxDocumentLifeCycleHandler.tryUpdateClasspath`.
    async fn syntax_try_update_classpath(&self, trigger: &Path, root: &Path, roots: &[PathBuf]) {
        let mut sources = syntax::known_source_paths(trigger, root);
        if sources.is_empty() {
            sources = syntax::resolve_source_directory(trigger, root).into_iter().collect();
        }
        if sources.is_empty() {
            return;
        }
        let settings = self.current_import_settings().await;
        let roots: Vec<PathBuf> = roots.iter().map(|r| crate::project::canonicalize_lenient(r)).collect();
        let mut ws = self.workspace_snapshot();
        let mut changed = false;
        for source in sources {
            let Ok(folder) = Url::from_directory_path(&source) else { continue };
            let outcome = crate::features::build_path::change(&mut ws, &settings, &roots, folder.as_str(), true);
            if !outcome.changed && outcome.result["status"] != true {
                tracing::error!("Failed to update the source path: {}", outcome.result["message"]);
            }
            changed |= outcome.changed;
        }
        if changed {
            self.install_workspace(ws).await;
        }
    }

    /// `SyntaxLanguageServer.initialized`: no project is imported; the dynamic registrations of the
    /// syntax features are sent, then `LightWeightServiceReady`.
    pub(crate) async fn syntax_initialized(&self) {
        use crate::features::init::RegistrationChange;
        const METHODS: &[&str] = &[
            "textDocument/formatting",
            "textDocument/rangeFormatting",
            "textDocument/onTypeFormatting",
            "textDocument/completion",
            "textDocument/documentSymbol",
            "textDocument/definition",
            "textDocument/typeDefinition",
            "textDocument/foldingRange",
            "textDocument/selectionRange",
            "textDocument/hover",
            "textDocument/documentHighlight",
        ];
        let client = self.client.clone();
        let dispatcher = Arc::clone(&self.dispatcher);
        let prefs = self.client_prefs();
        let ready = Arc::clone(&self.service_ready);
        tokio::spawn(async move {
            while !dispatcher.is_ecj_ready().await {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            let mut changes = crate::features::init::initial_registrations(&prefs);
            changes.extend(crate::features::init::sync_capabilities_to_settings(&prefs, false));
            changes.retain(|c| match c {
                RegistrationChange::Register(r) => METHODS.contains(&r.method.as_str()),
                RegistrationChange::Unregister { method, .. } => METHODS.contains(&method.as_str()),
            });
            Self::send_registrations(&client, changes).await;
            ready.store(true, std::sync::atomic::Ordering::SeqCst);
            Self::send_status(&client, "Started", "LightWeightServiceReady").await;
        });
    }
}
