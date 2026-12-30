//! Port of `org.eclipse.jdt.internal.corext.refactoring.structure.MoveInnerToTopRefactoring`
//! (`moveTypeToNewFile` of `MoveHandler`).
//!
//! The constructor `@param` updates and the `super(..)` calls of subclasses follow
//! `JavadocUtil.addParamJavadoc` and `updateConstructorReference(SuperConstructorInvocation)`.
//! `CodeGenerationSettings.useKeywordThis` is always `false` in jdt.ls; the enclosing instance
//! is only accessed as `this.name` when the constructor parameter has the field's name.
//!
//! Not ported: parameterized enclosing types at reference sites.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use tower_lsp::lsp_types::Url;

use super::extract_temp::{import_context, CuRewrite};
use super::move_handler::{cu_ops, has_binary_references, selected_node, MoveResult, Moved, Op, Selection};
use super::move_static::{is_static_declaration, trim_indentation};
use super::move_visibility::{Adjustment, Adjustments, Referencing};
use super::naming::{suggest_variable_names, VarKind};
use super::{msg, Status};
use crate::correction::edit::Env;
use crate::correction::modifier_corrections::set_modifiers;
use crate::correction::CuChange;
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite};
use crate::rewrite::text_edit::EditKind;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

const NO_TYPE: &str = "Failed to move type to new file because no type is selected.";

pub async fn move_type_to_new_file(env: &Env<'_>, sel: &Selection) -> MoveResult {
    let ctx = sel.context();
    let mut node = selected_node(&ctx);
    while let Some(n) = node {
        if n.kind().is_abstract_type_declaration() {
            break;
        }
        node = n.parent();
    }
    let Some(declaration) = node else { return Err(NO_TYPE.to_owned()) };
    let id = declaration.id;
    run(env, sel.ast.clone(), id).await
}

fn fatal(status: Status) -> String {
    format!("Failed to move type to new file. Reason:\n{}", super::confirmation::messages(&status, true))
}

/// `Bindings.equals` on type declarations.
fn same_type(a: BindingRef<'_>, b: BindingRef<'_>) -> bool {
    a.type_declaration().unwrap_or(a).key() == b.type_declaration().unwrap_or(b).key()
}

/// `Bindings.isSuperType(possibleSuper, type, false)`.
fn is_super_type(possible_super: BindingRef<'_>, t: BindingRef<'_>) -> bool {
    fn visit(possible: BindingRef<'_>, t: BindingRef<'_>, seen: &mut HashSet<String>) -> bool {
        let t = t.type_declaration().unwrap_or(t);
        if t.is_array() || t.is_primitive() {
            return false;
        }
        if t.key() == possible.key() {
            return true;
        }
        if !seen.insert(t.key().to_owned()) {
            return false;
        }
        if let Some(s) = t.superclass() {
            if visit(possible, s, seen) {
                return true;
            }
        }
        if possible.is_interface() {
            for i in t.interfaces() {
                if visit(possible, i, seen) {
                    return true;
                }
            }
        }
        false
    }
    visit(possible_super.type_declaration().unwrap_or(possible_super), t, &mut HashSet::new())
}

/// `StubUtility.getTodoTaskTag(project)`: the first task tag.
pub(crate) fn todo_task_tag(options: &BTreeMap<String, String>) -> Option<String> {
    match options.get("org.eclipse.jdt.core.compiler.taskTags") {
        Some(tags) => tags.split(',').map(str::trim).find(|t| !t.is_empty()).map(str::to_owned),
        None => Some("TODO".to_owned()),
    }
}

/// `JavadocUtil.createParamTag(parameterName, ast, project)`.
pub(crate) fn create_param_tag(rw: &mut ASTRewrite, name: &str, options: &BTreeMap<String, String>) -> RNode {
    let simple = rw.new_simple_name(name);
    let mut fragments = vec![simple];
    if let Some(todo) = todo_task_tag(options) {
        fragments.push(crate::correction::javadoc_tags::text(rw, &todo));
    }
    crate::correction::javadoc_tags::new_tag(rw, "@param", fragments)
}

/// `JavadocUtil.addParamJavadoc(name, methodDeclaration, rewrite, project, group)`.
pub(crate) fn add_param_javadoc(rw: &mut ASTRewrite, name: &str, method: Node<'_>, options: &BTreeMap<String, String>) {
    let Some(javadoc) = method.child("javadoc") else { return };
    let parameters = method.list("parameters");
    // shouldAddParamJavadoc
    if !parameters.is_empty() && !javadoc.list("tags").iter().any(|t| t.simple("tagName") == Some("@param")) {
        return;
    }
    let leading: HashSet<String> = parameters.iter().filter_map(|p| p.child("name").map(|n| n.identifier())).collect();
    let tag = create_param_tag(rw, name, options);
    crate::correction::javadoc_tags::insert_tag(rw, RNode::Orig(javadoc.id), tag, Some(&leading));
}

/// `MemberAccessNodeCollector`.
struct Collector<'a> {
    current: BindingRef<'a>,
    methods: Vec<Node<'a>>,
    names: Vec<Node<'a>>,
}

impl<'a> Collector<'a> {
    fn is_access_to_outer(&self, binding: BindingRef<'_>) -> bool {
        let binding = binding.type_declaration().unwrap_or(binding);
        if is_super_type(binding, self.current) {
            return false;
        }
        let mut outer = self.current.declaring_class();
        while let Some(o) = outer {
            if is_super_type(binding, o) {
                return true;
            }
            outer = o.declaring_class();
        }
        false
    }

    fn visit(&mut self, node: Node<'a>) {
        match node.kind() {
            NodeKind::FieldAccess => {
                if let Some(e) = node.child("expression") {
                    self.visit(e);
                }
            }
            NodeKind::MethodInvocation => {
                match node.child("expression") {
                    None => {
                        if let Some(declaring) = node.method_binding().and_then(|b| b.declaring_class()) {
                            if self.is_access_to_outer(declaring) {
                                self.methods.push(node);
                            }
                        }
                    }
                    Some(e) => self.visit(e),
                }
                for a in node.list("arguments") {
                    self.visit(a);
                }
            }
            NodeKind::QualifiedName => {
                if let Some(q) = node.child("qualifier") {
                    self.visit(q);
                }
            }
            NodeKind::SimpleName => {
                if let Some(b) = node.binding().filter(|b| b.is_variable() && b.is_field()) {
                    if b.declaring_class().is_some_and(|d| self.is_access_to_outer(d)) {
                        self.names.push(node);
                    }
                }
            }
            NodeKind::ThisExpression => {
                if let Some(q) = node.child("qualifier") {
                    if let Some(b) = q.type_binding().or_else(|| q.binding()) {
                        if b.key() != self.current.type_declaration().unwrap_or(self.current).key() {
                            self.names.push(q);
                        }
                    }
                }
            }
            _ => {
                for c in node.children() {
                    self.visit(c);
                }
            }
        }
    }
}

fn declared_in_unit(ast: &Ast, binding: BindingRef<'_>) -> bool {
    let key = binding.type_declaration().unwrap_or(binding).key();
    ast.all_nodes().any(|n| n.kind().is_abstract_type_declaration() && n.binding().is_some_and(|b| b.key() == key))
}

fn type_qualified_name(declaration: Node<'_>) -> String {
    let mut names = Vec::new();
    let mut current = Some(declaration);
    while let Some(n) = current {
        if n.kind().is_abstract_type_declaration() {
            names.push(n.child("name").map(|n| n.identifier()).unwrap_or_default());
        }
        current = n.parent();
    }
    names.reverse();
    names.join(".")
}

fn package_of(ast: &Ast) -> String {
    ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default()
}

fn file_stem(ast: &Ast) -> String {
    let name = ast.uri.rsplit('/').next().unwrap_or("");
    name.strip_suffix(".java").unwrap_or(name).to_owned()
}

struct Unit {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    cu: CuRewrite,
}

/// State shared by the passes.
struct Mover<'a> {
    ast: &'a Arc<Ast>,
    type_id: NodeId,
    /// The simple name of the moved type.
    name: String,
    qualified_type_name: String,
    package: String,
    is_static: bool,
    create_instance_field: bool,
    mark_final: bool,
    field_name: String,
    param_name: String,
    /// `getTypeQualifiedName('.')` of the declaring type.
    enclosing_type_name: String,
    enclosing_type_parameters: Vec<String>,
    /// The type parameters the moved type receives (`addTypeParameters`).
    parameters: Vec<String>,
}

#[derive(Default)]
struct Imports {
    types: Vec<String>,
    statics: Vec<(String, String, bool)>,
}

async fn run(env: &Env<'_>, ast: Arc<Ast>, type_id: NodeId) -> MoveResult {
    let options = env.options(&ast.uri).await;
    let declaration = ast.node(type_id);
    let Some(binding) = declaration.binding() else {
        return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_compile_errors"), &[&file_stem(&ast)]))));
    };
    let name = declaration.child("name").map(|n| n.identifier()).unwrap_or_default();
    let package = package_of(&ast);
    let outer = declaration.parent().filter(|p| p.kind().is_abstract_type_declaration());
    let is_static = is_static_declaration(declaration);
    let is_main_type = outer.is_none() && file_stem(&ast) == name;
    let possible = !is_static && !binding.is_annotation() && !binding.is_enum() && (outer.is_some() || is_main_type);

    // final conditions: the new compilation unit must not exist
    let Ok(url) = Url::parse(&ast.uri) else { return Err(NO_TYPE.to_owned()) };
    let ctx = env.dispatcher.context_for(Some(&url)).await;
    let directory = ast.uri.rsplit_once('/').map(|(d, _)| d.to_owned()).unwrap_or_default();
    let new_uri = format!("{directory}/{name}.java");
    if ctx.files.contains_key(&new_uri) || crate::project::uri_to_path(&Url::parse(&new_uri).unwrap_or(url.clone())).is_some_and(|p| p.exists()) {
        let package_label = if package.is_empty() { "(default package)".to_owned() } else { package.clone() };
        let mut status = Status::fatal(crate::correction::messages::format(msg("MoveInnerToTopRefactoring_compilation_Unit_exists"), &[&format!("{name}.java"), &package_label]));
        // checkTypeNameInPackage
        let declares_type = ctx.files.get(&new_uri).is_some_and(|text| {
            text.match_indices(name.as_str()).any(|(i, _)| {
                let before = text[..i].trim_end();
                ["class", "interface", "enum", "record"].iter().any(|k| before.ends_with(k)) && !text[i + name.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
            })
        });
        if declares_type {
            status.add_error(crate::correction::messages::format(msg("MoveInnerToTopRefactoring_type_exists"), &[&name, &package_label]));
        }
        return Err(fatal(status));
    }

    let mut mover = Mover {
        ast: &ast,
        type_id,
        name: name.clone(),
        qualified_type_name: if package.is_empty() { name.clone() } else { format!("{package}.{name}") },
        package: package.clone(),
        is_static,
        create_instance_field: false,
        mark_final: true,
        field_name: String::new(),
        param_name: String::new(),
        enclosing_type_name: outer.map(type_qualified_name).unwrap_or_default(),
        enclosing_type_parameters: outer
            .map(|o| o.list("typeParameters").iter().map(|p| p.child("name").map(|n| n.identifier()).unwrap_or_default()).collect())
            .unwrap_or_default(),
        parameters: Vec::new(),
    };
    // addTypeParameters: type parameters of the type and, for inner types, of the declaring types
    {
        let mut current = Some(declaration);
        let mut collected = Vec::new();
        while let Some(t) = current {
            for p in t.list("typeParameters") {
                collected.push(p.child("name").map(|n| n.identifier()).unwrap_or_default());
            }
            current = if is_static_declaration(t) { None } else { t.parent().filter(|p| p.kind().is_abstract_type_declaration()) };
        }
        mover.parameters = collected;
    }
    // fEnclosingInstanceFieldName / fIsInstanceFieldCreationMandatory
    if let Some(o) = outer {
        let outer_name = o.child("name").map(|n| n.identifier()).unwrap_or_default();
        let field_names: Vec<String> = declaration
            .list("bodyDeclarations")
            .iter()
            .filter(|d| d.is(NodeKind::FieldDeclaration))
            .flat_map(|d| d.list("fragments"))
            .filter_map(|f| f.child("name").map(|n| n.identifier()))
            .collect();
        mover.field_name = suggest_variable_names(VarKind::InstanceField, &outer_name, 0, &field_names, &options, true)
            .into_iter()
            .next()
            .unwrap_or_else(|| {
                let mut chars = outer_name.chars();
                chars.next().map(|c| c.to_lowercase().collect::<String>() + chars.as_str()).unwrap_or_default()
            });
        let parameter_names: Vec<String> = declaration
            .list("bodyDeclarations")
            .iter()
            .filter(|d| d.is(NodeKind::MethodDeclaration) && d.flag("constructor"))
            .flat_map(|d| d.list("parameters"))
            .filter_map(|p| p.child("name").map(|n| n.identifier()))
            .collect();
        mover.param_name = suggest_variable_names(VarKind::Parameter, &outer_name, 0, &parameter_names, &options, true).into_iter().next().unwrap_or_else(|| mover.field_name.clone());
    }
    if possible {
        let mut collector = Collector { current: binding, methods: Vec::new(), names: Vec::new() };
        for child in declaration.children() {
            collector.visit(child);
        }
        let mandatory = binding.modifiers() & modifier::STATIC == 0
            && (collector.methods.iter().any(|m| !m.method_binding().is_some_and(|b| b.modifiers() & modifier::STATIC != 0))
                || collector.names.iter().any(|n| !n.binding().is_some_and(|b| b.is_variable() && b.is_field() && b.modifiers() & modifier::STATIC != 0)));
        mover.create_instance_field = mandatory && outer.is_some();
    }

    let mut status = Status::ok();
    if mover.create_instance_field {
        // checkEnclosingInstanceName
        let declared = declaration.list("bodyDeclarations").iter().filter(|d| d.is(NodeKind::FieldDeclaration)).flat_map(|d| d.list("fragments"))
            .any(|f| f.child("name").is_some_and(|n| n.identifier() == mover.field_name));
        if declared {
            status.add_error(crate::correction::messages::format(msg("MoveInnerToTopRefactoring_already_declared"), &[&mover.field_name, &name]));
        }
    }
    // checkConstructorParameterNames
    for constructor in declaration.list("bodyDeclarations").iter().filter(|d| d.is(NodeKind::MethodDeclaration) && d.flag("constructor")) {
        for parameter in constructor.list("parameters") {
            if parameter.child("name").is_some_and(|n| n.identifier() == mover.field_name) {
                status.add_error(crate::correction::messages::format(msg("MoveInnerToTopRefactoring_name_used"), &[&mover.field_name, &name]));
            }
        }
    }

    // References to the type
    let Some(name_node) = declaration.child("name") else { return Err(NO_TYPE.to_owned()) };
    let mut references: Vec<(Arc<Ast>, Vec<NodeId>)> = vec![(ast.clone(), Vec::new())];
    if let Some(locations) = crate::features::navigation::references(env.dispatcher, &url, ast.position(name_node.start()), true).await {
        let binary = match name_node.binding() {
            Some(declared) => has_binary_references(env, &url, declared).await,
            None => false,
        };
        if binary {
            status.add_error(msg("ReferencesInBinaryContext_binaryRefsNotUpdated"));
        }
        for location in locations {
            let target = if location.uri.as_str() == ast.uri {
                ast.clone()
            } else {
                match references.iter().find(|(a, _)| a.uri == location.uri.as_str()) {
                    Some((a, _)) => a.clone(),
                    None => match crate::semantic_ast::fetch(env.dispatcher, &location.uri).await {
                        Ok(a) => a,
                        Err(_) => continue,
                    },
                }
            };
            let (Some(start), Some(end)) = (target.offset_of(location.range.start), target.offset_of(location.range.end)) else { continue };
            let Some(node) = reference_node(&target, start, end.saturating_sub(start), binding.type_declaration().unwrap_or(binding).key()) else { continue };
            let id = node.id;
            match references.iter_mut().find(|(a, _)| a.uri == target.uri) {
                Some((_, ids)) => ids.push(id),
                None => references.push((target, vec![id])),
            }
        }
    }

    // Visibility adjustments (`MemberVisibilityAdjustor(fType.getPackageFragment(), fType)`).
    let mut adjustments = Adjustments::default();
    {
        let referencing = Referencing::Package(package.clone());
        // incoming: members of the moved type accessed from outside of it
        for member in declaration.descendants() {
            let (name, binding) = match member.kind() {
                NodeKind::MethodDeclaration => (member.child("name"), member.binding()),
                NodeKind::VariableDeclarationFragment if member.parent().is_some_and(|p| p.is(NodeKind::FieldDeclaration)) => (member.child("name"), member.binding()),
                k if k.is_abstract_type_declaration() && member.id != declaration.id => (member.child("name"), member.binding()),
                _ => continue,
            };
            let (Some(name), Some(binding)) = (name, binding) else { continue };
            // members of local / anonymous types are not considered
            if member.ancestors().any(|a| a.is(NodeKind::AnonymousClassDeclaration) || a.is(NodeKind::TypeDeclarationStatement) || a.is(NodeKind::Block)) {
                continue;
            }
            let modifiers = member.parent().filter(|p| p.is(NodeKind::FieldDeclaration)).map_or_else(|| member.modifiers(), |p| p.modifiers());
            if modifiers & modifier::PUBLIC != 0 {
                continue;
            }
            let Some(locations) = crate::features::navigation::references(env.dispatcher, &url, ast.position(name.start()), false).await else { continue };
            let outside = locations.iter().any(|l| l.uri.as_str() != ast.uri || ast.offset_of(l.range.start).is_none_or(|o| o < declaration.extended_start() || o > declaration.end()));
            if outside {
                adjustments.adjust_incoming(env, &ast, &referencing, binding).await;
            }
        }
        // outgoing: members referenced from the moved type
        adjustments.adjust_outgoing(env, &ast, &referencing, declaration, binding.type_declaration().unwrap_or(binding).key()).await;
    }
    let inside_moved_type = |adjustment: &Adjustment| adjustment.ast.uri == ast.uri && declaration.is_ancestor_or_self_of(adjustment.ast.node(adjustment.declaration));

    // Pass 1: the new source of the type (without removing it) in the declaring unit.
    let mut imports = Imports::default();
    let (new_source, _) = {
        let source_refs: Vec<NodeId> = references.iter().find(|(a, _)| a.uri == ast.uri).map(|(_, r)| r.clone()).unwrap_or_default();
        let mut unit = Unit { ast: ast.clone(), options: options.clone(), cu: CuRewrite::new(&ast, &options) };
        mover.create_cu_rewrite(&mut unit, &source_refs, false, Some(&mut imports));
        for adjustment in adjustments.items.iter().filter(|a| a.ast.uri == ast.uri) {
            adjustment.rewrite(&mut unit.cu.rewrite);
        }
        unit.cu.rewrite.track(type_id);
        let tree = crate::rewrite::formatter::rewrite_with_bridge(&unit.cu.rewrite, &options, env.dispatcher).await.map_err(|e| e.to_string())?;
        let (start, length) = unit.cu.rewrite.extended_range(type_id);
        let marker = tree
            .edits
            .iter()
            .position(|e| matches!(e.kind, EditKind::RangeMarker) && e.offset == start as i32 && e.length == length as i32)
            .ok_or_else(|| "Failed to move type to new file because the moved type could not be tracked.".to_owned())?;
        (indent_utf16(&tree.rendered(marker, &ast.source)), ())
    };

    // Pass 2: the reference updates and the removal of the type.
    let mut changes: Vec<CuChange> = Vec::new();
    let mut order: Vec<usize> = (0..references.len()).collect();
    order.sort_by_key(|i| (references[*i].0.uri != ast.uri, references[*i].0.uri.clone()));
    for i in order {
        let (unit_ast, ids) = &references[i];
        let unit_options = env.options(&unit_ast.uri).await;
        let mut unit = Unit { ast: unit_ast.clone(), options: unit_options.clone(), cu: CuRewrite::new(unit_ast, &unit_options) };
        mover.create_cu_rewrite(&mut unit, ids, unit_ast.uri == ast.uri, None);
        for adjustment in adjustments.items.iter().filter(|a| a.ast.uri == unit_ast.uri && !inside_moved_type(a)) {
            adjustment.rewrite(&mut unit.cu.rewrite);
        }
        changes.push(unit.cu.into_change());
    }
    let mut ops = cu_ops(env, changes).await?;

    // The new compilation unit
    let (tab, width) = (crate::rewrite::indent::tab_width(&options), crate::rewrite::indent::indent_width(&options));
    let block = trim_indentation(&new_source, tab, width);
    let block = normalize_delimiters(&block, "\n");
    let separator = "\n";
    let mut content = String::new();
    if !package.is_empty() {
        content.push_str(&format!("package {package};"));
    }
    content.push_str(separator);
    content.push_str(separator);
    content.push_str(&block);
    let content = if package.is_empty() { content.trim_start_matches('\n').to_owned() } else { content };
    // addImportsToTargetUnit
    let content = if imports.types.is_empty() && imports.statics.is_empty() {
        content
    } else {
        let mut files = ctx.files.clone();
        files.insert(new_uri.clone(), content.clone());
        let new_ctx = crate::analysis::dispatcher::RequestContext { files, classpath: ctx.classpath.clone(), source_level: ctx.source_level.clone(), options: ctx.options.clone() };
        match crate::semantic_ast::fetch_with(env.dispatcher, &new_uri, new_ctx).await {
            Ok(new_ast) => {
                let mut rewrite = ImportRewrite::create_for_corrections(new_ast.clone(), &options);
                for t in &imports.types {
                    rewrite.add_import(t, &DefaultContext);
                }
                for (declaring, member, is_field) in &imports.statics {
                    rewrite.add_static_import(declaring, member, *is_field, &DefaultContext);
                }
                let types = crate::features::organize_imports::operation::search_types(env.dispatcher, &url, &ctx).await;
                match rewrite.rewrite_imports(&types) {
                    Ok(tree) => indent_utf16(&tree.apply(&new_ast.source)),
                    Err(_) => content,
                }
            }
            Err(_) => content,
        }
    };
    ops.push(Op::Create { uri: new_uri.clone() });
    ops.push(Op::Edits {
        uri: new_uri,
        edits: vec![serde_json::json!({ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": content })],
    });
    Ok(Moved { ops, status })
}

fn indent_utf16(text: &[u16]) -> String {
    crate::rewrite::indent::from_u16(text)
}

fn normalize_delimiters(text: &str, delimiter: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(delimiter);
            }
            '\n' => out.push_str(delimiter),
            c => out.push(c),
        }
    }
    out
}

/// `ASTNodeSearchUtil.getAstNode(searchResult, cuNode)`: the outermost selected node, as the
/// type or name node of a reference to the type with `key`.
fn reference_node<'a>(ast: &'a Ast, start: usize, length: usize, key: &str) -> Option<Node<'a>> {
    let finder = crate::semantic_ast::finder::NodeFinder::new(ast.root(), start, length);
    let mut node = finder.covered.filter(|n| n.start() == start && n.length() == length).or(finder.covering)?;
    // The selection may cover the simple name only; use the enclosing qualified name of the type.
    while let Some(parent) = node.parent() {
        let is_type_name = |n: Node<'_>| n.binding().is_some_and(|b| b.is_type() && b.type_declaration().unwrap_or(b).key() == key);
        if parent.is(NodeKind::QualifiedName) && parent.child("name").is_some_and(|n| n.id == node.id) && is_type_name(parent) && !is_type_name(node) {
            node = parent;
        } else if parent.is(NodeKind::QualifiedName) && parent.child("name").is_some_and(|n| n.id == node.id) && is_type_name(parent) {
            node = parent;
        } else {
            break;
        }
    }
    if let Some(parent) = node.parent() {
        if parent.is(NodeKind::SimpleType) && parent.child("name").is_some_and(|n| n.id == node.id) {
            node = parent;
        }
    }
    node.parent()?;
    Some(node)
}

impl Mover<'_> {
    fn declaration(&self) -> Node<'_> {
        self.ast.node(self.type_id)
    }

    /// `createReadAccessExpressionForEnclosingInstance`.
    fn read_access(&self, rw: &mut ASTRewrite) -> RNode {
        // `fCodeGenerationSettings.useKeywordThis || fieldName.equals(parameterName)`; jdt.ls never
        // sets `useKeywordThis`, so `this.` is only needed when the parameter shadows the field.
        if self.field_name != self.param_name {
            return rw.new_simple_name(&self.field_name);
        }
        let this = rw.new_this_expression();
        let name = rw.new_simple_name(&self.field_name);
        rw.new_field_access(this, name)
    }

    /// `createQualifiedReadAccessExpressionForEnclosingInstance`.
    fn qualified_read_access(&self, rw: &mut ASTRewrite) -> RNode {
        let this = rw.new_this_expression();
        let qualifier = rw.new_name(&self.name);
        rw.put_child(this, "qualifier", qualifier);
        let name = rw.new_simple_name(&self.field_name);
        rw.new_field_access(this, name)
    }

    /// `createEnclosingType`.
    fn enclosing_type(&self, rw: &mut ASTRewrite) -> RNode {
        let name = rw.new_name(&self.enclosing_type_name);
        let simple = rw.new_simple_type(name);
        if self.enclosing_type_parameters.is_empty() {
            return simple;
        }
        let parameterized = rw.new_node(NodeKind::ParameterizedType);
        rw.put_child(parameterized, "type", simple);
        let arguments: Vec<RNode> = self
            .enclosing_type_parameters
            .iter()
            .map(|p| {
                let n = rw.new_simple_name(p);
                rw.new_simple_type(n)
            })
            .collect();
        rw.put_list(parameterized, "typeArguments", arguments);
        parameterized
    }

    /// `createAccessExpressionToEnclosingInstanceFieldText(node, binding, declaration)`.
    fn access_to_enclosing_instance(&self, rw: &mut ASTRewrite, node: Node<'_>, is_static: bool) -> RNode {
        if is_static {
            return rw.new_name(&self.enclosing_type_name);
        }
        let declaration = self.declaration();
        let inside = |kind: NodeKind| node.ancestors().find(|a| a.is(kind)).is_some_and(|a| declaration.is_ancestor_or_self_of(a) && a.id != declaration.id);
        let nested = node.ancestors().find(|a| a.kind().is_abstract_type_declaration());
        let in_non_static_member = nested.is_some_and(|n| n.id != declaration.id && n.modifiers() & modifier::STATIC == 0 && declaration.is_ancestor_or_self_of(n));
        if inside(NodeKind::AnonymousClassDeclaration) || inside(NodeKind::TypeDeclarationStatement) || in_non_static_member {
            self.qualified_read_access(rw)
        } else {
            self.read_access(rw)
        }
    }

    fn constructors<'a>(&self, declaration: Node<'a>) -> Vec<Node<'a>> {
        declaration.list("bodyDeclarations").into_iter().filter(|d| d.is(NodeKind::MethodDeclaration) && d.flag("constructor")).collect()
    }

    fn create_cu_rewrite(&self, unit: &mut Unit, references: &[NodeId], remove: bool, imports: Option<&mut Imports>) {
        let ast = unit.ast.clone();
        let is_source = ast.uri == self.ast.uri;
        if is_source {
            let declaration = self.declaration();
            let binding = declaration.binding();
            if !remove {
                if !self.is_static && self.create_instance_field {
                    if self.constructors(declaration).is_empty() {
                        self.create_constructor(&mut unit.cu.rewrite, declaration);
                    } else {
                        self.modify_constructors(&mut unit.cu.rewrite, declaration, &unit.options);
                    }
                    self.add_inherited_type_qualifications(unit, declaration);
                    self.add_enclosing_instance_declaration(&mut unit.cu.rewrite, declaration);
                }
                if let Some(imports) = imports {
                    self.collect_imports(declaration, binding, imports);
                }
            }
            self.add_enclosing_instance_type_parameters(&mut unit.cu.rewrite, declaration);
            self.modify_access_to_enclosing_instance(unit, declaration);
            if let Some(binding) = binding {
                if binding.declaring_class().is_some() {
                    self.qualify_type_references(unit, declaration, binding);
                }
            }
            if remove {
                unit.cu.rewrite.remove(RNode::Orig(declaration.id));
                unit.cu.remover.register_removed_node(declaration.id);
            } else {
                let mut flags = declaration.modifiers() & !modifier::STATIC;
                // (the visibility adjustor is not ported: private / protected become package visible)
                flags &= !(modifier::PROTECTED | modifier::PRIVATE);
                set_modifiers(&mut unit.cu.rewrite, RNode::Orig(declaration.id), flags, !flags);
            }
        }
        // type references, then constructor references
        for id in references {
            self.update_type_reference(unit, ast.node(*id));
        }
        for id in references {
            self.update_constructor_reference(unit, ast.node(*id));
        }
        // Explicit `super(..)` calls of subclasses (found by the constructor search).
        if let Some(moved) = self.declaration().binding() {
            let calls: Vec<NodeId> = ast
                .all_nodes()
                .filter(|n| n.is(NodeKind::SuperConstructorInvocation))
                .filter(|n| n.method_binding().and_then(|b| b.declaring_class()).is_some_and(|d| same_type(d, moved)))
                .map(|n| n.id)
                .collect();
            for id in calls {
                self.update_creation(unit, ast.node(id));
            }
        }
    }

    // ── The moved type ──

    /// `createConstructor`.
    fn create_constructor(&self, rw: &mut ASTRewrite, declaration: Node<'_>) {
        let constructor = rw.new_node(NodeKind::MethodDeclaration);
        rw.put_simple(constructor, "constructor", "true");
        let name = declaration.child("name").map(|n| n.identifier()).unwrap_or_default();
        let simple = rw.new_simple_name(&name);
        rw.put_child(constructor, "name", simple);
        let comment = format!("/**\n * @param {}\n */", self.param_name);
        let javadoc = rw.create_string_placeholder(&comment, NodeKind::Javadoc);
        rw.put_child(constructor, "javadoc", javadoc);
        let variable = self.parameter(rw);
        rw.put_list(constructor, "parameters", vec![variable]);
        let lhs = self.read_access(rw);
        let rhs = rw.new_simple_name(&self.param_name);
        let assignment = rw.new_assignment(lhs, "=", rhs);
        let statement = rw.new_expression_statement(assignment);
        let body = rw.new_block(vec![statement]);
        rw.put_child(constructor, "body", body);
        rw.list_insert_first(RNode::Orig(declaration.id), "bodyDeclarations", constructor);
    }

    fn parameter(&self, rw: &mut ASTRewrite) -> RNode {
        let variable = rw.new_node(NodeKind::SingleVariableDeclaration);
        let typ = self.enclosing_type(rw);
        rw.put_child(variable, "type", typ);
        let name = rw.new_simple_name(&self.param_name);
        rw.put_child(variable, "name", name);
        rw.put_simple(variable, "varargs", "false");
        variable
    }

    /// `modifyConstructors`.
    fn modify_constructors(&self, rw: &mut ASTRewrite, declaration: Node<'_>, options: &BTreeMap<String, String>) {
        for constructor in self.constructors(declaration) {
            let parameter = self.parameter(rw);
            rw.list_insert_first(RNode::Orig(constructor.id), "parameters", parameter);
            add_param_javadoc(rw, &self.param_name, constructor, options);
            // setEnclosingInstanceFieldInConstructor
            let Some(body) = constructor.child("body") else { continue };
            let statements = body.list("statements");
            let assignment = |rw: &mut ASTRewrite| {
                let lhs = self.read_access(rw);
                let rhs = rw.new_simple_name(&self.param_name);
                let a = rw.new_assignment(lhs, "=", rhs);
                rw.new_expression_statement(a)
            };
            match statements.first() {
                None => {
                    let s = assignment(rw);
                    rw.list_insert_first(RNode::Orig(body.id), "statements", s);
                }
                Some(first) if first.is(NodeKind::ConstructorInvocation) => {
                    let argument = rw.new_simple_name(&self.field_name);
                    rw.list_insert_first(RNode::Orig(first.id), "arguments", argument);
                }
                Some(first) => {
                    let index = if first.is(NodeKind::SuperConstructorInvocation) { 1 } else { 0 };
                    let s = assignment(rw);
                    rw.list_insert_at(RNode::Orig(body.id), "statements", s, index);
                }
            }
        }
    }

    /// `addEnclosingInstanceDeclaration`.
    fn add_enclosing_instance_declaration(&self, rw: &mut ASTRewrite, declaration: Node<'_>) {
        let fragment = rw.new_variable_declaration_fragment(&self.field_name, None);
        let mut flags = modifier::PRIVATE;
        if self.mark_final {
            flags |= modifier::FINAL;
        }
        let modifiers = rw.new_modifiers(flags);
        let typ = self.enclosing_type(rw);
        let field = rw.new_field_declaration(fragment, modifiers, typ);
        let javadoc = rw.create_string_placeholder("/**\n *\n */", NodeKind::Javadoc);
        rw.put_child(field, "javadoc", javadoc);
        rw.list_insert_first(RNode::Orig(declaration.id), "bodyDeclarations", field);
    }

    /// `addEnclosingInstanceTypeParameters`.
    fn add_enclosing_instance_type_parameters(&self, rw: &mut ASTRewrite, declaration: Node<'_>) {
        if !declaration.is(NodeKind::TypeDeclaration) {
            return;
        }
        let existing: Vec<String> = declaration.list("typeParameters").iter().map(|p| p.child("name").map(|n| n.identifier()).unwrap_or_default()).collect();
        for parameter in &self.parameters {
            if !existing.contains(parameter) {
                let node = rw.new_node(NodeKind::TypeParameter);
                let name = rw.new_simple_name(parameter);
                rw.put_child(node, "name", name);
                rw.list_insert_last(RNode::Orig(declaration.id), "typeParameters", node);
            }
        }
    }

    /// `addTypeQualification(type, targetRewrite)` for `SimpleType`s (and parameterized ones).
    fn add_type_qualification(&self, unit: &mut Unit, ty: Node<'_>) {
        let binding = ty.binding().or_else(|| ty.child("type").and_then(|t| t.binding()));
        if ty.flag("var") {
            return;
        }
        let Some(binding) = binding else { return };
        let Some(declaring) = binding.declaring_class() else { return };
        let simple = match ty.kind() {
            NodeKind::SimpleType => Some(ty),
            NodeKind::ParameterizedType => ty.child("type").filter(|t| t.is(NodeKind::SimpleType)),
            _ => None,
        };
        let Some(simple) = simple else { return };
        let Some(name) = simple.child("name").filter(|n| !n.is(NodeKind::QualifiedName)) else { return };
        let context = import_context(&unit.ast, simple, &unit.options);
        let qualifier = unit.cu.imports.add_import(declaring.qualified_name(), &context);
        let replacement = unit.cu.rewrite.new_name(&format!("{qualifier}.{}", name.identifier()));
        let replacement = unit.cu.rewrite.new_simple_type(replacement);
        unit.cu.rewrite.replace(RNode::Orig(simple.id), Some(replacement));
        unit.cu.remover.register_removed_node(simple.id);
    }

    /// `addInheritedTypeQualifications`.
    fn add_inherited_type_qualifications(&self, unit: &mut Unit, declaration: Node<'_>) {
        let ast = unit.ast.clone();
        let Some(binding) = declaration.binding() else { return };
        if declaration.is(NodeKind::TypeDeclaration) {
            if let Some(superclass) = declaration.child("superclassType") {
                if declared_in_unit(&ast, binding) {
                    self.add_type_qualification(unit, superclass);
                }
            }
        }
        if matches!(declaration.kind(), NodeKind::TypeDeclaration | NodeKind::EnumDeclaration) {
            for t in declaration.list("superInterfaceTypes") {
                if t.binding().is_some_and(|b| declared_in_unit(&ast, b)) {
                    self.add_type_qualification(unit, t);
                }
            }
        }
    }

    /// `modifyAccessToEnclosingInstance`.
    fn modify_access_to_enclosing_instance(&self, unit: &mut Unit, declaration: Node<'_>) {
        let Some(binding) = declaration.binding() else { return };
        let mut collector = Collector { current: binding, methods: Vec::new(), names: Vec::new() };
        for child in declaration.children() {
            collector.visit(child);
        }
        let rw = &mut unit.cu.rewrite;
        for invocation in &collector.methods {
            let Some(method) = invocation.method_binding() else { continue };
            let is_static = method.modifiers() & modifier::STATIC != 0;
            match invocation.child("expression") {
                None => {
                    let expression = self.access_to_enclosing_instance(rw, *invocation, is_static);
                    rw.set(RNode::Orig(invocation.id), "expression", Some(expression));
                }
                Some(target) => {
                    if !target.is(NodeKind::ThisExpression) || target.child("qualifier").is_none() {
                        continue;
                    }
                    let expression = self.access_to_enclosing_instance(rw, *invocation, is_static);
                    rw.replace(RNode::Orig(target.id), Some(expression));
                    unit.cu.remover.register_removed_node(target.id);
                }
            }
        }
        // modifyAccessToFieldsFromEnclosingInstance
        for simple in &collector.names {
            let Some(variable) = simple.binding().filter(|b| b.is_variable()) else { continue };
            if simple.parent().is_some_and(|p| p.is(NodeKind::FieldAccess)) {
                continue;
            }
            let is_static = variable.modifiers() & modifier::STATIC != 0;
            let expression = self.access_to_enclosing_instance(rw, *simple, is_static);
            let name = rw.new_simple_name(&simple.identifier());
            let access = rw.new_field_access(expression, name);
            rw.replace(RNode::Orig(simple.id), Some(access));
            unit.cu.remover.register_removed_node(simple.id);
        }
    }

    /// `TypeReferenceQualifier` over the moved declaration.
    fn qualify_type_references(&self, unit: &mut Unit, declaration: Node<'_>, binding: BindingRef<'_>) {
        let ast = unit.ast.clone();
        for node in declaration.descendants() {
            match node.kind() {
                NodeKind::ClassInstanceCreation if self.create_instance_field => {
                    let Some(ty) = node.child("type") else { continue };
                    let Some(b) = ty.binding() else { continue };
                    if b.declaring_class().is_some() && !same_type(b, binding) && declared_in_unit(&ast, b) {
                        if b.modifiers() & modifier::STATIC == 0 {
                            let expression = self.read_access(&mut unit.cu.rewrite);
                            if let Some(existing) = node.child("expression") {
                                unit.cu.remover.register_removed_node(existing.id);
                            }
                            unit.cu.rewrite.set(RNode::Orig(node.id), "expression", Some(expression));
                        } else {
                            self.add_type_qualification(unit, ty);
                        }
                    }
                }
                NodeKind::SimpleType if !node.parent().is_some_and(|p| p.is(NodeKind::ClassInstanceCreation)) => {
                    let Some(b) = node.binding() else { continue };
                    let Some(declaring) = b.declaring_class() else { continue };
                    if binding.declaring_class().is_some_and(|d| same_type(declaring, d)) || same_type(b, binding) || !declared_in_unit(&ast, b) || b.modifiers() & modifier::STATIC == 0 {
                        continue;
                    }
                    let mut temp = Some(b);
                    let mut skip = false;
                    while let Some(t) = temp.filter(|t| t.is_member()) {
                        let declaring_type = t.declaring_class();
                        if declaring_type.is_some_and(|d| same_type(d, binding)) {
                            skip = true;
                            break;
                        }
                        temp = declaring_type;
                    }
                    if !skip {
                        self.add_type_qualification(unit, node);
                    }
                }
                NodeKind::ThisExpression => {
                    let Some(qualifier) = node.child("qualifier") else { continue };
                    if !self.create_instance_field {
                        continue;
                    }
                    let Some(b) = node.type_binding().or_else(|| qualifier.type_binding()).or_else(|| qualifier.binding()) else { continue };
                    if binding.declaring_class().is_some_and(|d| same_type(b, d)) {
                        let expression = self.read_access(&mut unit.cu.rewrite);
                        unit.cu.rewrite.replace(RNode::Orig(node.id), Some(expression));
                    }
                }
                _ => {}
            }
        }
    }

    /// `ImportRewriteUtil.collectImports` + `handleParametrizedTypeImports` + `removeEnclosingTypeImports`.
    fn collect_imports(&self, declaration: Node<'_>, binding: Option<BindingRef<'_>>, out: &mut Imports) {
        let (types, statics) = crate::features::organize_imports::operation::import_references(declaration);
        for name in types {
            let Some(b) = name.binding().filter(|b| b.is_type() && !b.is_type_variable() && !b.is_local() && !b.is_anonymous() && !b.is_primitive()) else { continue };
            let declaration_binding = b.type_declaration().unwrap_or(b);
            // removeEnclosingTypeImports
            let mut parent = Some(declaration_binding);
            let mut inside = false;
            while let Some(p) = parent {
                if binding.is_some_and(|m| p.key() == m.type_declaration().unwrap_or(m).key()) {
                    inside = true;
                    break;
                }
                parent = p.declaring_class();
            }
            if inside {
                continue;
            }
            let qualified = declaration_binding.qualified_name().to_owned();
            if !qualified.is_empty() && !out.types.contains(&qualified) {
                out.types.push(qualified);
            }
        }
        for name in statics {
            let Some(b) = name.binding() else { continue };
            let Some(declaring) = b.declaring_class() else { continue };
            let entry = (declaring.qualified_name().to_owned(), b.name().to_owned(), b.is_variable());
            if !out.statics.contains(&entry) {
                out.statics.push(entry);
            }
        }
    }

    // ── References ──

    /// `updateTypeReference`.
    fn update_type_reference(&self, unit: &mut Unit, node: Node<'_>) {
        if let Some(import) = node.ancestors().find(|a| a.is(NodeKind::ImportDeclaration)) {
            self.update_reference_in_import(unit, import, node);
            return;
        }
        let replaced = self.update_reference(unit, node);
        if replaced && package_of(&unit.ast) != self.package {
            let name = if self.package.is_empty() { self.name.clone() } else { format!("{}.{}", self.package, self.name) };
            unit.cu.remover.register_added_import(&name);
            let context = crate::rewrite::import_rewrite::DefaultContext;
            unit.cu.imports.add_import(&name, &context);
        }
    }

    fn new_type_text(&self) -> String {
        if self.parameters.is_empty() {
            self.name.clone()
        } else {
            format!("{}<{}>", self.name, self.parameters.join(","))
        }
    }

    /// `updateReference` / `updateNameReference`.
    fn update_reference(&self, unit: &mut Unit, node: Node<'_>) -> bool {
        let name = match node.kind() {
            NodeKind::QualifiedName => node,
            NodeKind::SimpleType => match node.child("name") {
                Some(n) => n,
                None => return false,
            },
            _ => return false,
        };
        let parameterized_raw = node.location_is("type") && node.parent().is_some_and(|p| p.is(NodeKind::ParameterizedType));
        let rw = &mut unit.cu.rewrite;
        let fully_qualified = name.identifier() == self.declaration().binding().map(|b| b.qualified_name().to_owned()).unwrap_or_default();
        let replacement = if fully_qualified {
            let text = if self.parameters.is_empty() || parameterized_raw { self.qualified_type_name.clone() } else { format!("{}<{}>", self.qualified_type_name, self.parameters.join(",")) };
            if self.parameters.is_empty() || parameterized_raw {
                rw.new_name(&text)
            } else {
                rw.create_string_placeholder(&text, NodeKind::SimpleName)
            }
        } else if self.parameters.is_empty() || parameterized_raw {
            rw.new_name(&self.name)
        } else {
            rw.create_string_placeholder(&self.new_type_text(), NodeKind::SimpleName)
        };
        rw.replace(RNode::Orig(name.id), Some(replacement));
        unit.cu.remover.register_removed_node(name.id);
        true
    }

    /// `updateReferenceInImport` (type imports and simple static imports).
    fn update_reference_in_import(&self, unit: &mut Unit, import: Node<'_>, node: Node<'_>) {
        let Some(binding) = import.binding().filter(|b| b.is_type()) else { return };
        if import.flag("static") {
            let old_import = node.identifier();
            let type_name = self.enclosing_type_name.rsplit('.').next().unwrap_or("").to_owned();
            let Some(index) = old_import.find(&type_name) else { return };
            let mut new_import = old_import.clone();
            new_import.replace_range(index..index + type_name.len() + 1, "");
            if import.flag("onDemand") {
                unit.cu.imports.remove_static_import(&format!("{old_import}.*"));
                unit.cu.imports.add_static_import(&new_import, "*", false, &DefaultContext);
            } else {
                unit.cu.imports.remove_static_import(&old_import);
                if let Some(offset) = new_import.rfind('.').filter(|o| *o < new_import.len() - 1) {
                    unit.cu.imports.add_static_import(&new_import[..offset], &new_import[offset + 1..], false, &DefaultContext);
                }
            }
        } else {
            unit.cu.imports.remove_import(binding.qualified_name());
        }
    }

    /// `updateConstructorReference` for `new Type(..)`.
    fn update_constructor_reference(&self, unit: &mut Unit, reference: Node<'_>) {
        let creation = match reference.parent() {
            Some(p) if p.is(NodeKind::ClassInstanceCreation) && p.child("type").is_some_and(|t| t.id == reference.id) => p,
            Some(p) if p.is(NodeKind::ParameterizedType) && p.parent().is_some_and(|g| g.is(NodeKind::ClassInstanceCreation)) => p.parent().expect("grandparent"),
            _ => return,
        };
        self.update_creation(unit, creation);
    }

    /// `updateConstructorReference(ClassInstanceCreation | SuperConstructorInvocation)`.
    fn update_creation(&self, unit: &mut Unit, creation: Node<'_>) {
        if self.create_instance_field {
            if let Some(expression) = self.enclosing_instance_creation(unit, creation) {
                unit.cu.rewrite.list_insert_first(RNode::Orig(creation.id), "arguments", expression);
            }
        }
        if let Some(expression) = creation.child("expression") {
            // the expression was moved into the arguments or is dropped
            if !self.create_instance_field {
                unit.cu.rewrite.remove(RNode::Orig(expression.id));
                unit.cu.remover.register_removed_node(expression.id);
            } else {
                unit.cu.rewrite.remove(RNode::Orig(expression.id));
            }
        }
    }

    /// `createEnclosingInstanceCreationString`.
    fn enclosing_instance_creation(&self, unit: &mut Unit, creation: Node<'_>) -> Option<RNode> {
        if let Some(expression) = creation.child("expression") {
            return Some(unit.cu.rewrite.create_copy_target(expression.id));
        }
        if self.is_static {
            return None;
        }
        let rw = &mut unit.cu.rewrite;
        let declaring = creation.ancestors().find(|a| a.kind().is_abstract_type_declaration())?;
        let outer_binding = self.declaration().parent().and_then(|p| p.binding());
        let is_subclass = |binding: Option<BindingRef<'_>>| {
            let mut current = binding;
            while let Some(b) = current {
                if outer_binding.is_some_and(|o| same_type(b, o)) {
                    return true;
                }
                current = b.superclass();
            }
            false
        };
        let anonymous = creation.ancestors().find(|a| a.is(NodeKind::AnonymousClassDeclaration)).filter(|a| declaring.is_ancestor_or_self_of(*a));
        let inside_subclass = match anonymous {
            Some(a) => is_subclass(a.binding()),
            None => is_subclass(declaring.binding()),
        };
        if inside_subclass {
            return Some(rw.new_this_expression());
        }
        let type_node = self.declaration();
        if creation.start() >= type_node.start() && creation.end() <= type_node.end() && creation.ast.uri == self.ast.uri {
            return Some(self.read_access(rw));
        }
        // isInsideTypeNestedInDeclaringType
        let mut enclosing = declaring.binding();
        while let Some(e) = enclosing {
            if outer_binding.is_some_and(|o| same_type(e, o)) {
                let this = rw.new_this_expression();
                let qualifier = rw.new_simple_name(self.enclosing_type_name.rsplit('.').next().unwrap_or(""));
                rw.put_child(this, "qualifier", qualifier);
                return Some(this);
            }
            enclosing = e.declaring_class();
        }
        None
    }
}
