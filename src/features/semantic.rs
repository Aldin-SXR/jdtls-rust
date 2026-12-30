//! Client for the bridge's binding-resolved semantic index
//! (`SemanticIndexService.java`): element selection (`codeSelect`), the JDT
//! search engine's reference matching, callees, implementations and type
//! hierarchies.  The bridge only returns data (element descriptors and
//! matches); the features in this module tree shape it into LSP results.
//!
//! Every query runs per project: each imported project (and the default
//! project of virtual documents) is indexed with its own classpath and
//! compliance, and only its own files are indexed (the other files of its
//! closure are visible for binding resolution).  Workspace-wide queries
//! merge the per-project answers.

use crate::analysis::dispatcher::{Dispatcher, RequestContext};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use tower_lsp::lsp_types::{Position, Range, Url};

/// A range in LSP coordinates as sent by the bridge.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct Rng {
    pub sl: u32,
    pub sc: u32,
    pub el: u32,
    pub ec: u32,
}

impl Rng {
    pub fn to_lsp(self) -> Range {
        Range {
            start: Position { line: self.sl, character: self.sc },
            end: Position { line: self.el, character: self.ec },
        }
    }
}

/// Element descriptor: a JDT `IMember` (type, method, constructor, field,
/// enum constant or initializer), from source or from a class file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Elem {
    pub key: String,
    pub kind: String,
    pub name: String,
    pub type_kind: Option<String>,
    pub flags: i64,
    pub deprecated: bool,
    pub from_source: bool,
    pub anonymous: bool,
    pub local: bool,
    pub implicit_type: bool,
    pub default_constructor: bool,
    pub fqn: Option<String>,
    pub declaring_type_key: Option<String>,
    pub declaring_type_fqn: Option<String>,
    pub package_name: Option<String>,
    pub type_chain: Vec<String>,
    pub params: Vec<String>,
    pub param_sigs: Vec<String>,
    pub varargs: bool,
    pub return_type: Option<String>,
    pub type_params: Vec<String>,
    pub occurrence: u32,
    pub uri: Option<String>,
    pub range: Option<Rng>,
    pub name_range: Option<Rng>,
    pub archive: Option<String>,
    pub module: Option<String>,
    pub class_file: Option<String>,
    pub superclass_key: Option<String>,
    pub interface_keys: Vec<String>,
    pub overrides: Vec<String>,
    pub constructor_keys: Vec<String>,
    /// Whether the raw binary member exists in its selected class file.
    pub binary_model_valid: Option<bool>,
    pub model_handle: Option<String>,
}

pub const ACC_PRIVATE: i64 = 0x0002;
pub const ACC_STATIC: i64 = 0x0008;
pub const ACC_FINAL: i64 = 0x0010;
pub const ACC_ABSTRACT: i64 = 0x0400;

impl Elem {
    pub fn is_type(&self) -> bool {
        self.kind == "type"
    }
    pub fn is_method_like(&self) -> bool {
        self.kind == "method" || self.kind == "constructor"
    }
    pub fn is_interface(&self) -> bool {
        matches!(self.type_kind.as_deref(), Some("interface") | Some("annotation"))
    }
    pub fn has_flag(&self, flag: i64) -> bool {
        self.flags & flag != 0
    }
    /// A source element whose location is known (its file was indexed).
    pub fn has_source_location(&self) -> bool {
        self.uri.is_some() && self.range.is_some()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelectResult {
    pub select: Vec<Elem>,
    pub selected_kind: Option<String>,
    pub selected_parameter: bool,
    pub enclosing: Option<Elem>,
    pub primary_type: Option<Elem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Match {
    pub uri: String,
    pub range: Rng,
    pub accurate: bool,
    pub javadoc: bool,
    pub enclosing: Option<String>,
    pub enclosing_kind: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ReferencesResult {
    matches: Vec<Match>,
    elements: HashMap<String, Elem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Call {
    callee: String,
    range: Option<Rng>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CalleesResult {
    calls: Vec<Call>,
    elements: HashMap<String, Elem>,
    references: Vec<AllocationFact>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AllocationFact {
    pub anonymous_allocation: bool,
    pub allocated_superclass: Option<String>,
    pub allocated_interfaces: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ElementsResult {
    elements: Vec<Elem>,
}

/// Only the compiler facts needed to locate source method declarations.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MethodDeclaration {
    pub key: String,
    pub overrides: Vec<String>,
    pub uri: Option<String>,
    pub name_range: Option<Rng>,
}

#[derive(Default, Deserialize)]
struct MethodDeclarationsResult {
    elements: Vec<MethodDeclaration>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ElementResult {
    element: Option<Elem>,
}

/// One type of a hierarchy, with the matching method for method hierarchies.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HierarchyEntry {
    #[serde(rename = "type")]
    pub ty: Elem,
    pub method: Option<Elem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct HierarchyResult {
    items: Vec<HierarchyEntry>,
    lambdas: Vec<LambdaFact>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LambdaFact {
    owner: Elem,
    functional_type_key: String,
    ordinal: u32,
    range: Rng,
    name_range: Rng,
}

/// A project's search context.
pub struct ProjectContext {
    pub project: Option<String>,
    pub ctx: RequestContext,
    pub owned: std::sync::Arc<Vec<String>>,
}

pub struct Semantic<'a> {
    pub dispatcher: &'a Dispatcher,
    contexts: Vec<ProjectContext>,
}

impl<'a> Semantic<'a> {
    pub async fn new(dispatcher: &'a Dispatcher) -> Semantic<'a> {
        let contexts = dispatcher
            .project_contexts()
            .await
            .into_iter()
            .map(|(project, ctx, owned)| ProjectContext { project, ctx, owned })
            .collect();
        Semantic { dispatcher, contexts }
    }

    pub fn contexts(&self) -> &[ProjectContext] {
        &self.contexts
    }

    /// The context whose project owns `uri`.
    pub fn context_of(&self, uri: &str) -> Option<&ProjectContext> {
        if let Some(reference) = crate::classfile::ClassFileRef::parse(uri) {
            return self.context_named(Some(&reference.project));
        }
        self.contexts.iter().find(|c| c.owned.iter().any(|u| u == uri))
    }

    fn context_named(&self, project: Option<&str>) -> Option<&ProjectContext> {
        let project = project.filter(|p| *p != crate::project::DEFAULT_PROJECT_NAME);
        self.contexts.iter().find(|c| c.project.as_deref() == project)
    }

    async fn query(&self, pc: &ProjectContext, mut query: Value) -> Option<Value> {
        // The bridge takes every file as owned when none are named.
        if pc.owned.len() != pc.ctx.files.len() {
            query["owned"] = json!(&*pc.owned);
        }
        if let Some(uri) = query["uri"].as_str() {
            let binary = {
                let ws = self.dispatcher.workspace.read().unwrap();
                super::navigation::class_file_target(&ws, uri)
                    .map(|(desc, _)| (desc, super::navigation::source_attachments(&ws)))
            };
            if let Some((desc, attachments)) = binary {
                query["classFile"] = json!(desc);
                query["sourceAttachments"] = json!(attachments);
            }
        }
        let op = query["op"].clone();
        match self.dispatcher.semantic_search(&pc.ctx, query).await {
            Ok(mut v) => {
                strip_nulls(&mut v);
                tracing::debug!("semantic {op} ({:?}, {} files): {}", pc.project, pc.ctx.files.len(), v.to_string().chars().take(1500).collect::<String>());
                Some(v)
            }
            Err(e) => {
                tracing::warn!("semantic search failed: {e}");
                None
            }
        }
    }

    /// `ICodeAssist.codeSelect` plus `ITypeRoot.getElementAt` at `pos`.
    pub async fn select(&self, uri: &Url, pos: Position) -> Option<(SelectResult, Option<String>)> {
        let pc = self.context_of(uri.as_str())?;
        let v = self
            .query(pc, json!({ "op": "select", "uri": uri.as_str(), "line": pos.line, "character": pos.character }))
            .await?;
        let mut r: SelectResult = serde_json::from_value(v).ok()?;
        for e in r.select.iter_mut() {
            self.complete(e).await;
        }
        Some((r, pc.project.clone()))
    }

    /// Fill in the location of a source element declared in a file another
    /// project owns.
    pub async fn complete(&self, e: &mut Elem) {
        if e.has_source_location() {
            return;
        }
        if !e.from_source {
            self.complete_binary(e).await;
            return;
        }
        for pc in &self.contexts {
            if let Some(v) = self.query(pc, json!({ "op": "element", "key": e.key })).await {
                if let Ok(ElementResult { element: Some(found) }) = serde_json::from_value::<ElementResult>(v) {
                    if found.has_source_location() {
                        *e = found;
                        return;
                    }
                }
            }
        }
    }

    /// Resolve binary declarations against their source attachment while
    /// preserving the binding's binary identity and parameter signatures.
    async fn complete_binary(&self, e: &mut Elem) {
        let fqn = if e.is_type() { e.fqn.as_deref() } else { e.declaring_type_fqn.as_deref() };
        let Some(fqn) = fqn else { return };
        for pc in &self.contexts {
            if e.module.is_none() && e.archive.as_ref().is_some_and(|archive| !pc.ctx.classpath.contains(archive)) {
                continue;
            }
            let Some(project) = pc.project.as_deref() else { continue };
            let Some(uri) = super::navigation::type_uri(self.dispatcher, project, fqn).await else { continue };
            if !uri.starts_with("jdt:") { continue; }
            let Some(v) = self.query(pc, json!({ "op": "element", "key": e.key, "uri": uri })).await else { continue };
            let Ok(ElementResult { element: Some(found) }) = serde_json::from_value::<ElementResult>(v) else { continue };
            if found.has_source_location() {
                e.uri = found.uri;
                e.range = found.range;
                e.name_range = found.name_range;
                return;
            }
        }
    }

    /// The types `uri` declares, local ones included, and the types they extend by key.
    pub async fn file_types(&self, uri: &str) -> Option<(Vec<Elem>, HashMap<String, Elem>)> {
        let pc = self.context_of(uri)?;
        let v = self.query(pc, json!({ "op": "fileTypes", "uri": uri })).await?;
        let types = serde_json::from_value(v["types"].clone()).ok()?;
        let mut supertypes: HashMap<String, Elem> = serde_json::from_value(v["supertypes"].clone()).ok()?;
        for e in supertypes.values_mut().filter(|e| e.from_source) {
            self.complete(e).await;
        }
        Some((types, supertypes))
    }

    /// Outlines of library types and of every type they lead to (`LibraryOutlineService`).
    pub async fn library_types(&self, uri: &str, names: &[String]) -> Option<Value> {
        let pc = self.context_of(uri).or_else(|| self.contexts.first())?;
        let attachments = {
            let ws = self.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
            super::navigation::source_attachments(&ws)
        };
        self.query(pc, json!({ "op": "libraryTypes", "names": names, "sourceAttachments": attachments })).await
    }

    pub async fn element(&self, key: &str, project: Option<&str>) -> Option<Elem> {
        let mut order: Vec<&ProjectContext> = Vec::new();
        if let Some(pc) = self.context_named(project) {
            order.push(pc);
        }
        order.extend(self.contexts.iter().filter(|c| c.project.as_deref() != project));
        let mut fallback = None;
        for pc in order {
            if let Some(v) = self.query(pc, json!({ "op": "element", "key": key })).await {
                if let Ok(ElementResult { element: Some(found) }) = serde_json::from_value::<ElementResult>(v) {
                    if !found.from_source || found.has_source_location() {
                        return Some(found);
                    }
                    fallback.get_or_insert(found);
                }
            }
        }
        fallback
    }

    /// Search matches for `target` in every project, sorted the way the JDT
    /// search engine reports them (by document path, then offset), with the
    /// descriptors of their enclosing members.  `mode` is `references` or
    /// `constructorsOf` (constructor references of a type).
    pub async fn references(&self, target: &Elem, mode: &str) -> (Vec<Match>, HashMap<String, Elem>) {
        let mut matches = Vec::new();
        let mut elements = HashMap::new();
        for pc in &self.contexts {
            let Some(v) = self.query(pc, json!({ "op": "references", "key": target.key, "mode": mode })).await else {
                continue;
            };
            let Ok(r) = serde_json::from_value::<ReferencesResult>(v) else { continue };
            matches.extend(r.matches);
            elements.extend(r.elements);
        }
        matches.sort_by_cached_key(|m| (path_of(&m.uri),
            super::java_element::source_reference_order(&self.dispatcher.store, &m.uri, m.range.to_lsp()),
            m.range.sl, m.range.sc));
        (matches, elements)
    }

    /// Caller searches include attached binary units as well as workspace sources.
    pub async fn caller_references(&self, target: &Elem, mode: &str) -> (Vec<Match>, HashMap<String, Elem>) {
        let (mut matches, mut elements) = self.references(target, mode).await;
        let ws = self.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
        let attachments = super::navigation::source_attachments(&ws);
        let mut seen = std::collections::HashSet::new();
        let owner = target.uri.as_deref().and_then(|uri| self.context_of(uri)).or_else(|| self.contexts.first())
            .filter(|_| !super::preferences::search_scope_project_only());
        for pc in owner.into_iter() {
            let position = target.name_range.unwrap_or_default();
            let modules = if let Some(image) = pc.ctx.classpath.iter().find(|path| path.ends_with("/jrt-fs.jar")) {
                super::navigation::module_descriptors(self.dispatcher, &pc.ctx, target.uri.as_deref().unwrap_or(""), image).await
                    .map(|facts| crate::project::runtime::default_system_modules(&facts, &pc.ctx.source_level))
            } else { None };
            let Some(data) = self.query(pc, json!({"op":"binaryReferences", "key":target.key,
                "uri":target.uri, "line":position.sl, "character":position.sc,
                "sourceAttachments":attachments, "systemModules":modules})).await else { continue };
            let facts: HashMap<String, Value> = serde_json::from_value(data["binarySourceTypes"].clone()).unwrap_or_default();
            let identity = |desc: &crate::classfile::ClassFileDesc, offset: usize| format!("{}|{}|{}|{}|{}",
                desc.root, desc.module.as_deref().unwrap_or("null"), desc.package_name,
                desc.source_file_name.as_deref().unwrap_or("null"), offset);
            let mut members = HashMap::new();
            let mut locations = Vec::new();
            for value in data["locations"].as_array().into_iter().flatten() {
                let Ok(location) = serde_json::from_value::<crate::analysis::semantic::protocol::RawLocation>(value.clone()) else { continue };
                let Ok(member) = serde_json::from_value::<Elem>(value["enclosingMember"].clone()) else { continue };
                let Some(desc) = &location.class_file else { continue };
                members.insert(identity(desc, location.start_offset), (member, value["lambdaAncestors"].clone()));
                locations.push(location);
            }
            super::navigation::binary_reference::resolve_members(&mut locations, &facts);
            for location in locations {
                let Some(desc) = &location.class_file else { continue };
                let id = identity(desc, location.start_offset);
                if !seen.insert(id.clone()) { continue; }
                let Some((mut member, lambdas)) = members.get(&id).cloned() else { continue };
                let project = pc.project.as_deref().unwrap_or(crate::project::DEFAULT_PROJECT_NAME);
                let uri = super::navigation::class_file_uri(&ws, project, desc);
                member.from_source = false;
                member.uri = Some(uri.clone());
                member.archive = Some(desc.root.clone());
                member.module = desc.module.clone();
                member.class_file = Some(desc.class_file_name.clone());
                member.package_name = Some(desc.package_name.clone());
                let owner = desc.class_file_name.trim_end_matches(".class");
                member.declaring_type_fqn = Some(if desc.package_name.is_empty() { owner.to_owned() }
                    else { format!("{}.{}", desc.package_name, owner) });
                member.type_chain = vec![owner.rsplit('$').next().unwrap_or(owner).trim_start_matches(|c: char| c.is_ascii_digit()).to_owned()];
                if let Some(method) = super::navigation::binary_reference::method_facts(&location, &facts) {
                    member.param_sigs = serde_json::from_value(method["parameterSignatures"].clone()).unwrap_or_default();
                    let display = |sig: &str| super::completion::signature::get_simple_name(
                        &super::completion::signature::to_string(sig).unwrap_or_default()).replace(",", ", ");
                    member.params = member.param_sigs.iter().map(|sig| display(sig)).collect();
                    if member.kind == "method" { member.return_type = method["returnSignature"].as_str().map(display); }
                }

                if matches!(member.kind.as_str(), "field" | "enumConstant") {
                    let source_id = format!("{}|{}|{}|{}", desc.root, desc.module.as_deref().unwrap_or("null"),
                        desc.package_name, desc.source_file_name.as_deref().unwrap_or("null"));
                    if let Some(binary) = facts.get(&source_id).and_then(|unit| unit["types"].get(&desc.class_file_name)) {
                        member.binary_model_valid = Some(binary["fields"].as_array().into_iter().flatten()
                            .any(|field| field.as_str() == Some(&member.name)));
                    }
                }
                let source_id = format!("{}|{}|{}|{}", desc.root, desc.module.as_deref().unwrap_or("null"),
                    desc.package_name, desc.source_file_name.as_deref().unwrap_or("null"));
                if let Some(outline) = data["sourceOutlines"].get(&source_id) {
                    let types = source_mapper_type_ranges(outline);
                    if let Some((range, _)) = types.get(owner) {
                        let source_type = outline.as_array().into_iter().flatten().find(|row|
                            serde_json::from_value::<Rng>(row["range"].clone()).ok().as_ref() == Some(range));
                        if let Some(method) = source_type.into_iter().flat_map(|row| row["methods"].as_array()).flatten()
                            .find(|method| method["constructor"].as_bool().unwrap_or(false) == (member.kind == "constructor")
                                && (member.kind == "constructor" || method["name"].as_str() == Some(&member.name))
                                && method["parameters"].as_array().is_some_and(|params| params.len() == member.params.len()
                                    && params.iter().zip(&member.params).all(|(source, binary)| source.as_str().is_some_and(|source|
                                        super::completion::signature::get_simple_name(source.split('<').next().unwrap_or(source))
                                            == super::completion::signature::get_simple_name(binary.split('<').next().unwrap_or(binary)))))) {
                            member.range = serde_json::from_value(method["range"].clone()).ok();
                            member.name_range = serde_json::from_value(method["nameRange"].clone()).ok();
                        }
                    }
                }
                if let Some(lambdas) = lambdas.as_array().filter(|items| !items.is_empty()) {
                    let mut handle = super::java_element::handle_identifier(&member, &ws, project);
                    let mut detail = member.declaring_type_fqn.clone().unwrap_or_default();
                    for lambda in lambdas {
                        let Some(suffix) = lambda["handleSuffix"].as_str() else { continue };
                        handle.push_str(suffix);
                        detail.push_str("$1");
                        member.name = lambda["name"].as_str().unwrap_or("").to_owned();
                        member.kind = "method".into();
                        member.flags = 0;
                        member.type_params.clear();
                        member.param_sigs = serde_json::from_value(lambda["parameterSignatures"].clone()).unwrap_or_default();
                        member.params = member.param_sigs.iter().map(|sig|
                            super::completion::signature::get_simple_name(&super::completion::signature::to_string(sig).unwrap_or_default()).replace(",", ", ")).collect();
                        member.return_type = lambda["returnSignature"].as_str().map(|sig|
                            super::completion::signature::get_simple_name(&super::completion::signature::to_string(sig).unwrap_or_default()).replace(",", ", "));
                        member.range = serde_json::from_value(lambda["range"].clone()).ok();
                    }
                    member.declaring_type_fqn = Some(detail);
                    member.model_handle = Some(handle);
                }
                let key = member.model_handle.clone().unwrap_or_else(|| format!("{}|{}|{}|{}", uri, member.kind, member.name, member.key));
                member.key = key.clone();
                elements.insert(key.clone(), member);
                matches.push(Match { uri, range: Rng { sl:location.start_line, sc:location.start_char,
                    el:location.end_line, ec:location.end_char }, accurate:true, javadoc:location.javadoc,
                    enclosing:Some(key), enclosing_kind:Some("member".into()) });
            }
        }
        (matches, elements)
    }

    /// Raw declarations of the method with binding key `key`, and the methods
    /// overriding it, in the owned source units of every project.
    pub async fn declared_methods(&self, key: &str) -> Vec<MethodDeclaration> {
        let mut methods = Vec::new();
        for context in &self.contexts {
            let Some(value) = self.query(context, json!({"op":"methodDeclarations","key":key})).await else { continue };
            let Ok(result) = serde_json::from_value::<MethodDeclarationsResult>(value) else { continue };
            methods.extend(result.elements);
        }
        methods
    }

    /// Calls made from `member` in source order: (callee, call range).
    pub async fn callees(&self, member: &Elem) -> (Vec<(Elem, Option<Rng>)>, Vec<AllocationFact>) {
        let Some(uri) = member.uri.as_deref() else { return (Vec::new(), Vec::new()) };
        let Some(pc) = self.context_of(uri) else { return (Vec::new(), Vec::new()) };
        let Some(v) = self.query(pc, json!({ "op": "callees", "key": member.key, "uri": uri })).await else {
            return (Vec::new(), Vec::new());
        };
        let Ok(r) = serde_json::from_value::<CalleesResult>(v) else { return (Vec::new(), Vec::new()) };
        let mut out = Vec::new();
        for c in r.calls {
            if let Some(e) = r.elements.get(&c.callee) {
                let mut e = e.clone();
                self.complete(&mut e).await;
                out.push((e, c.range));
            }
        }
        (out, r.references)
    }

    /// `ImplementationCollector`: all subtypes of a type, or the
    /// implementations of a method, across projects.
    pub async fn implementations(&self, target: &Elem) -> Vec<Elem> {
        let mut out: Vec<Elem> = Vec::new();
        for pc in &self.contexts {
            let Some(v) = self.query(pc, json!({ "op": "implementations", "key": target.key })).await else {
                continue;
            };
            let Ok(r) = serde_json::from_value::<ElementsResult>(v) else { continue };
            for e in r.elements {
                if !out.iter().any(|o| o.key == e.key) {
                    out.push(e);
                }
            }
        }
        out
    }

    /// Direct supertypes of `ty` (interfaces first, then the superclass), as
    /// `ITypeHierarchy.getSupertypes` orders them.
    pub async fn supertypes(&self, ty: &Elem, method: Option<&Elem>, project: Option<&str>) -> Vec<HierarchyEntry> {
        let pc = ty
            .uri
            .as_deref()
            .and_then(|u| self.context_of(u))
            .or_else(|| self.context_named(project))
            .or_else(|| self.contexts.first());
        let Some(pc) = pc else { return Vec::new() };
        let mut q = json!({ "op": "supertypes", "key": ty.key });
        if let Some(m) = method {
            q["methodKey"] = json!(m.key);
        }
        let Some(v) = self.query(pc, q).await else { return Vec::new() };
        let mut items = serde_json::from_value::<HierarchyResult>(v).map(|r| r.items).unwrap_or_default();
        for it in items.iter_mut() {
            self.complete(&mut it.ty).await;
            if let Some(m) = it.method.as_mut() {
                self.complete(m).await;
            }
        }
        items
    }

    /// Direct subtypes of `ty` in every project's sources and, once, in the
    /// libraries.
    pub async fn subtypes(&self, ty: &Elem, method: Option<&Elem>, project: Option<&str>) -> Vec<HierarchyEntry> {
        let mut out: Vec<HierarchyEntry> = Vec::new();
        let mut libraries_done: Vec<Vec<String>> = Vec::new();
        for pc in &self.contexts {
            let libraries = !libraries_done.contains(&pc.ctx.classpath);
            libraries_done.push(pc.ctx.classpath.clone());
            let mut q = json!({ "op": "subtypes", "key": ty.key, "libraries": libraries });
            if let Some(m) = method {
                q["methodKey"] = json!(m.key);
            }
            let Some(v) = self.query(pc, q).await else { continue };
            let Ok(r) = serde_json::from_value::<HierarchyResult>(v) else { continue };
            for lambda in r.lambdas {
                if lambda.functional_type_key != ty.key { continue; }
                let owner = lambda.owner;
                let Some(owner_fqn) = owner.fqn else { continue };
                let fqn = format!("{owner_fqn}${}", lambda.ordinal);
                let mut chain = owner.type_chain;
                chain.push(lambda.ordinal.to_string());
                let element = Elem {
                    key: format!("L{};", fqn.replace('.', "/")), fqn: Some(fqn),
                    name: lambda.ordinal.to_string(), kind: "type".into(), type_kind: Some("class".into()),
                    from_source: true, uri: owner.uri, range: Some(lambda.range), name_range: Some(lambda.name_range),
                    package_name: owner.package_name, type_chain: chain,
                    declaring_type_key: Some(owner.key), declaring_type_fqn: Some(owner_fqn),
                    interface_keys: vec![lambda.functional_type_key], ..Elem::default()
                };
                out.push(HierarchyEntry { ty: element, method: None });
            }
            for it in r.items {
                if !out.iter().any(|o| o.ty.key == it.ty.key) {
                    out.push(it);
                }
            }
        }
        for it in &mut out {
            if it.ty.from_source { self.complete(&mut it.ty).await; }
            if let Some(m) = &mut it.method { self.complete(m).await; }
        }
        if let Some(pc) = ty.uri.as_deref().and_then(|uri| self.context_of(uri)).or_else(|| self.context_named(project)) {
            if !pc.ctx.files.keys().any(|uri| uri.ends_with("/module-info.java")) {
                if let Some(image) = pc.ctx.classpath.iter().find(|path| path.ends_with("/jrt-fs.jar")) {
                    if let Some(facts) = super::navigation::module_descriptors(self.dispatcher, &pc.ctx, ty.uri.as_deref().unwrap_or(""), image).await {
                        let selected = crate::project::runtime::default_system_modules(&facts, &pc.ctx.source_level);
                        // Anonymous classes are supplied by the attached source
                        // hierarchy even when their image module is outside the
                        // project's observable binary roots.
                        out.retain(|entry| entry.ty.anonymous || entry.ty.module.as_ref().is_none_or(|module| selected.contains(module)));
                    }
                }
            }
        }
        self.complete_binary_types(&mut out).await;
        self.order_subtypes(&mut out, ty).await;
        out
    }

    async fn order_subtypes(&self, items: &mut [HierarchyEntry], focus: &Elem) {
        let Some(pc) = self.contexts.first() else { return };
        let mut roots = HashMap::new();
        let mut observable = std::collections::HashSet::new();
        if let (Some(image), Some(uri)) = (pc.ctx.classpath.iter().find(|path| path.ends_with("/jrt-fs.jar")), pc.owned.first()) {
            if let Some(facts) = super::navigation::module_descriptors(self.dispatcher, &pc.ctx, uri, image).await {
                observable.extend(crate::project::runtime::default_system_modules(&facts, &pc.ctx.source_level));
                let mut hashes: Vec<(&str, u32)> = facts.as_array().into_iter().flatten().filter_map(|fact| {
                    let name = fact["name"].as_str()?;
                    let hash = fact["jdtHash"].as_i64()? as u32;
                    Some((name, hash ^ (hash >> 16)))
                }).collect();
                let mut capacity = 16;
                while hashes.len() * 4 > capacity * 3 { capacity *= 2; }
                hashes.sort_by_key(|(_, hash)| hash & (capacity as u32 - 1));
                for (index, (name, _)) in hashes.into_iter().enumerate() { roots.insert(name.to_owned(), index); }
            }
        }
        let discovery = if items.iter().any(|item| !item.ty.from_source) {
            self.list_types(&pc.ctx.classpath, false).await
                .map(|headers| binary_subtype_discovery(&headers, focus, &roots)).unwrap_or_default()
        } else { HashMap::new() };
        items.sort_by(|a, b| {
            let a = &a.ty; let b = &b.ty;
            match (a.from_source, b.from_source) {
                (true, true) => a.uri.cmp(&b.uri).then_with(|| {
                    let offset = |e: &Elem| e.range.map(|r| (r.sl, r.sc));
                    offset(b).cmp(&offset(a))
                }),
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => {
                    let order = |entry: &Elem| {
                        if entry.module.as_ref().is_some_and(|module| observable.contains(module)) {
                            if let Some(found) = entry.fqn.as_ref().and_then(|name| discovery.get(name)) { return found.clone(); }
                        }
                        let rank = if entry.module.as_ref().is_some_and(|module| !observable.contains(module)) { usize::MAX }
                            else { roots.get(entry.module.as_deref().unwrap_or("")).copied().unwrap_or(usize::MAX - 1) };
                        (rank, entry.class_file.clone().unwrap_or_default())
                    };
                    let (ar, an) = order(a); let (br, bn) = order(b);
                    br.cmp(&ar).then_with(|| an.cmp(&bn))
                },
            }
        });
    }

    /// Read attached-source declarations in bounded batches. Class-file
    /// header identities remain binary even when their locations use source.
    pub(crate) async fn complete_binary_types(&self, items: &mut [HierarchyEntry]) {
        let Some(pc) = self.contexts.first() else { return };
        let ws = self.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
        let project = pc.project.as_deref().unwrap_or(crate::project::DEFAULT_PROJECT_NAME);
        let attachments = super::navigation::source_attachments(&ws);
        let entries: Vec<Value> = items.iter().filter(|it| !it.ty.from_source).filter_map(|it| {
            let e = &it.ty;
            let desc = crate::classfile::ClassFileDesc {
                root: e.archive.clone()?, module: e.module.clone(),
                package_name: e.package_name.clone().unwrap_or_default(),
                class_file_name: e.class_file.clone()?, source_file_name: None,
            };
            let uri = super::navigation::class_file_uri(&ws, project, &desc);
            Some(json!({ "uri": uri, "classFile": desc }))
        }).collect();
        for batch in entries.chunks(32) {
            let Some(data) = self.query(pc, json!({ "op": "binaryDeclarations", "classFiles": batch,
                "sourceAttachments": attachments })).await else { continue };
            for unit in data["units"].as_array().into_iter().flatten() {
                let Some(uri) = unit["uri"].as_str() else { continue };
                let Some(reference) = crate::classfile::ClassFileRef::parse(uri) else { continue };
                let found = items.iter_mut().find(|it| it.ty.class_file.as_deref() == Some(&reference.class_file)
                    && it.ty.package_name.as_deref() == Some(&reference.package)
                    && it.ty.module == reference.module);
                let Some(it) = found else { continue };
                let e = &mut it.ty;
                e.uri = serde_json::from_value::<crate::classfile::ClassFileDesc>(unit["classFile"].clone()).ok()
                    .map(|desc| super::navigation::class_file_uri(&ws, project, &desc));
                if let Some(decl) = unit["elements"].as_array().into_iter().flatten()
                    .find(|decl| decl["kind"] == "type" && (decl["key"].as_str() == Some(&e.key)
                        || decl["fqn"].as_str() == e.fqn.as_deref())) {
                    if let Some(key) = decl["key"].as_str() { e.key = key.to_owned(); }
                    e.range = serde_json::from_value(decl["range"].clone()).ok();
                    e.name_range = serde_json::from_value(decl["nameRange"].clone()).ok();
                }
                let ranges = source_mapper_type_ranges(&unit["outline"]);
                let class_name = reference.class_file.trim_end_matches(".class");
                if let Some((range, name_range)) = ranges.get(class_name) {
                    e.range = Some(*range);
                    e.name_range = Some(*name_range);
                } else if e.anonymous {
                    e.range = serde_json::from_value(unit["range"].clone()).ok();
                    e.name_range = e.range;
                }
            }
        }
    }

    /// Binary type listings of `archives` (and of the JDK when `jdk`).
    pub async fn list_types(&self, archives: &[String], jdk: bool) -> Option<Value> {
        let pc = self.contexts.first();
        let empty = RequestContext {
            files: Default::default(),
            classpath: Vec::new(),
            source_level: "21".into(),
            options: BTreeMap::new(),
        };
        let ctx = pc.map(|p| &p.ctx).unwrap_or(&empty);
        let q = json!({ "op": "listTypes", "archives": archives, "jdk": jdk });
        match self.dispatcher.semantic_search(&RequestContext {
            files: Default::default(),
            classpath: Vec::new(),
            source_level: ctx.source_level.clone(),
            options: BTreeMap::new(),
        }, q).await {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("listTypes failed: {e}");
                None
            }
        }
    }
}

/// BinaryTypeBinding resolves a local class's enclosing-method signature while
/// caching its header. Those dependencies precede the class in the hierarchy
/// resolver's remembered bindings; hierarchy reporting reverses that order.
fn binary_subtype_discovery(headers: &Value, focus: &Elem, roots: &HashMap<String, usize>) -> HashMap<String, (usize, String)> {
    let mut types = HashMap::<String, (&Value, Option<&str>)>::new();
    for archive in headers["archives"].as_array().into_iter().flatten() {
        for row in archive["types"].as_array().into_iter().flatten() {
            let (Some(package), Some(name)) = (row[0].as_str(), row[1].as_str()) else { continue };
            let fqn = if package.is_empty() { name.to_owned() } else { format!("{package}.{name}") };
            types.entry(fqn).or_insert((row, row[5].as_str()));
        }
    }
    let Some(fqn) = focus.fqn.as_deref() else { return HashMap::new() };
    let mut descendants = std::collections::HashSet::from([fqn.to_owned()]);
    loop {
        let before = descendants.len();
        for (name, (row, _)) in &types {
            if row[3].as_str().is_some_and(|superclass| descendants.contains(superclass))
                || row[4].as_array().into_iter().flatten().filter_map(Value::as_str).any(|interface| descendants.contains(interface)) {
                descendants.insert(name.clone());
            }
        }
        if descendants.len() == before { break; }
    }
    let rank = |module: Option<&str>| roots.get(module.unwrap_or("")).copied()
        .unwrap_or(if module.is_some() { usize::MAX } else { usize::MAX - 1 });
    let mut candidates: Vec<_> = types.iter().filter(|(name, _)| descendants.contains(*name) && name.as_str() != fqn).collect();
    candidates.sort_by(|(an, (a, am)), (bn, (b, bm))| rank(*am).cmp(&rank(*bm))
        .then_with(|| b[1].as_str().cmp(&a[1].as_str())).then_with(|| bn.cmp(an)));
    let mut remembered = HashMap::new();
    for (name, (row, module)) in candidates {
        let position = (rank(*module), row[1].as_str().unwrap_or("").to_owned() + ".class");
        if let (Some(owner), Some(enclosing)) = (row[7].as_str(), row[11].as_str()) {
            if let Some((owner, _)) = types.get(&owner.replace('/', ".")) {
                let selector = enclosing.split('(').next().unwrap_or("");
                for method in owner[12].as_array().into_iter().flatten().filter(|method| method[0].as_str() == Some(selector)) {
                    let Some(descriptor) = method[1].as_str() else { continue };
                    for part in descriptor.split('L').skip(1) {
                        let Some((reference, _)) = part.split_once(';') else { continue };
                        let reference = reference.replace('/', ".");
                        if descendants.contains(&reference) {
                            remembered.entry(reference).or_insert_with(|| position.clone());
                        }
                    }
                }
            }
        }
        remembered.entry(name.clone()).or_insert(position);
    }
    remembered
}

/// SourceMapper.getType / enterType: anonymous counters belong to the
/// nearest named type and include anonymous declarations nested inside an
/// anonymous declaration. Their names can differ from the compiler's names.
pub(crate) fn source_mapper_type_ranges(outline: &Value) -> HashMap<String, (Rng, Rng)> {
    let rows: Vec<&Value> = outline.as_array().into_iter().flatten().collect();
    let mut names: Vec<String> = Vec::new();
    let mut counts = vec![0; rows.len()];
    let mut local_counts = HashMap::<String, usize>::new();
    let mut out = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        let parent = row["parent"].as_i64().filter(|p| *p >= 0).map(|p| p as usize);
        let prefix = parent.and_then(|p| names.get(p)).map(|name| format!("{name}$")).unwrap_or_default();
        let simple = row["name"].as_str().unwrap_or("");
        let name = if row["anonymous"].as_bool().unwrap_or(false) {
            let mut owner = parent;
            while let Some(p) = owner {
                if !rows[p]["anonymous"].as_bool().unwrap_or(false) { break; }
                owner = rows[p]["parent"].as_i64().filter(|p| *p >= 0).map(|p| p as usize);
            }
            let owner = owner.unwrap_or(index);
            counts[owner] += 1;
            format!("{prefix}{}", counts[owner])
        } else if row["local"].as_bool().unwrap_or(false) && parent.is_some() {
            let count = local_counts.entry(format!("{prefix}{simple}")).or_default();
            *count += 1;
            format!("{prefix}{count}{simple}")
        } else { format!("{prefix}{simple}") };
        names.push(name.clone());
        if let (Ok(range), Ok(name_range)) = (serde_json::from_value(row["range"].clone()),
            serde_json::from_value(row["nameRange"].clone())) {
            out.insert(name, (range, name_range));
        }
    }
    out
}

/// The bridge serializes nulls; absent fields take their serde defaults.
fn strip_nulls(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.retain(|_, x| !x.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

fn path_of(uri: &str) -> String {
    Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| uri.to_owned())
}
