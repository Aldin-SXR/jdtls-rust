//! The `ProjectCommand`/`VmCommand` delegate commands that change the
//! project model (`java.project.updateClassPaths`, `updateSettings`,
//! `updateJdk`), `java.vm.getAllInstalls` and
//! `java.project.resolveWorkspaceSymbol`.  A child module of `server` so it
//! can reach the server state; the model logic lives in
//! `features::project_commands`.

use super::*;
use crate::features::project_commands as pc;
use crate::project::runtime::RuntimeRegistry;

impl JavaLanguageServer {
    /// `JavaRuntime`'s VM installs: the configured registry, else the
    /// installs detected around the default VM.
    async fn vm_registry(&self) -> RuntimeRegistry {
        let cfg = self.config.read().await;
        cfg.runtime_registry.clone().unwrap_or_else(|| {
            vm_home(&cfg)
                .as_deref()
                .map(RuntimeRegistry::with_default_home)
                .unwrap_or_default()
        })
    }

    /// Install a changed model (and VM registry) like a workspace job would.
    async fn commit_project_change(&self, ws: crate::project::Workspace, registry: Option<RuntimeRegistry>) {
        if let Some(registry) = registry {
            self.config.write().await.runtime_registry = Some(registry);
        }
        self.install_workspace(ws).await;
    }

    /// `IJavaProject.getOption(key, true)` as `java.project.getSettings`
    /// resolves it.
    pub(crate) async fn project_option_resolver(
        &self,
    ) -> impl Fn(&crate::project::Project, &str) -> Option<String> {
        let cfg = self.config.read().await.clone();
        let vm = vm_home(&cfg);
        let vm_version = vm.as_deref().and_then(crate::project::vm_version);
        let formatter = formatting::options::workspace_formatter_options(&cfg.format, &cfg.root_paths);
        let settings = crate::features::configuration::settings_url_options(
            crate::features::preferences::current().get_settings_url(),
            &cfg.root_paths,
        );
        move |p: &crate::project::Project, key: &str| -> Option<String> {
            if let Some(v) = p.options.get(key) {
                return Some(v.clone());
            }
            if let Some(v) = cfg.compiler_options.get(key) {
                return Some(v.clone());
            }
            if let Some(v) = formatter.get(key) {
                return Some(v.clone());
            }
            if let Some(v) = settings.get(key) {
                return Some(v.clone());
            }
            crate::project::effective_option(p, key, vm_version.as_deref())
        }
    }

    /// The project commands handled here, or `None` for other commands.
    pub(crate) async fn project_command(&self, params: &ExecuteCommandParams) -> Option<LspResult<Option<Value>>> {
        let arg = |i: usize| params.arguments.get(i);
        let string = |i: usize| arg(i).and_then(Value::as_str).unwrap_or_default().to_owned();
        Some(match params.command.as_str() {
            "java.vm.getAllInstalls" => Ok(Some(pc::get_all_vm_installs(&self.vm_registry().await))),
            "java.project.updateClassPaths" => {
                let uri = string(0);
                let entries: pc::ProjectClasspathEntries = arg(1)
                    .and_then(json_model)
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let _guard = self.import_lock.lock().await;
                let mut ws = self.workspace_snapshot();
                let mut registry = self.vm_registry().await;
                let before = registry.clone();
                match pc::update_classpaths(&mut ws, &mut registry, &uri, &entries.classpath_entries) {
                    Ok(()) => {
                        let changed = (registry != before).then_some(registry);
                        self.commit_project_change(ws, changed).await;
                        Ok(None)
                    }
                    Err(message) => Err(internal_error(message)),
                }
            }
            "java.project.updateJdk" => {
                let (uri, jdk_path) = (string(0), string(1));
                let _guard = self.import_lock.lock().await;
                let mut ws = self.workspace_snapshot();
                let mut registry = self.vm_registry().await;
                match pc::update_project_jdk(&mut ws, &mut registry, &uri, &jdk_path) {
                    Ok(result) => {
                        if result["success"] == true {
                            self.commit_project_change(ws, Some(registry)).await;
                        }
                        Ok(Some(result))
                    }
                    Err(message) => Err(internal_error(message)),
                }
            }
            "java.project.updateSettings" | "java.project.configureProblemSeverity" => {
                let uri = string(0);
                let options = arg(1)
                    .and_then(json_model)
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let current = self.project_option_resolver().await;
                let update = {
                    let _guard = self.import_lock.lock().await;
                    let mut ws = self.workspace_snapshot();
                    match pc::update_project_settings(&mut ws, &uri, &options, current) {
                        Ok(update) => {
                            if update.options_changed {
                                self.commit_project_change(ws, None).await;
                            }
                            update
                        }
                        Err(message) => return Some(Err(internal_error(message))),
                    }
                };
                if let Some(name) = update.update_project {
                    // `ProjectsManager.updateProject(project, true)`.
                    self.update_projects(&[name]).await;
                }
                if params.command == "java.project.configureProblemSeverity" {
                    self.lifecycle.refresh_diagnostics(Some(&string(2)), Some("thisFile"), false).await;
                }
                Ok(None)
            }
            "java.project.updateSourceAttachment" => {
                let Some(request) = arg(0) else {
                    return Some(Ok(Some(json!({ "errorMessage": "The parameter is missing." }))));
                };
                let Some(request) = json_model(request).filter(Value::is_object) else {
                    return Some(Ok(Some(json!({ "errorMessage": "Invalid parameter to update source attachment." }))));
                };
                let class_file_uri = request.get("classFileUri").and_then(Value::as_str).unwrap_or_default().to_owned();
                let attributes = request.get("attributes").cloned().unwrap_or(Value::Null);
                let _guard = self.import_lock.lock().await;
                let mut ws = self.workspace_snapshot();
                let before = pc::jar_source_attachment(&ws, &class_file_uri);
                let result = pc::update_source_attachment(&mut ws, &class_file_uri, &attributes);
                if result.get("errorMessage").is_none() {
                    let after = pc::jar_source_attachment(&ws, &class_file_uri);
                    self.commit_project_change(ws, None).await;
                    // `SourceAttachUpdateHandler.elementChanged`: the source of the jar
                    // changed (F_SOURCEATTACHED) and was not downloaded by the server.
                    if let (Some((_, old)), Some((jar, Some(new)))) = (before, after) {
                        if old.as_ref() != Some(&new) {
                            self.send_event_notification(
                                super::projects::EventType::SourceInvalidated,
                                json!({ "affectedRootPaths": { jar.to_string_lossy(): false } }),
                            )
                            .await;
                        }
                    }
                }
                Ok(Some(result))
            }
            "java.reloadBundles" => {
                // `BundleUtils.loadBundles((ArrayList<String>) arguments.get(0))`: true unless a bundle fails.
                let locations: Vec<String> = arg(0)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                tokio::task::spawn_blocking(move || crate::features::bundles::load_bundles(&locations))
                    .await.map(|loaded| Some(json!(loaded)))
                    .map_err(|error| internal_error(error.to_string()))
            }
            "java.protobuf.generateSources" => {
                // `ProtobufSupport.generateProtobufSources((ArrayList<String>) arguments.get(0), monitor)`
                let names: Vec<String> = arg(0)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                self.generate_protobuf_sources(names).await;
                Ok(None)
            }
            "java.project.resolveWorkspaceSymbol" => self.resolve_workspace_symbol(arg(0)).await,
            "java.project.upgradeGradle" => {
                // `GradleProjectImporter.upgradeGradleVersion(projectUri, gradleVersion, monitor)`: the
                // path of the rewritten `gradle-wrapper.properties`, or null when it can't be written.
                let uri = string(0);
                let version = arg(1)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| crate::project::gradle::config::DEFAULT_GRADLE_VERSION.to_owned());
                let ws = self.workspace_snapshot();
                let settings = self.current_import_settings().await;
                let result = tokio::task::spawn_blocking(move || {
                    crate::project::gradle::upgrade_gradle_version(&ws, &settings, &uri, &version)
                })
                .await
                .unwrap_or(None);
                Ok(result.map(|path| json!(path)))
            }
            "java.getTroubleshootingInfo" => Ok(Some(self.troubleshooting_info().await)),
            "java.decompile" => {
                // `ContentProviderManager.getContent(new URI(uri), monitor)`: the content of a
                // `jdt://` class file (attached source or decompiled), an empty string for any
                // other resource, `false` for a URI that does not parse.
                let uri = string(0);
                if Url::parse(&uri).is_err() {
                    return Some(Ok(Some(json!(false))));
                }
                if !crate::classfile::is_class_file_uri(&Url::parse(&uri).expect("parsed above")) {
                    return Some(Ok(Some(json!(""))));
                }
                self.class_file_contents(json!({ "uri": uri })).await.map(|content| Some(json!(content)))
            }
            _ => return None,
        })
    }

    /// `TroubleshootingInfoCommand.getTroubleshootingInfo()`: the effective Maven settings
    /// locations, the Gradle homes from the preferences and the importers in order.
    async fn troubleshooting_info(&self) -> Value {
        let mut info = serde_json::Map::new();
        let preferences = crate::features::preferences::current();
        // m2e's `IMavenConfiguration.getSettingsLocations().userSettings()` falls back to
        // `~/.m2/settings.xml` whether or not the file exists.
        let user_settings = preferences.get_maven_user_settings().map(str::to_owned).or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".m2/settings.xml").to_string_lossy().into_owned())
        });
        if let Some(user_settings) = user_settings {
            info.insert("mavenUserSettings".into(), json!(user_settings));
        }
        if let Some(global_settings) = preferences.get_maven_global_settings() {
            info.insert("mavenGlobalSettings".into(), json!(global_settings));
        }
        for (key, setting) in [("gradleJavaHome", "java.import.gradle.java.home"), ("gradleUserHome", "java.import.gradle.user.home")] {
            if let Some(value) = crate::features::preferences::get_string(setting) {
                info.insert(key.into(), json!(value));
            }
        }
        info.insert(
            "activeImporters".into(),
            json!([
                "org.eclipse.jdt.ls.core.internal.managers.GradleProjectImporter",
                "org.eclipse.jdt.ls.core.internal.managers.MavenProjectImporter",
                "org.eclipse.jdt.ls.core.internal.managers.EclipseProjectImporter",
                "org.eclipse.jdt.ls.core.internal.managers.InvisibleProjectImporter",
            ]),
        );
        Value::Object(info)
    }

    /// `ProjectCommand.resolveWorkspaceSymbol(SymbolInformation)`: the
    /// location of the type named like the symbol in its type root, searched
    /// breadth-first through the member types.
    async fn resolve_workspace_symbol(&self, arg: Option<&Value>) -> LspResult<Option<Value>> {
        let Some(request) = arg.and_then(json_model).filter(Value::is_object) else {
            return Err(internal_error(
                "Cannot invoke \"org.eclipse.lsp4j.SymbolInformation.getLocation()\" because \"request\" is null"
                    .to_owned(),
            ));
        };
        let uri = request["location"]["uri"].as_str().unwrap_or_default().to_owned();
        let Ok(url) = Url::parse(&uri) else {
            return Ok(None);
        };
        let Some(text) = crate::features::document_text(&self.dispatcher, &url).await else {
            return Ok(None);
        };
        let name = request["name"].as_str().unwrap_or_default();
        let mut location = request["location"].clone();
        let mut cu = crate::features::java_model::parse(&text);
        let mut location_uri = if crate::classfile::is_class_file_uri(&url) {
            let reference = crate::classfile::ClassFileRef::parse(&uri);
            let chain: Vec<String> = reference
                .as_ref()
                .map(|r| r.class_file.trim_end_matches(".class").split('$').map(str::to_owned).collect())
                .unwrap_or_default();
            let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
            cu.types = crate::features::document_symbol::binary_type(&cu.types, &chain)
                .cloned()
                .into_iter()
                .collect();
            reference.map(|mut r| {
                if r.source_file_name.is_none() {
                    r.source_file_name = chain.first().map(|t| format!("{t}.java"));
                }
                r.to_uri()
            })
        } else {
            url.to_file_path().ok().and_then(|p| Url::from_file_path(p).ok()).map(|u| u.to_string())
        };
        let mut queue: std::collections::VecDeque<&crate::features::java_model::TypeDecl> =
            cu.types.iter().collect();
        while let Some(ty) = queue.pop_front() {
            if ty.name == name {
                let range = crate::features::scanner::LineIndex::new(&text).range(
                    &text,
                    ty.name_range.0,
                    ty.name_range.1,
                );
                location = json!({ "uri": location_uri.take().unwrap_or(uri.clone()), "range": range });
                break;
            }
            for member in &ty.members {
                if let crate::features::java_model::Member::Type(child) = member {
                    queue.push_back(child);
                }
            }
        }
        // `SymbolInformation.kind` is a `SymbolKind` read by a plain Gson,
        // which only knows the enum constant names.
        let Some(kind) = request["kind"].as_str().and_then(symbol_kind) else {
            return Err(internal_error("Property must not be null: kind".to_owned()));
        };
        let mut result = json!({ "name": name, "kind": kind, "location": location });
        if let Some(container) = request.get("containerName").filter(|c| !c.is_null()) {
            result["containerName"] = container.clone();
        }
        Ok(Some(result))
    }
}

/// `org.eclipse.lsp4j.SymbolKind` by constant name.
fn symbol_kind(name: &str) -> Option<u32> {
    const KINDS: [&str; 26] = [
        "File", "Module", "Namespace", "Package", "Class", "Method", "Property", "Field",
        "Constructor", "Enum", "Interface", "Function", "Variable", "Constant", "String",
        "Number", "Boolean", "Array", "Object", "Key", "Null", "EnumMember", "Struct", "Event",
        "Operator", "TypeParameter",
    ];
    KINDS.iter().position(|k| *k == name).map(|i| i as u32 + 1)
}

/// `language/progressReport`.
enum ProtobufProgress {}
impl tower_lsp::lsp_types::notification::Notification for ProtobufProgress {
    type Params = Value;
    const METHOD: &'static str = "language/progressReport";
}

static NEXT_PROTOBUF_PROGRESS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl JavaLanguageServer {
    /// `ProtobufSupport.generateProtobufSources`: run the generate tasks of each
    /// named project, reporting the "Running Gradle tasks" progress.
    async fn generate_protobuf_sources(&self, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        let id = format!(
            "{}-protobuf-{}",
            std::process::id(),
            NEXT_PROTOBUF_PROGRESS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let report = |done: usize, complete: bool| {
            self.client.send_notification::<ProtobufProgress>(json!({
                "id": id, "task": "Running Gradle tasks",
                "status": "Generating Java sources from proto files...",
                "totalWork": names.len(), "workDone": done, "complete": complete,
            }))
        };
        report(0, false).await;
        let settings = self.current_import_settings().await;
        for (i, name) in names.iter().enumerate() {
            if !name.is_empty() {
                let ws = self.workspace_snapshot();
                let (settings, name) = (settings.clone(), name.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    crate::features::protobuf::run_generate_protobuf_tasks(&ws, &settings, &name)
                })
                .await;
            }
            report(i + 1, false).await;
        }
        report(names.len(), true).await;
    }
}

/// `ProtobufSupport.onDidProjectsImported`.
pub(super) async fn protobuf_projects_imported(client: &Client, ws: crate::project::Workspace, enabled: bool) {
    if !enabled {
        return;
    }
    let names = crate::features::protobuf::projects_to_generate(&ws);
    if names.is_empty() {
        return;
    }
    client
        .send_notification::<super::projects::ActionableNotification>(json!({
            "severity": 3,
            "message": "Would you like to generate Java source files out of your proto files?",
            "commands": [{ "title": "Generate", "command": "java.protobuf.generateSources", "arguments": [names] }],
        }))
        .await;
}

/// `UpdateClasspathJob.SCHEDULE_DELAY`.
const UPDATE_CLASSPATH_DELAY: std::time::Duration = std::time::Duration::from_millis(1000);

/// `UpdateClasspathJob.queue`: the pending requests, by project root.
static UPDATE_CLASSPATH_QUEUE: std::sync::Mutex<Vec<(std::path::PathBuf, crate::project::ReferencedLibraries)>> =
    std::sync::Mutex::new(Vec::new());
static UPDATE_CLASSPATH_SCHEDULED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl JavaLanguageServer {
    /// `UpdateClasspathJob.update(request)`: queue the request and schedule the
    /// job after `SCHEDULE_DELAY` (a job that is already waiting is not delayed again).
    pub(crate) fn queue_classpath_update(&self, project_root: std::path::PathBuf, libs: crate::project::ReferencedLibraries) {
        {
            let mut queue = UPDATE_CLASSPATH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let request = (project_root, libs);
            if !queue.contains(&request) {
                queue.push(request);
            }
        }
        if !UPDATE_CLASSPATH_SCHEDULED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let server = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(UPDATE_CLASSPATH_DELAY).await;
                server.run_update_classpath_job().await;
            });
        }
    }

    /// `UpdateClasspathJob.runInWorkspace`: the queued requests of a project are
    /// merged (include, exclude and sources are unions) and applied once.
    async fn run_update_classpath_job(&self) {
        // The job holds the workspace lock from the moment it stops waiting.
        let _guard = self.import_lock.lock().await;
        let requests = {
            let mut queue = UPDATE_CLASSPATH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            UPDATE_CLASSPATH_SCHEDULED.store(false, std::sync::atomic::Ordering::SeqCst);
            std::mem::take(&mut *queue)
        };
        let mut merged: Vec<(std::path::PathBuf, crate::project::ReferencedLibraries)> = Vec::new();
        for (root, libs) in requests {
            match merged.iter_mut().find(|(r, _)| *r == root) {
                Some((_, m)) => {
                    for i in libs.include {
                        if !m.include.contains(&i) {
                            m.include.push(i);
                        }
                    }
                    for x in libs.exclude {
                        if !m.exclude.contains(&x) {
                            m.exclude.push(x);
                        }
                    }
                    m.sources.extend(libs.sources);
                }
                None => merged.push((root, libs)),
            }
        }
        let mut ws = self.workspace_snapshot();
        let mut changed = false;
        for (root, libs) in &merged {
            let Some(p) = ws
                .projects
                .iter_mut()
                .find(|p| p.kind == crate::project::ProjectKind::Invisible && p.root == *root)
            else {
                continue;
            };
            let before = p.classpath.clone();
            crate::project::invisible::update_referenced_libraries(p, libs);
            p.derive_views();
            changed |= p.classpath != before;
        }
        if changed {
            ws.finish();
            self.install_workspace(ws).await;
        }
    }
}

impl JavaLanguageServer {
    /// `JobHelpers.waitForJobs` for the `UpdateClasspathJob`: wait until the
    /// queued requests have been applied.
    pub(crate) async fn wait_for_update_classpath_job(&self) {
        let deadline = std::time::Instant::now() + UPDATE_CLASSPATH_DELAY * 5;
        while UPDATE_CLASSPATH_SCHEDULED.load(std::sync::atomic::Ordering::SeqCst)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
