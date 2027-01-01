//! Navigation: definition, type definition, declaration, implementation,
//! references and document highlight, plus `java/classFileContents` —
//! ports of the jdt.ls handlers (`NavigateToDefinitionHandler`,
//! `NavigateToTypeDefinitionHandler`, `NavigateToDeclarationHandler`,
//! `ImplementationsHandler`, `ReferencesHandler`, `DocumentHighlightHandler`,
//! `ContentProviderManager`).
//!
//! Binding resolution is done by the bridge (`NavigationDataService`), which
//! returns raw locations (a source URI or a class file plus a range).  This
//! module resolves the request target (workspace file, virtual document or
//! `jdt://` class file), applies the jdt.ls preferences, builds `jdt://`
//! URIs and shapes the LSP results.

mod binary_implementations;
pub(crate) mod binary_reference;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use once_cell::sync::Lazy;
use serde_json::{json, Value};
use tower_lsp::lsp_types::{DocumentHighlight, DocumentHighlightKind, Location, Position, Range, Url};

use crate::analysis::dispatcher::{Dispatcher, RequestContext};
use crate::analysis::semantic::ecj_process::next_id;
use crate::analysis::semantic::protocol::{BridgeRequest, BridgeResponse, RawLocation};
use crate::classfile::{self, ClassFileDesc, ClassFileRef};
use crate::project::{ProjectKind, Workspace, DEFAULT_PROJECT_NAME};

// ── Preferences ──────────────────────────────────────────────────────────────

/// The jdt.ls preferences navigation depends on.
#[derive(Debug, Clone)]
pub struct NavPrefs {
    /// `extendedClientCapabilities.classFileContentsSupport`
    /// (`PreferenceManager.isClientSupportsClassFileContent`).
    pub class_file_contents_support: bool,
    /// `java.references.includeDecompiledSources`.
    pub include_decompiled_sources: bool,
    /// `java.references.includeAccessors`.
    pub include_accessors: bool,
}

impl Default for NavPrefs {
    fn default() -> Self {
        Self { class_file_contents_support: false, include_decompiled_sources: true, include_accessors: true }
    }
}

static PREFS: Lazy<RwLock<NavPrefs>> = Lazy::new(|| RwLock::new(NavPrefs::default()));
static MODULE_DESCRIPTORS: Lazy<RwLock<HashMap<String, Value>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

async fn system_modules(d: &Dispatcher, target: &Target) -> Option<Vec<String>> {
    if target.ctx.files.keys().any(|uri| uri.ends_with("/module-info.java")) {
        return None;
    }
    let image = target.ctx.classpath.iter().find(|path| Path::new(path)
        .file_name().is_some_and(|name| name == "jrt-fs.jar"))?;
    let facts = module_descriptors(d, &target.ctx, &target.uri, image).await?;
    Some(crate::project::runtime::default_system_modules(&facts, &target.ctx.source_level))
}

pub(crate) async fn module_descriptors(d: &Dispatcher, ctx: &RequestContext, uri: &str, image: &str) -> Option<Value> {
    let cache_key = format!("{image}|{}", ctx.source_level);
    let cached = MODULE_DESCRIPTORS.read().unwrap_or_else(|e| e.into_inner()).get(&cache_key).cloned();
    let facts = match cached {
        Some(facts) => facts,
        None => {
            let facts = d.code_assist(ctx, uri, 0,
                json!({"op":"moduleDescriptors", "runtimeImage":image})).await.ok()?;
            MODULE_DESCRIPTORS.write().unwrap_or_else(|e| e.into_inner())
                .insert(cache_key, facts.clone());
            facts
        }
    };
    Some(facts)
}

pub fn prefs() -> NavPrefs {
    PREFS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Read the preferences from `initializationOptions`.
pub fn init_preferences(init_options: Option<&Value>) {
    let mut p = NavPrefs::default();
    if let Some(opts) = init_options {
        let ext = opts.get("extendedClientCapabilities");
        if let Some(v) = ext.and_then(|e| e.get("classFileContentsSupport")) {
            p.class_file_contents_support = v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"));
        }
        *PREFS.write().unwrap_or_else(|e| e.into_inner()) = p;
        if let Some(settings) = opts.get("settings") {
            update_settings(settings);
        }
        return;
    }
    *PREFS.write().unwrap_or_else(|e| e.into_inner()) = p;
}

/// Apply `workspace/didChangeConfiguration` settings.
pub fn update_settings(settings: &Value) {
    let refs = settings.get("java").and_then(|j| j.get("references"));
    let mut p = PREFS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = refs {
        if let Some(b) = r.get("includeAccessors").and_then(Value::as_bool) {
            p.include_accessors = b;
        }
        if let Some(b) = r.get("includeDecompiledSources").and_then(Value::as_bool) {
            p.include_decompiled_sources = b;
        }
    }
}

// ── Targets ──────────────────────────────────────────────────────────────────

/// What a request's URI resolves to.
struct Target {
    uri: String,
    /// The class file when the URI is a `jdt://contents/...` URI.
    class_file: Option<(ClassFileDesc, ClassFileRef)>,
    /// Owning project name (`jdt.ls-java-project` for the default project).
    project: String,
    ctx: RequestContext,
}

fn workspace(d: &Dispatcher) -> Workspace {
    d.workspace.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn project_roots(ws: &Workspace) -> Vec<(String, PathBuf)> {
    ws.projects.iter().map(|p| (p.name.clone(), p.root.clone())).collect()
}

/// `JDTUtils.resolveClassFile`: the bridge descriptor of a class-file URI.
pub fn class_file_target(ws: &Workspace, uri: &str) -> Option<(ClassFileDesc, ClassFileRef)> {
    let r = ClassFileRef::parse(uri)?;
    let project_root = ws.project(&r.project).map(|p| p.root.clone());
    let root = classfile::resolve_root_path(&r.root_path, project_root.as_deref(), &project_roots(ws));
    let desc = ClassFileDesc {
        root: root.to_string_lossy().into_owned(),
        module: r.module.clone(),
        package_name: r.package.clone(),
        class_file_name: r.class_file.clone(),
        source_file_name: None,
    };
    Some((desc, r))
}

async fn resolve_target(d: &Dispatcher, uri: &Url) -> Option<Target> {
    let ws = workspace(d);
    if classfile::is_class_file_uri(uri) {
        let (desc, r) = class_file_target(&ws, uri.as_str())?;
        let ctx = d.context_for_project_name(&r.project).await;
        let project = ws.project(&r.project).map(|p| p.name.clone()).unwrap_or_else(|| DEFAULT_PROJECT_NAME.to_owned());
        return Some(Target { uri: uri.to_string(), class_file: Some((desc, r)), project, ctx });
    }
    let content = d.store.get(uri).map(|s| s.content_string())?;
    let mut ctx = d.context_for(Some(uri)).await;
    ctx.files.insert(uri.to_string(), content);
    let project = ws.project_for_uri(uri).map(|p| p.name.clone()).unwrap_or_else(|| DEFAULT_PROJECT_NAME.to_owned());
    Some(Target { uri: uri.to_string(), class_file: None, project, ctx })
}

/// Library path → source attachment, for every imported project.
pub fn source_attachments(ws: &Workspace) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for p in &ws.all_projects() {
        for lib in &p.libraries {
            if let Some(src) = &lib.source {
                out.insert(lib.path.to_string_lossy().into_owned(), src.to_string_lossy().into_owned());
            }
        }
    }
    out
}

/// `JDTUtils.toUri(IClassFile)` for a class file seen from `project`.
pub fn class_file_uri(ws: &Workspace, project: &str, desc: &ClassFileDesc) -> String {
    let proj = ws.project(project);
    let root = PathBuf::from(&desc.root);
    let root_path = if desc.module.is_some() {
        desc.root.clone()
    } else {
        classfile::memento_root_path(&root, proj.map(|p| p.root.as_path()), &project_roots(ws))
    };
    let attributes = match proj {
        Some(p) if desc.module.is_some() || p.runtime.as_ref()
            .is_some_and(|vm| vm.libraries.iter().any(|lib| lib.path == root)) => {
            // JRE container library: JDT adds the javadoc location, then the
            // container entry's own attributes.
            let mut a = Vec::new();
            if let Some(url) = p.runtime.as_ref().and_then(|vm| vm.libraries.iter()
                .find(|lib| lib.path == root).and_then(|lib| lib.javadoc.clone()))
                .or_else(|| classfile::jdk_javadoc_location(&root)) {
                a.push(("javadoc_location".to_owned(), url));
            }
            a.extend(match p.kind {
                ProjectKind::Maven => vec![("maven.pomderived".to_owned(), "true".to_owned())],
                ProjectKind::Eclipse => classfile::eclipse_container_attributes(&p.root),
                _ => Vec::new(),
            });
            a
        }
        None if desc.module.is_some() || ws.runtime_registry.as_ref().and_then(|r| r.default_install())
            .is_some_and(|vm| vm.libraries.iter().any(|lib| lib.path == root)) => ws.runtime_registry.as_ref().and_then(|r| r.default_install())
            .and_then(|vm| vm.libraries.iter().find(|l| l.path == root).and_then(|l| l.javadoc.clone()))
            .or_else(|| classfile::jdk_javadoc_location(&root))
            .map(|url| vec![("javadoc_location".to_owned(), url)])
            .unwrap_or_default(),
        Some(p) => match p.kind {
            ProjectKind::Maven => p
                .libraries
                .iter()
                .find(|l| l.path == root)
                .map(|lib| classfile::maven_attributes(&root, lib.is_test, &crate::project::maven::local_repository()))
                .unwrap_or_default(),
            ProjectKind::Eclipse => classfile::eclipse_library_attributes(&p.root, &root),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    ClassFileRef {
        project: proj.map(|p| p.name.clone()).unwrap_or_else(|| DEFAULT_PROJECT_NAME.to_owned()),
        root_path,
        module: desc.module.clone(),
        attributes,
        package: desc.package_name.clone(),
        class_file: desc.class_file_name.clone(),
        source_file_name: desc.source_file_name.clone(),
    }
    .to_uri()
}

/// SearchUtils.searchOtherSources: source paths and source text are workspace policy.
fn other_source_location(ws: &Workspace, target: &Target, raw: &RawLocation) -> Option<Location> {
    raw.class_file.as_ref()?;
    let facts = raw.binary_class_facts.as_ref()?;
    let member = raw.binary_member.as_ref()?;
    let class_name = facts["className"].as_str()?;
    let source_file = facts["sourceFile"].as_str()?;
    let package = class_name.rsplit_once('/').map(|(package, _)| package).unwrap_or("");
    let project = ws.project(&target.project)?;
    let source = project.source_folders.iter().map(|folder| folder.path.join(package).join(source_file)).find(|path| path.is_file())?;
    let name = member["name"].as_str()?;
    let kind = member["kind"].as_str()?;
    let mut descriptor = String::from("(");
    if let Some(parameters) = member.get("parameterBinaryNames").or_else(|| member.get("parameterTypes")).and_then(Value::as_array) {
        for parameter in parameters {
            descriptor.push_str(&binary_type_descriptor(parameter.as_str()?)?);
        }
    }
    descriptor.push(')');
    descriptor.push_str(&binary_type_descriptor(member.get("returnBinaryName").or_else(|| member.get("returnType")).and_then(Value::as_str).unwrap_or("void"))?);
    let mut line = bytecode_line(facts, kind, name, &descriptor, 0);
    let scala = facts["annotations"].as_array().is_some_and(|annotations| annotations.iter().filter_map(Value::as_str)
        .any(|annotation| annotation.contains("Lscala/reflect/ScalaSignature;") || annotation.contains("Lscala/ScalaContext;")));
    if scala && line == 0 && !name.ends_with('$') {
        if let Some(companion) = facts.get("companionClass") { line = bytecode_line(companion, kind, name, &descriptor, line); }
    }
    let mut character = 0u32;
    if line > 0 {
        if let Ok(text) = crate::document_store::read_source_file(&source) {
            let first = line.saturating_sub(2).max(1);
            for (index, content) in text.lines().enumerate() {
                let current = index as u32 + 1;
                if current > line { break; }
                if current >= first {
                    if let Some(column) = content.find(name) {
                        character = content[..column].encode_utf16().count() as u32;
                        line = current;
                        break;
                    }
                }
            }
        }
        line -= 1;
    }
    let position = Position::new(line, character);
    Some(Location { uri: Url::from_file_path(source).ok()?, range: Range::new(position, position) })
}

fn binary_type_descriptor(name: &str) -> Option<String> {
    if name.starts_with('[') { Some(name.replace('.', "/")) }
    else { super::completion::signature::create_type_signature(name, true).ok().map(|signature| signature.replace('.', "/")) }
}

fn bytecode_line(facts: &Value, kind: &str, name: &str, descriptor: &str, mut line: u32) -> u32 {
    for method in facts["methods"].as_array().into_iter().flatten() {
        let method_name = method["name"].as_str().unwrap_or("");
        let numbers: Vec<u32> = method["lineNumbers"].as_array().into_iter().flatten().filter_map(|entry| entry.get(1)?.as_u64().map(|line| line as u32)).collect();
        if kind == "type" {
            for number in numbers { if line == 0 || number < line { line = number; } }
        } else if (kind == "method" && name == method_name && method["descriptor"].as_str() == Some(descriptor))
            || (kind == "field" && matches!(method_name, "<init>" | "<clinit>")) {
            if let Some(last) = numbers.last() { line = *last; }
        } else if kind == "method" && method_name == "<init>" && line == 0 {
            if let Some(first) = numbers.first() { line = *first; }
        }
    }
    line
}

fn same_class_file(a: &ClassFileDesc, b: &ClassFileDesc) -> bool {
    Path::new(&a.root) == Path::new(&b.root)
        && a.module == b.module
        && a.package_name == b.package_name
        && a.class_file_name == b.class_file_name
}

/// Raw bridge location → LSP location (`None` for class files when the client
/// lacks class file content support, like `JDTUtils.toUri` returning null).
/// `class_files` keeps the URI of each class file met so far: a search of a
/// library reports many matches per class file, and building its URI (the
/// project's view of the library, its attributes, the escaping) costs several
/// times the rest of a match.
fn to_location(ws: &Workspace, target: &Target, raw: &RawLocation, support: bool,
        class_files: &mut HashMap<String, Option<Url>>) -> Option<Location> {
    let uri = if let Some(cf) = &raw.class_file {
        if let Some(source) = crate::features::on_demand_source::source_location(&cf.root, &cf.package_name, &cf.class_file_name, true) {
            return Some(source);
        }
        if !support {
            return None;
        }
        let key = format!("{}\0{}\0{}\0{}\0{}", cf.root, cf.module.as_deref().unwrap_or("\u{1}"), cf.package_name,
            cf.class_file_name, cf.source_file_name.as_deref().unwrap_or("\u{1}"));
        class_files.entry(key).or_insert_with(|| {
            let uri = match &target.class_file {
                Some((desc, r)) if same_class_file(desc, cf) => {
                    let mut r = r.clone();
                    if r.source_file_name.is_none() {
                        r.source_file_name = cf.source_file_name.clone();
                    }
                    r.to_uri()
                }
                _ => class_file_uri(ws, &target.project, cf),
            };
            Url::parse(&uri).ok()
        }).clone()?
    } else {
        Url::parse(raw.uri.as_ref()?).ok()?
    };
    Some(Location {
        uri,
        range: if raw.class_file.is_some() && raw.binary_range_unavailable { Range::default() } else { Range {
            start: Position { line: raw.start_line, character: raw.start_char },
            end: Position { line: raw.end_line, character: raw.end_char },
        } },
    })
}

/// Matches from which an answer is taken to be that of a library search.
const LARGE_ANSWER: usize = 10_000;

/// The locations of `outcome`; the rest of a large one is freed off the request.
fn locations_of(outcome: NavOutcome) -> Vec<Location> {
    let NavOutcome { locations, raw, .. } = outcome;
    if raw.len() >= LARGE_ANSWER {
        tokio::task::spawn_blocking(move || drop(raw));
    }
    locations
}

struct NavOutcome {
    locations: Vec<Location>,
    raw: Vec<RawLocation>,
    null_result: bool,
    search_count: usize,
}

async fn nav(d: &Dispatcher, uri: &Url, pos: Position, op: &str, include_declaration: bool) -> Option<NavOutcome> {
    nav_with_preferences(d, uri, pos, op, include_declaration, prefs()).await
}

/// `nav` over the whole workspace, as JDT's search scope is: after the
/// projects `uri` sees, the projects that see it. A library element
/// (`binary`) may be used by any project.
async fn nav_workspace(d: &Dispatcher, uri: &Url, pos: Position, op: &str, include_declaration: bool, binary: bool) -> Option<NavOutcome> {
    let mut outcome = nav(d, uri, pos, op, include_declaration).await?;
    let contexts = if binary {
        d.project_contexts().await.into_iter().filter(|(name, ..)| name.is_some()).map(|(_, ctx, _)| ctx).collect()
    } else {
        d.dependent_contexts(uri).await
    };
    if contexts.is_empty() {
        return Some(outcome);
    }
    let first = resolve_target(d, uri).await?;
    let mut searched: HashSet<String> = first.ctx.files.keys().cloned().collect();
    let text = first.ctx.files.get(uri.as_str()).cloned();
    for mut ctx in contexts {
        let new: HashSet<String> = ctx.files.keys().filter(|file| !searched.contains(*file)).cloned().collect();
        if new.is_empty() {
            continue;
        }
        if let (Some(text), false) = (&text, ctx.files.contains_key(uri.as_str())) {
            ctx.files.insert(uri.to_string(), text.clone());
        }
        if let Some(more) = nav_in(d, uri, pos, op, include_declaration, prefs(), Some(ctx)).await {
            // The libraries of every project were part of the first search.
            for (location, raw) in more.locations.into_iter().zip(more.raw) {
                if new.contains(location.uri.as_str()) {
                    outcome.locations.push(location);
                    outcome.raw.push(raw);
                }
            }
        }
        searched.extend(new);
    }
    if outcome.search_count > 1 && outcome.locations.len() == outcome.raw.len() {
        // Field and accessor searches are reported one after the other.
        let mut pairs: Vec<_> = outcome.locations.into_iter().zip(outcome.raw).collect();
        pairs.sort_by_key(|(_, raw)| raw.search_index);
        (outcome.locations, outcome.raw) = pairs.into_iter().unzip();
    }
    Some(outcome)
}

async fn nav_with_preferences(d: &Dispatcher, uri: &Url, pos: Position, op: &str, include_declaration: bool, p: NavPrefs) -> Option<NavOutcome> {
    nav_in(d, uri, pos, op, include_declaration, p, None).await
}

/// `other`: the sources and classpath of another project to search in.
async fn nav_in(d: &Dispatcher, uri: &Url, pos: Position, op: &str, include_declaration: bool, p: NavPrefs, other: Option<RequestContext>) -> Option<NavOutcome> {
    if !d.is_ecj_ready().await {
        return None;
    }
    let mut target = resolve_target(d, uri).await?;
    let with_libraries = other.is_none() && !super::preferences::search_scope_project_only();
    if let Some(ctx) = other {
        target.ctx = ctx;
    }
    let ws = workspace(d);
    let RequestContext { files, classpath, source_level, options } = clone_ctx(&target.ctx);
    let system_modules = if with_libraries && op == "references" && p.class_file_contents_support {
        system_modules(d, &target).await
    } else { None };
    let libraries = if with_libraries && op == "references" && p.class_file_contents_support {
        let mut roots = Vec::new();
        for project in &ws.projects {
            for library in &project.libraries {
                if super::preferences::search_scope_main() && library.is_test { continue; }
                let path = library.path.to_string_lossy().into_owned();
                if !roots.contains(&path) { roots.push(path); }
            }
        }
        for path in &classpath {
            if !roots.contains(path) { roots.push(path.clone()); }
        }
        if options.get(crate::project::INCLUDE_RUNNING_VM).is_none_or(|include| include != "false")
            && !roots.iter().any(|path| path.ends_with("/jrt-fs.jar")) {
            roots.push("jrt".into());
        }
        Some(roots)
    } else { None };
    let search_classpath = libraries.as_ref().map(|libraries| {
        let mut paths = Vec::new();
        for library in libraries {
            if library != "jrt" && !paths.contains(library) { paths.push(library.clone()); }
        }
        for path in &classpath {
            if !paths.contains(path) { paths.push(path.clone()); }
        }
        paths
    });
    let req = BridgeRequest::NavData {
        id: next_id(),
        files,
        classpath,
        source_level,
        options,
        uri: target.uri.clone(),
        op: op.to_owned(),
        line: pos.line,
        character: pos.character,
        class_file: target.class_file.as_ref().map(|(d, _)| d.clone()),
        source_attachments: source_attachments(&ws),
        include_class_files: p.class_file_contents_support,
        include_decompiled: p.include_decompiled_sources,
        include_declaration,
        include_accessors: p.include_accessors,
        libraries,
        search_classpath,
        skip_libraries: Vec::new(),
        search_keys: Vec::new(),
        system_modules,
    };
    match d.send_request(req).await {
        Ok(BridgeResponse::NavData { mut locations, null_result, search_keys, source_outlines, binary_source_types, .. }) => {
            let outlines: HashMap<_, _> = source_outlines.into_iter().map(|(identity, facts)|
                (identity, super::semantic::source_mapper_type_ranges(&facts))).collect();
            if op == "references" && super::preferences::search_scope_project_only() {
                locations.retain(|raw| raw.class_file.is_none());
            }
            for raw in &mut locations {
                let Some(desc) = &mut raw.class_file else { continue };
                let identity = raw.binary_source_identity.clone().unwrap_or_else(|| format!("{}|{}|{}|{}", desc.root,
                    desc.module.as_deref().unwrap_or("null"), desc.package_name, desc.source_file_name.as_deref().unwrap_or("null")));
                let Some(types) = outlines.get(&identity) else { continue };
                let position = (raw.start_line, raw.start_char);
                if let Some((name, _)) = types.iter().filter(|(_, (range, _))|
                    (range.sl, range.sc) <= position && position < (range.el, range.ec))
                    .max_by_key(|(_, (range, _))| (range.sl, range.sc)) {
                    desc.class_file_name = format!("{name}.class");
                }
            }
            if op == "references" && search_keys.as_ref().is_none_or(|keys| keys.len() <= 1) {
                binary_reference::resolve_members(&mut locations, &binary_source_types);
            }
            if op == "references" {
                // MatchLocator traverses each binary source unit's fields,
                // methods, then member types. A declaration-only class file
                // participates in the same document order as reference hits.
                let mut roots = HashMap::new();
                let mut source_documents = HashMap::new();
                for raw in &locations {
                    if let Some(desc) = &raw.class_file {
                        let rank = roots.len();
                        roots.entry(desc.root.clone()).or_insert(rank);
                    } else if let Some(uri) = &raw.uri {
                        let rank = source_documents.len();
                        source_documents.entry(uri.clone()).or_insert(rank);
                    }
                }
                locations.sort_by_cached_key(|raw| {
                    let Some(desc) = &raw.class_file else {
                        // MemberDeclarationVisitor reports lambda members
                        // before the remaining matches of their enclosing
                        // method. Preserve the original document order.
                        let method = raw.syntax_ancestors.iter().find(|node| node.kind == "MethodDeclaration");
                        let lambda = raw.syntax_ancestors.iter().any(|node| node.kind == "LambdaExpression");
                        let ancestry = vec![method.map_or(raw.start_offset, |node| node.start),
                            usize::from(!lambda), raw.start_offset];
                        let rank = raw.uri.as_ref().and_then(|uri| source_documents.get(uri)).copied().unwrap_or(0);
                        return (raw.search_index, 0, rank, String::new(), String::new(), ancestry);
                    };
                    let mut ancestry = Vec::new();
                    for (index, node) in raw.syntax_ancestors.iter().enumerate() {
                        let category = match node.kind.as_str() {
                            "TypeDeclaration" | "EnumDeclaration" | "RecordDeclaration"
                                | "AnnotationTypeDeclaration" | "AnonymousClassDeclaration" | "LambdaExpression" => 3,
                            "MethodDeclaration" => 2,
                            "FieldDeclaration" | "Initializer" | "EnumConstantDeclaration" => 1,
                            _ => continue,
                        };
                        ancestry.extend([category, node.start]);
                        if matches!(node.kind.as_str(), "MethodDeclaration" | "FieldDeclaration" | "Initializer") {
                            // Declaration matches precede member traversal.
                            // Nested members and type-parameter bounds precede
                            // the remaining header/body reference matches.
                            let nested_member = raw.syntax_ancestors[index + 1..].iter().any(|node|
                                node.kind == "LambdaExpression" || node.binary_name.is_some());
                            ancestry.push(if node.name_start == Some(raw.start_offset) { 0 } else {
                                1 + usize::from(!nested_member && (node.compiler_bits & 2 != 0
                                    || !raw.syntax_ancestors.iter().any(|ancestor| ancestor.kind == "TypeParameter")))
                            });
                        }
                    }
                    if raw.binary_source_identity.is_some() {
                        ancestry.extend([0, raw.start_line as usize, raw.start_char as usize]);
                    } else {
                        // Without attached source the declared members of a class
                        // file are reported in the order the bridge found them.
                        ancestry.clear();
                    }
                    // PossibleMatch groups attached source siblings after
                    // sorting their class-file document paths. The first
                    // indexed class file determines the unit's position.
                    let document = raw.binary_source_identity.as_deref().and_then(|identity| binary_source_types.get(identity))
                        .and_then(|unit| unit["candidates"].as_array()).and_then(|candidates| candidates.first())
                        .and_then(|facts| facts["classFile"]["classFileName"].as_str()).unwrap_or(&desc.class_file_name);
                    let source = format!("{}/{}", desc.package_name.replace('.', "/"), document);
                    let module = desc.module.as_ref().map(|name| format!("{name}/")).unwrap_or_default();
                    (raw.search_index, 1, roots[&desc.root], module, source, ancestry)
                });
            }
            let other_sources = if op == "definition" {
                ["aspectj", "kotlin", "groovy", "scala"].iter().any(|language| super::preferences::get_bool(&format!("java.jdt.ls.{language}Support.enabled")).unwrap_or(false))
            } else { false };
            let mut out: Vec<Location> = Vec::new();
            let mut class_files = HashMap::new();
            for raw in &locations {
                let source = other_sources.then(|| other_source_location(&ws, &target, raw)).flatten();
                if let Some(l) = source.or_else(|| to_location(&ws, &target, raw, p.class_file_contents_support, &mut class_files)) {
                    // JDT reports each reference match, including coincident
                    // matches from separate searches. Keep those occurrences;
                    // a linear scan per match also makes large JDK searches
                    // quadratic in the number of results.
                    if op == "references" || op == "highlight" || !out.contains(&l) {
                        out.push(l);
                    }
                }
            }
            if locations.len() >= LARGE_ANSWER {
                // What a library search read from the bridge is a few million
                // small allocations: freeing them is not what its answer waits for.
                let read = (outlines, binary_source_types, class_files);
                tokio::task::spawn_blocking(move || drop(read));
            }
            Some(NavOutcome { locations: out, raw: locations, null_result, search_count: search_keys.as_ref().map_or(0, Vec::len) })
        }
        Ok(BridgeResponse::Error { message, .. }) => {
            tracing::warn!("navData {op} failed: {message}");
            None
        }
        Ok(other) => {
            tracing::warn!("navData {op}: unexpected response {other:?}");
            None
        }
        Err(e) => {
            tracing::warn!("navData {op} error: {e}");
            None
        }
    }
}

fn clone_ctx(c: &RequestContext) -> RequestContext {
    RequestContext {
        files: c.files.clone(),
        classpath: c.classpath.clone(),
        source_level: c.source_level.clone(),
        options: c.options.clone(),
    }
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `textDocument/definition` (`NavigateToDefinitionHandler.definition`):
/// a list, empty when nothing is found.  `None` means the bridge could not
/// answer (the caller may fall back to syntax-only navigation).
pub async fn definition(d: &Dispatcher, uri: &Url, pos: Position) -> Option<Vec<Location>> {
    if !is_resolvable(d, uri) {
        return Some(Vec::new());
    }
    nav(d, uri, pos, "definition", false).await.map(|o| o.locations)
}

/// `textDocument/typeDefinition` (`NavigateToTypeDefinitionHandler`): `null` when nothing is found.
pub async fn type_definition(d: &Dispatcher, uri: &Url, pos: Position) -> Option<Option<Vec<Location>>> {
    if !is_resolvable(d, uri) {
        return Some(None);
    }
    nav(d, uri, pos, "typeDefinition", false).await.map(|o| {
        if o.null_result || o.locations.is_empty() {
            None
        } else {
            Some(o.locations)
        }
    })
}

/// `textDocument/declaration` (`NavigateToDeclarationHandler`).
pub async fn declaration(d: &Dispatcher, uri: &Url, pos: Position) -> Option<Vec<Location>> {
    if !is_resolvable(d, uri) {
        return Some(Vec::new());
    }
    nav(d, uri, pos, "declaration", false).await.map(|o| o.locations)
}

/// `java/findLinks` (`FindLinksHandler.findLinks`): `LinkLocation`s as JSON.
pub async fn find_links(d: &Dispatcher, uri: &Url, pos: Position, link_type: &str) -> Vec<Value> {
    if link_type != "superImplementation" || !is_resolvable(d, uri) {
        return Vec::new();
    }
    let Some(outcome) = nav(d, uri, pos, "superImplementation", false).await else { return Vec::new() };
    outcome
        .locations
        .iter()
        .zip(&outcome.raw)
        .map(|(location, raw)| {
            json!({
                "displayName": raw.display_name,
                "kind": "method",
                "uri": location.uri,
                "range": location.range,
            })
        })
        .collect()
}

/// `textDocument/implementation` (`ImplementationsHandler.findImplementations`).
pub async fn implementation(d: &Dispatcher, uri: &Url, pos: Position) -> Option<Vec<Location>> {
    if !is_resolvable(d, uri) {
        return Some(Vec::new());
    }
    let semantic = super::semantic::Semantic::new(d).await;
    let binary = semantic.select(uri, pos).await
        .is_some_and(|(selection, _)| selection.select.first().is_some_and(|element| !element.from_source));
    let mut locations = nav_workspace(d, uri, pos, "implementation", false, binary).await?.locations;
    if prefs().class_file_contents_support {
        binary_implementations::append(d, uri, pos, &mut locations).await;
    }
    Some(locations)
}

/// `textDocument/references` (`ReferencesHandler.findReferences`).
pub async fn references(d: &Dispatcher, uri: &Url, pos: Position, include_declaration: bool) -> Option<Vec<Location>> {
    if !is_resolvable(d, uri) {
        return Some(Vec::new());
    }
    // Which searches the request makes, before running any: the search for a
    // source method is answered by the semantic index below, and the bridge's
    // own search (every file naming the method, resolved and visited) would be
    // thrown away.
    let targets = nav(d, uri, pos, "referenceTargets", include_declaration).await?;
    // Field/accessor searches are concatenated in search order.
    if targets.search_count > 1 {
        return Some(locations_of(nav_workspace(d, uri, pos, "references", include_declaration, false).await?));
    }
    let mut local_declaration = None;
    let semantic = super::semantic::Semantic::new(d).await;
    let selection = semantic.select(uri, pos).await;
    let source_method = selection.as_ref().is_some_and(|(selection, _)| selection.select.first()
        .is_some_and(|element| element.from_source && element.kind == "method" && element.has_source_location()));
    let binary = selection.as_ref().is_some_and(|(selection, _)| selection.select.first().is_some_and(|element| !element.from_source));
    let local = selection.as_ref().is_some_and(|(selection, _)| selection.selected_kind.as_deref() == Some("local"));
    let mut locations = if source_method { Vec::new() } else if local {
        locations_of(nav(d, uri, pos, "references", include_declaration).await?)
    } else {
        locations_of(nav_workspace(d, uri, pos, "references", include_declaration, binary).await?)
    };
    if let Some((selection, _)) = selection {
        if include_declaration && selection.selected_kind.as_deref() == Some("local") && !selection.selected_parameter {
            // LocalVariablePattern reports its uses, then its declaration.
            local_declaration = nav(d, uri, pos, "definition", false).await
                .and_then(|definition| definition.locations.into_iter().next());
        }
        if let Some(method) = selection.select.first()
            .filter(|element| element.from_source && element.kind == "method" && element.has_source_location()) {
            let (matches, _) = semantic.references(method, "references").await;
            // OrLocator resolves a static import against its declaring type;
            // a method reference/declaration pair consequently reports no
            // import match. A references-only MethodLocator reports it.
            locations = matches.into_iter().filter(|m| m.accurate
                && !(include_declaration && m.enclosing_kind.as_deref() == Some("import"))).filter_map(|m|
                Some(Location { uri: Url::parse(&m.uri).ok()?, range: m.range.to_lsp() })).collect();
            if include_declaration {
                for declaration in semantic.declared_methods(&method.key).await {
                    if declaration.key == method.key || declaration.overrides.contains(&method.key) {
                        if let (Some(uri), Some(range)) = (declaration.uri, declaration.name_range) {
                            if let Ok(uri) = Url::parse(&uri) {
                                locations.push(Location { uri, range: range.to_lsp() });
                            }
                        }
                    }
                }
            }
        }
    }
    let mut ordered: Vec<_> = locations.drain(..).enumerate().collect();
    ordered.sort_by_cached_key(|(index, location)| {
        let declaration = local_declaration.as_ref() == Some(location);
        if location.uri.scheme() == "file" {
            (declaration, 0, location.uri.to_string(), super::java_element::source_reference_order(&d.store, location.uri.as_str(), location.range))
        } else {
            (declaration, 1, String::new(), vec![*index])
        }
    });
    Some(ordered.into_iter().map(|(_, location)| location).collect())
}

/// `textDocument/documentHighlight` (`DocumentHighlightHandler.documentHighlight`).
pub async fn document_highlight(d: &Dispatcher, uri: &Url, pos: Position) -> Option<Vec<DocumentHighlight>> {
    if !is_resolvable(d, uri) {
        return Some(Vec::new());
    }
    let mut o = nav(d, uri, pos, "highlight", false).await?;
    if uri.scheme() != "jdt" {
        if let Ok(ast) = crate::semantic_ast::fetch(d, uri).await {
            use crate::semantic_ast::{finder::NodeFinder, NodeKind};
            let doc = crate::analysis::semantic::diagnostics::Doc16::new(ast.text());
            for raw in &mut o.raw {
                let start = doc.to_offset(raw.start_line, raw.start_char).max(0) as usize;
                let end = doc.to_offset(raw.end_line, raw.end_char).max(0) as usize;
                let finder = NodeFinder::new(ast.root(), start, end.saturating_sub(start));
                let Some(node) = finder.covered.or(finder.covering) else { continue };
                if node.location_is("name") && node.parent().is_some_and(|parent| {
                    matches!(parent.kind(), NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration)
                }) {
                    raw.kind = 3;
                }
                if node.is(NodeKind::QualifiedName)
                    && node.binding().is_some_and(|binding| binding.is_method() || binding.is_variable())
                    && node.ancestors().any(|parent| parent.is(NodeKind::ImportDeclaration) && parent.flag("static")) {
                    if let Some(name) = node.child("name") {
                        let range = doc.to_range(name.start() as i64, name.length() as i64);
                        raw.start_line = range.start.line;
                        raw.start_char = range.start.character;
                        raw.end_line = range.end.line;
                        raw.end_char = range.end.character;
                    }
                }
            }
            let offset = doc.to_offset(pos.line, pos.character).max(0) as usize;
            if let Some(node) = NodeFinder::new(ast.root(), offset, 0).covering {
                if let Some(method) = node.ancestor_or_self(|kind| kind == NodeKind::MethodDeclaration) {
                    if let Some(return_type) = method.child("returnType2") {
                        if node.is(NodeKind::ReturnStatement) || return_type.start() <= offset && offset < return_type.end() {
                            let start = doc.to_range(return_type.start() as i64, return_type.length() as i64).start;
                            if let Some(i) = o.raw.iter().position(|r| r.start_line == start.line && r.start_char == start.character) {
                                // MethodExitsFinder emits exits before the return type.
                                let return_type = o.raw.remove(i);
                                o.raw.push(return_type);
                            }
                        }
                    }
                }
            }
        }
    }
    Some(
        o.raw
            .iter()
            .map(|r| DocumentHighlight {
                range: Range {
                    start: Position { line: r.start_line, character: r.start_char },
                    end: Position { line: r.end_line, character: r.end_char },
                },
                kind: Some(match r.kind {
                    3 => DocumentHighlightKind::WRITE,
                    1 => DocumentHighlightKind::TEXT,
                    _ => DocumentHighlightKind::READ,
                }),
            })
            .collect(),
    )
}

/// Whether the URI can name a type root at all (an open/workspace document
/// or a class file); anything else yields the handlers' empty answer.
fn is_resolvable(d: &Dispatcher, uri: &Url) -> bool {
    classfile::is_class_file_uri(uri) || d.store.contains(uri)
}

/// `java/classFileContents` (`ContentProviderManager.getContent`): attached
/// source, else the FernFlower-decompiled class, else "".
pub async fn class_file_contents(d: &Dispatcher, uri: &str) -> String {
    class_file_document(d, uri).await.map(|(text, _)| text).unwrap_or_default()
}

/// Text and whether it comes from a source attachment rather than a decompiler.
pub async fn class_file_document(d: &Dispatcher, uri: &str) -> Option<(String, bool)> {
    let result = class_file_result(d, uri).await?;
    (!result.content.is_empty()).then_some((result.content, result.attached_source))
}

/// Provider policy and decompiler line mappings are owned by Rust.
pub async fn class_file_result(d: &Dispatcher, uri: &str) -> Option<super::content_provider::DecompilerResult> {
    use super::content_provider::{Descriptor, Manager, Monitor, Preferences};
    if !d.is_ecj_ready().await {
        return None;
    }
    let ws = workspace(d);
    let desc = if uri.starts_with("jdt:") {
        match class_file_target(&ws, uri) {
            Some((desc, _)) => desc,
            None => return None,
        }
    } else {
        // A `.class` file on disk.
        let Some(path) = Url::parse(uri).ok().and_then(|u| u.to_file_path().ok()) else { return None };
        if !path.is_file() || path.extension().is_none_or(|e| e != "class") {
            return None;
        }
        ClassFileDesc {
            root: path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            module: None,
            package_name: String::new(),
            class_file_name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            source_file_name: None,
        }
    };
    let attachments = source_attachments(&ws);
    let preferences = Arc::new(Preferences {
        preferred: super::preferences::get("java.contentProvider.preferred")
            .and_then(|v| v.as_array().map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect())),
    });
    let descriptors = [("sourceContentProvider", "0", None, "source"),
        ("fernflowerContentProvider", "2147483647", Some(r".+\.class.*"), "fernflower")]
        .into_iter().map(|(id, priority, pattern, provider)| {
            let desc = desc.clone();
            let attachments = attachments.clone();
            Descriptor::new(id, Some(priority), pattern, move || {
                Ok(Some(Box::new(BridgeContentProvider { dispatcher: d, class_file: desc.clone(),
                    attachments: attachments.clone(), provider })))
            }).expect("built-in provider URI pattern")
        }).collect();
    Some(Manager::new(preferences, descriptors).get_content_result(uri, &Monitor::default()).await)
}

struct BridgeContentProvider<'a> {
    dispatcher: &'a Dispatcher,
    class_file: ClassFileDesc,
    attachments: HashMap<String, String>,
    provider: &'static str,
}

impl super::content_provider::ContentProvider for BridgeContentProvider<'_> {
    fn is_decompiler(&self) -> bool { true }
    fn provide<'a>(&'a mut self, _source: super::content_provider::Source<'a>, _monitor: &'a super::content_provider::Monitor)
        -> futures::future::BoxFuture<'a, Result<Option<super::content_provider::DecompilerResult>, String>> {
        Box::pin(async move {
            let req = BridgeRequest::ClassFileContents { id: next_id(), class_file: self.class_file.clone(),
                source_attachments: self.attachments.clone(), provider: Some(self.provider.into()) };
            match self.dispatcher.send_request(req).await {
                Ok(BridgeResponse::ClassFileContents { contents, available: true, attached_source, raw_line_mappings, .. }) => {
                    let mut result = if self.provider == "fernflower" {
                        super::content_provider::fernflower_result(contents, raw_line_mappings.as_deref())
                    } else { super::content_provider::DecompilerResult::text(contents) };
                    result.attached_source = attached_source;
                    Ok(Some(result))
                }
                Ok(BridgeResponse::ClassFileContents { .. }) => Ok(None),
                Ok(response) => Err(format!("Unexpected class-file response: {response:?}")),
                Err(error) => Err(error.to_string()),
            }
        })
    }
}

/// `ClassFileUtil.getURI(project, fqn)`: the URI of a source or binary type
/// (backs the `jdtls-rust.classFileUri` command used by the test harness).
pub async fn type_uri(d: &Dispatcher, project: &str, fqn: &str) -> Option<String> {
    if !d.is_ecj_ready().await {
        return None;
    }
    let ws = workspace(d);
    let RequestContext { files, classpath, source_level, .. } = d.context_for_project_name(project).await;
    let req = BridgeRequest::ClassFileInfo { id: next_id(), files, classpath, source_level, fqn: fqn.to_owned() };
    match d.send_request(req).await {
        Ok(BridgeResponse::ClassFileInfo { source_uri: Some(uri), .. }) => Some(uri),
        Ok(BridgeResponse::ClassFileInfo { class_file: Some(desc), .. }) => {
            let name = ws.project(project).map(|p| p.name.clone()).unwrap_or_else(|| DEFAULT_PROJECT_NAME.to_owned());
            Some(class_file_uri(&ws, &name, &desc))
        }
        _ => None,
    }
}

#[cfg(test)]
mod syntax_server_test {
    use super::*;
    use tower_lsp::lsp_types::Position;

    #[tokio::test]
    async fn test_definition() {
        // The upstream test runtime supplies TestVMType's rtstubs.jar.
        // Its PrintStream class has no SourceFile attribute.
        let fixture = crate::features::lifecycle::resource_marker_fixture::Fixture::for_project(
            "../syntaxserver/projects/maven/salut4", crate::project::ImportSettings::jdtls_defaults(), "21").await;
        let file = fixture.root.join("src/main/java/java/Foo.java");
        let uri = Url::from_file_path(&file).unwrap();
        fixture.open(&uri, &std::fs::read_to_string(file).unwrap());
        let mut locations = nav_with_preferences(&fixture.dispatcher, &uri, Position::new(10,22), "definition", false,
            NavPrefs { class_file_contents_support: true, ..Default::default() }).await.expect("locations").locations;
        assert_eq!(1, locations.len(), "{locations:?}");
        // SyntaxLanguageServer replaces the fragment using this same production function.
        let target = crate::features::syntax_server::mark_uri(&locations.remove(0).uri);
        assert_eq!("jdt", target.scheme());
        assert!(target.path().ends_with("PrintStream.class"), "{target}");
        assert_eq!(Some(crate::features::syntax_server::SYNTAX_SERVER_ID), target.fragment(), "{target}");
    }
}
