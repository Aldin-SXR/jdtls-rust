//! Port of `org.eclipse.jdt.internal.corext.refactoring.structure.MoveInstanceMethodProcessor`
//! (`moveInstanceMethod` of `MoveHandler`: `getPossibleTargets` and the change with
//! `setInlineDelegator(true)`, `setRemoveDelegator(true)`, `setDeprecateDelegates(false)`).
//!
//! Call sites that cannot be inlined (a `null` or lambda argument for the target parameter, a
//! method overridden in the hierarchy, an earlier error in the status) stay as they are and the
//! original method is kept as a delegate (`DelegateInstanceMethodCreator`). Non-public target
//! fields are reached through their getter or made visible (`createAdjustedTargetExpression`),
//! `new Member()` of non-static member types becomes `target.new Member()` and Javadoc
//! references (`{@link Type#method()}`) are replaced the way jdt.ui does (`#MISSING()`).
//!
//! Not ported: parameterized targets, `modifyInheritedMethodCalls`, the incoming visibility
//! adjustment of the moved method (the copy keeps its own visibility rules) and the potential
//! match errors of the Java search.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};
use tower_lsp::lsp_types::Url;

use super::extract_temp::{import_context, CuRewrite};
use super::move_handler::{cu_ops, message_of, has_binary_references, selected_node, with_context, MoveResult, Moved, Selection};
use super::move_static::{find_type, insertion_index};
use super::move_visibility::{Adjustments, Referencing};
use super::naming::{suggest_variable_names, VarKind};
use super::scope::{ScopeAnalyzer, VARIABLES};
use super::{msg, Status};
use crate::correction::edit::Env;
use crate::correction::CuChange;
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLocation};
use crate::rewrite::text_edit::EditKind;
use crate::rewrite::{indent, ASTRewrite, RNode};
use crate::semantic_ast::{bflag, modifier, Ast, BindingRef, Node, NodeId, NodeKind};

// ─── Selection and conditions ───────────────────────────────────────────────

fn selected_method<'a>(ctx: &'a crate::correction::Context) -> Option<Node<'a>> {
    let mut node = selected_node(ctx)?;
    while !node.kind().is_body_declaration() {
        node = node.parent()?;
    }
    node.is(NodeKind::MethodDeclaration).then_some(node)
}

fn same_key(a: BindingRef<'_>, b: BindingRef<'_>) -> bool {
    a.key() == b.key()
}

fn type_key(b: BindingRef<'_>) -> &str {
    b.type_declaration().unwrap_or(b).key()
}

/// `Bindings.isSuperType(possibleSuper, type, false)`.
fn is_super_type(possible: BindingRef<'_>, t: BindingRef<'_>) -> bool {
    fn visit(possible: &str, possible_is_interface: bool, t: BindingRef<'_>, seen: &mut HashSet<String>) -> bool {
        let t = t.type_declaration().unwrap_or(t);
        if t.is_array() || t.is_primitive() {
            return false;
        }
        if t.key() == possible {
            return true;
        }
        if !seen.insert(t.key().to_owned()) {
            return false;
        }
        if let Some(s) = t.superclass() {
            if visit(possible, possible_is_interface, s, seen) {
                return true;
            }
        }
        if possible_is_interface {
            for i in t.interfaces() {
                if visit(possible, possible_is_interface, i, seen) {
                    return true;
                }
            }
        }
        false
    }
    let possible = possible.type_declaration().unwrap_or(possible);
    visit(possible.key(), possible.is_interface(), t, &mut HashSet::new())
}

fn is_static(b: BindingRef<'_>) -> bool {
    b.modifiers() & modifier::STATIC != 0
}

/// `isFieldAccess(name)`.
fn is_field_access(name: Node<'_>) -> bool {
    let Some(variable) = name.binding().filter(|b| b.is_variable()) else { return false };
    if !variable.is_field() {
        return false;
    }
    if name.identifier() == "length" {
        if let Some(parent) = name.parent().filter(|p| p.is(NodeKind::QualifiedName)) {
            if parent.child("qualifier").and_then(|q| q.type_binding()).is_some_and(|t| t.is_array()) {
                return false;
            }
        }
    }
    !is_static(variable)
}

/// `isLocalQualified(name)`.
fn is_local_qualified(name: Node<'_>) -> bool {
    let qualifier = match name.parent() {
        Some(p) if p.is(NodeKind::FieldAccess) => p.child("expression").filter(|e| e.is(NodeKind::SimpleName)),
        Some(p) if p.is(NodeKind::QualifiedName) => p.child("qualifier"),
        _ => None,
    };
    qualifier.and_then(|q| q.binding()).is_some_and(|b| b.is_variable() && !b.is_field())
}

/// `isTargetAccess(name)`.
fn is_target_access(name: Node<'_>, target: BindingRef<'_>) -> bool {
    if name.binding().is_some_and(|b| same_key(b, target)) {
        return true;
    }
    if let Some(access) = name.parent().filter(|p| p.is(NodeKind::FieldAccess)) {
        if let Some(expression) = access.child("expression").filter(|e| matches!(e.kind(), NodeKind::SimpleName | NodeKind::QualifiedName)) {
            return is_target_access(expression, target);
        }
    } else if name.is(NodeKind::QualifiedName) {
        if let Some(q) = name.child("qualifier") {
            return is_target_access(q, target);
        }
    }
    false
}

/// What the `JavaStatusContext` text of a member needs: the names of the enclosing elements.
pub struct ContextInfo {
    file: String,
    package: String,
    folder: String,
    project: String,
}

impl ContextInfo {
    pub fn of(env: &Env<'_>, ast: &Ast) -> ContextInfo {
        let file = ast.uri.rsplit('/').next().unwrap_or("").to_owned();
        let package = ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
        let workspace = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
        let path = Url::parse(&ast.uri).ok().and_then(|u| crate::project::uri_to_path(&u));
        let project = path.as_ref().and_then(|p| workspace.project_for_path(p));
        let folder = project
            .zip(path.as_ref())
            .and_then(|(project, path)| project.source_folder_for(path).map(|sf| sf.path.strip_prefix(&project.root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default()))
            .unwrap_or_default();
        ContextInfo { file, package, folder, project: project.map(|p| p.name.clone()).unwrap_or_default() }
    }

    /// `JavaStatusContext.create(member)` / `create(cu, node)` as text.
    fn context(&self, member: Node<'_>, range: Option<Node<'_>>) -> String {
        let package = if self.package.is_empty() { "<default>" } else { self.package.as_str() };
        let mut text = String::new();
        if let Some(node) = range {
            text.push_str(&format!("[offset={}, length={}] in ", node.start(), node.length()));
        }
        text.push_str(&format!("{} [in {} [in {} [in {}]]]", self.file, package, self.folder, self.project));
        let mut lines: Vec<String> = Vec::new();
        if !self.package.is_empty() {
            lines.push(format!("  package {}", self.package));
        }
        for t in member.root().list("types") {
            if element_lines(t, 1, member, &mut lines) {
                break;
            }
        }
        for line in lines {
            text.push('\n');
            text.push_str(&line);
        }
        text
    }
}

/// The debug lines of `node` and its members (`JavaElement.toStringInfo`), up to `focus`.
fn element_lines(node: Node<'_>, depth: usize, focus: Node<'_>, lines: &mut Vec<String>) -> bool {
    let indent = "  ".repeat(depth);
    let type_text = |t: Option<Node<'_>>| t.map(|t| t.source_text()).unwrap_or_default();
    match node.kind() {
        NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::RecordDeclaration => {
            let keyword = match node.kind() {
                NodeKind::EnumDeclaration => "enum ",
                NodeKind::AnnotationTypeDeclaration => "@interface ",
                NodeKind::TypeDeclaration if node.flag("interface") => "interface ",
                _ => "class ",
            };
            lines.push(format!("{indent}{keyword}{}", node.child("name").map(|n| n.identifier()).unwrap_or_default()));
            if node.id == focus.id {
                // the context of a type lists all its members
                for member in node.list("bodyDeclarations") {
                    element_lines(member, depth + 1, focus, lines);
                }
                return true;
            }
            for member in node.list("bodyDeclarations") {
                if element_lines(member, depth + 1, focus, lines) {
                    return true;
                }
            }
            false
        }
        NodeKind::FieldDeclaration => {
            let is_static = node.modifiers() & modifier::STATIC != 0;
            for fragment in node.list("fragments") {
                lines.push(format!("{indent}{}{} {}", if is_static { "static " } else { "" }, type_text(node.child("type")), fragment.child("name").map(|n| n.identifier()).unwrap_or_default()));
            }
            false
        }
        NodeKind::MethodDeclaration => {
            let is_static = node.modifiers() & modifier::STATIC != 0;
            let parameters: Vec<String> = node.list("parameters").iter().map(|p| type_text(p.child("type"))).collect();
            let name = node.child("name").map(|n| n.identifier()).unwrap_or_default();
            let return_type = if node.flag("constructor") { String::new() } else { format!("{} ", node.child("returnType2").map(|t| t.source_text()).unwrap_or_else(|| "void".to_owned())) };
            lines.push(format!("{indent}{}{return_type}{name}({})", if is_static { "static " } else { "" }, parameters.join(", ")));
            node.id == focus.id
        }
        _ => false,
    }
}

fn add_fatal(status: &mut Status, message: &str, context: Option<String>) {
    match context {
        Some(c) => status.add_fatal(with_context(message, &c)),
        None => status.add_fatal(message),
    }
}

/// `checkInitialConditions` (without `Checks.checkIfCuBroken`).
fn check_initial(method: Node<'_>, info: &ContextInfo) -> Status {
    let mut status = Status::ok();
    let Some(binding) = method.binding() else {
        add_fatal(&mut status, "The selected element is not a method.", None);
        return status;
    };
    let method_context = || Some(info.context(method, None));
    // checkMethodDeclaration
    let modifiers = method.modifiers();
    let declaring = binding.declaring_class();
    let in_interface = declaring.is_some_and(|d| d.is_interface());
    if modifiers & modifier::STATIC != 0 {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_static_methods"), method_context());
    } else if modifiers & modifier::ABSTRACT != 0 || (in_interface && modifiers & modifier::DEFAULT == 0 && method.child("body").is_none()) {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_single_implementation"), method_context());
    }
    if modifiers & modifier::NATIVE != 0 {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_native_methods"), method_context());
    }
    if modifiers & modifier::SYNCHRONIZED != 0 {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_synchronized_methods"), method_context());
    }
    if method.flag("constructor") {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_constructors"), method_context());
    }
    if declaring.is_some_and(|d| d.is_annotation()) {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_annotation"), method_context());
    } else if in_interface && modifiers & modifier::DEFAULT == 0 {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_interface"), method_context());
    }
    if !status.is_ok() {
        return status;
    }
    // checkGenericTypes
    let own: HashSet<String> = method.list("typeParameters").iter().filter_map(|p| p.binding()).map(|b| b.key().to_owned()).collect();
    for n in method.descendants() {
        if n.is(NodeKind::SimpleName) {
            if let Some(t) = n.binding().filter(|b| b.is_type() && b.is_type_variable()) {
                if !own.contains(t.key()) {
                    add_fatal(&mut status, msg("MoveInstanceMethodProcessor_no_type_variables"), Some(info.context(method, Some(n))));
                }
            }
        }
    }
    // checkMethodBody: SuperReferenceFinder
    fn super_references(node: Node<'_>, method: Node<'_>, info: &ContextInfo, status: &mut Status) {
        for c in node.children() {
            match c.kind() {
                NodeKind::AnnotationTypeDeclaration | NodeKind::AnonymousClassDeclaration | NodeKind::EnumDeclaration | NodeKind::TypeDeclaration => {}
                NodeKind::SuperFieldAccess | NodeKind::SuperMethodInvocation => {
                    add_fatal(status, msg("MoveInstanceMethodProcessor_uses_super"), Some(info.context(method, Some(c))));
                }
                _ => super_references(c, method, info, status),
            }
        }
    }
    let mut super_status = Status::ok();
    super_references(method, method, info, &mut super_status);
    status.merge(super_status);
    if let Some(declaring) = declaring {
        // EnclosingInstanceReferenceFinder
        let mut enclosing = Vec::new();
        let mut outer = declaring.declaring_class();
        while let Some(o) = outer.filter(|_| !is_static(declaring)) {
            enclosing.push(o);
            outer = o.declaring_class();
        }
        for n in method.descendants() {
            let mut hit = false;
            match n.kind() {
                NodeKind::SimpleName => {
                    let owner = match n.binding() {
                        Some(b) if b.is_variable() || b.is_method() => (!is_static(b)).then(|| b.declaring_class()).flatten(),
                        _ => None,
                    };
                    if let Some(owner) = owner {
                        hit = enclosing.iter().any(|e| type_key(*e) == type_key(owner));
                    }
                }
                NodeKind::ThisExpression if n.child("qualifier").is_some() => hit = true,
                _ => {}
            }
            if hit {
                add_fatal(&mut status, msg("MoveInstanceMethodProcessor_refers_enclosing_instances"), Some(info.context(method, Some(n))));
            }
        }
        // RecursiveCallFinder
        for n in method.descendants() {
            if n.is(NodeKind::MethodInvocation) {
                let b = n.method_binding();
                let expression = n.child("expression");
                if b.is_none() || b.is_some_and(|b| !is_static(b) && b.method_declaration().unwrap_or(b).key() == binding.method_declaration().unwrap_or(binding).key()) && expression.is_none_or(|e| e.is(NodeKind::ThisExpression)) {
                    add_fatal(&mut status, msg("MoveInstanceMethodProcessor_potentially_recursive"), Some(info.context(method, Some(n))));
                }
            }
        }
    }
    // checkPossibleTargets
    if compute_targets(method).is_empty() {
        add_fatal(&mut status, msg("MoveInstanceMethodProcessor_cannot_be_moved"), method_context());
    }
    status
}

/// `is18OrHigherInterface(binding)`.
fn is_interface_target(b: BindingRef<'_>) -> bool {
    b.is_interface() && !b.is_annotation()
}

/// `getFieldBinding(expression)` of the `ReadyOnlyFieldFinder`.
fn field_binding_of(expression: Node<'_>) -> Option<BindingRef<'_>> {
    match expression.kind() {
        NodeKind::FieldAccess => expression.child("name").and_then(|n| n.binding()),
        NodeKind::SimpleName | NodeKind::QualifiedName => expression.binding().filter(|b| b.is_variable() && b.is_field()),
        _ => None,
    }
}

/// `computeTargetCategories(declaration)`: the possible targets.
fn compute_targets<'a>(method: Node<'a>) -> Vec<BindingRef<'a>> {
    let mut possible: Vec<BindingRef<'a>> = Vec::new();
    let Some(binding) = method.binding() else { return possible };
    let Some(declaring) = binding.declaring_class() else { return possible };
    // getArgumentBindings
    let mut arguments = Vec::new();
    for p in method.list("parameters") {
        match p.binding() {
            Some(b) => arguments.push(b),
            None => {
                arguments.clear();
                break;
            }
        }
    }
    for b in arguments {
        let Some(t) = b.var_type() else { continue };
        if (t.is_class() || t.is_enum() || is_interface_target(t)) && t.is_from_source() {
            possible.push(b);
        }
    }
    // ReadyOnlyFieldFinder
    let mut found: Vec<BindingRef<'a>> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    for f in declaring.declared_fields().unwrap_or_default() {
        if !f.has(bflag::SYNTHETIC) && keys.insert(f.key().to_owned()) {
            found.push(f);
        }
    }
    let mut written: HashSet<String> = HashSet::new();
    fn visit<'a>(n: Node<'a>, found: &mut Vec<BindingRef<'a>>, keys: &mut HashSet<String>, written: &mut HashSet<String>) {
        match n.kind() {
            NodeKind::Assignment => {
                if let Some(b) = n.child("leftHandSide").and_then(field_binding_of) {
                    written.insert(b.key().to_owned());
                }
            }
            NodeKind::PostfixExpression => {
                if let Some(b) = n.child("operand").and_then(field_binding_of) {
                    written.insert(b.key().to_owned());
                }
            }
            NodeKind::PrefixExpression => {
                if let Some(b) = n.child("operand").and_then(field_binding_of) {
                    written.insert(b.key().to_owned());
                }
                return;
            }
            NodeKind::FieldAccess => {
                if n.child("expression").is_some_and(|e| e.is(NodeKind::ThisExpression)) {
                    if let Some(b) = n.child("name").and_then(|x| x.binding()) {
                        if keys.insert(b.key().to_owned()) {
                            found.push(b);
                        }
                    }
                }
            }
            NodeKind::SimpleName => {
                if is_field_access(n) && !is_qualified_entity(n) {
                    if let Some(b) = n.binding() {
                        if keys.insert(b.key().to_owned()) {
                            found.push(b);
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        for c in n.children() {
            visit(c, found, keys, written);
        }
    }
    visit(method, &mut found, &mut keys, &mut written);
    for f in &found {
        if !written.contains(f.key()) {
            if let Some(t) = f.var_type() {
                if (t.is_class() || is_interface_target(t)) && t.is_from_source() {
                    possible.push(*f);
                }
            }
        }
    }
    possible
}

/// `isQualifiedEntity(name)`.
fn is_qualified_entity(name: Node<'_>) -> bool {
    match name.parent() {
        Some(p) if p.is(NodeKind::QualifiedName) && p.child("name").is_some_and(|n| n.id == name.id) => true,
        Some(p) if p.is(NodeKind::FieldAccess) && p.child("name").is_some_and(|n| n.id == name.id) => true,
        Some(p) if p.is(NodeKind::SuperFieldAccess) => true,
        Some(p) if p.is(NodeKind::MethodInvocation) => p.child("expression").is_some() && p.child("name").is_some_and(|n| n.id == name.id),
        _ => false,
    }
}

/// `ThisReferenceFinder`: whether the body refers to `this` (`needsTargetNode`).
fn needs_target_node(method: Node<'_>, target: BindingRef<'_>) -> bool {
    let mut found = false;
    fn visit(n: Node<'_>, target: BindingRef<'_>, found: &mut bool) {
        match n.kind() {
            NodeKind::MethodInvocation => {
                if n.method_binding().is_some_and(|b| !is_static(b)) && n.child("expression").is_none() {
                    *found = true;
                }
            }
            NodeKind::SimpleName => {
                if is_field_access(n) && !is_local_qualified(n) && !is_target_access(n, target) {
                    *found = true;
                } else if n.parent().is_some_and(|p| p.is(NodeKind::ClassInstanceCreation) && p.child("expression").is_none()) {
                    let ty = n.parent().and_then(|p| p.child("type"));
                    if let Some(b) = ty.and_then(|t| t.binding()) {
                        if b.is_member() && b.modifiers() & modifier::PUBLIC == 0 && !is_static(b) {
                            *found = true;
                        }
                    }
                } else if let Some(simple) = n.parent().filter(|p| p.is(NodeKind::SimpleType)) {
                    if let Some(b) = simple.binding() {
                        if b.is_member() && b.modifiers() & modifier::PUBLIC == 0 && !is_static(b) {
                            *found = true;
                        }
                    }
                }
                return;
            }
            NodeKind::ThisExpression => {
                *found = true;
                return;
            }
            _ => {}
        }
        for c in n.children() {
            visit(c, target, found);
        }
    }
    visit(method, target, &mut found);
    found
}

fn variable_json(b: BindingRef<'_>) -> Value {
    json!({
        "bindingKey": b.key(),
        "name": b.name(),
        "type": b.var_type().map(|t| t.name()).unwrap_or(""),
        "isField": b.is_field(),
        "isSelected": false,
    })
}

/// `getInstanceMethodDestinations` after the compilation unit lookup.
pub fn possible_targets(env: &Env<'_>, sel: &Selection) -> Result<Vec<Value>, String> {
    let ctx = sel.context();
    let Some(method) = selected_method(&ctx) else { return Err("The selected element is not a method.".to_owned()) };
    if method.binding().is_none() {
        return Err("The selected element is not a method.".to_owned());
    }
    let info = ContextInfo::of(env, &sel.ast);
    let status = check_initial(method, &info);
    if status.has_fatal_error() {
        let message = status.entries.iter().find(|e| e.severity >= super::severity::FATAL).map(|e| message_of(&e.message).to_owned());
        return Err(message.unwrap_or_default());
    }
    Ok(compute_targets(method).into_iter().map(variable_json).collect())
}

// ─── The change ─────────────────────────────────────────────────────────────

fn fail(status: &Status) -> String {
    format!("Failed to move instance method. Reason:\n{}", super::confirmation::messages(status, true))
}

/// `Strings.getImportedTypeNames(sourceCu, targetCu)`.
fn imported_type_names(source: &Ast, target: &Ast) -> HashSet<String> {
    let names = |ast: &Ast| -> HashSet<String> { ast.root().list("imports").iter().filter_map(|i| i.child("name")).map(|n| n.identifier()).collect() };
    let source_imports = names(source);
    names(target).into_iter().filter(|n| !source_imports.contains(n)).map(|n| n.rsplit('.').next().unwrap_or(&n).to_owned()).collect()
}

/// `type.getTypeQualifiedName('.')` of a type binding.
fn type_qualified_name(b: BindingRef<'_>) -> String {
    let decl = b.type_declaration().unwrap_or(b);
    let qualified = decl.qualified_name();
    match decl.package_name().filter(|p| !p.is_empty()) {
        Some(package) => qualified.strip_prefix(&format!("{package}.")).unwrap_or(qualified).to_owned(),
        None => qualified.to_owned(),
    }
}

struct Unit {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    cu: CuRewrite,
}

pub async fn move_instance_method(env: &Env<'_>, sel: &Selection, destination: &Value) -> MoveResult {
    let ctx = sel.context();
    let Some(method) = selected_method(&ctx) else {
        return Err("Failed to move instance method because no method is selected or no destination is specified.".to_owned());
    };
    if method.binding().is_none() {
        return Err("Failed to move instance method because the selected element is not a method.".to_owned());
    }
    let ast = sel.ast.clone();
    let info = ContextInfo::of(env, &ast);
    let status = check_initial(method, &info);
    if status.severity() >= super::severity::FATAL {
        return Err(fail(&status));
    }
    let key = destination["bindingKey"].as_str().unwrap_or("");
    let targets = compute_targets(method);
    let Some(target) = targets.iter().copied().find(|t| t.key() == key) else {
        return Err(format!("Failed to move instance method because cannot find the target {}", destination["name"].as_str().unwrap_or("")));
    };
    let Some(target_type) = target.var_type() else { return Err(fail(&Status::fatal(msg("MoveInstanceMethodProcessor_no_resolved_target")))) };
    let target_type_declaration = target_type.type_declaration().unwrap_or(target_type);
    let Some((target_ast, target_decl_id)) = find_type(env, &ast, target_type_declaration.qualified_name()).await else {
        return Err(fail(&Status::fatal(msg("MoveInstanceMethodProcessor_no_binary"))));
    };
    // conflicts: a method named like the target type
    let method_name = method.child("name").map(|n| n.identifier()).unwrap_or_default();
    if method_name == target_type_declaration.name() {
        let message = crate::correction::messages::format(msg("MoveInstanceMethodProcessor_method_type_clash"), &[&method_name]);
        let context = ContextInfo::of(env, &target_ast).context(target_ast.node(target_decl_id), None);
        return Err(fail(&Status::fatal(with_context(&message, &context))));
    }

    let options = env.options(&ast.uri).await;
    let same_cu = target_ast.uri == ast.uri;
    let declaring = method.binding().and_then(|b| b.declaring_class()).expect("declaring class");
    let needs_target = needs_target_node(method, target);
    // fTargetName = suggestTargetName()
    let target_name = {
        let mut reserved: Vec<String> = method.list("parameters").iter().filter_map(|p| p.child("name").map(|n| n.identifier())).collect();
        if let Some(body) = method.child("body") {
            let mut analyzer = ScopeAnalyzer::new(ast.root());
            for b in analyzer.declarations_after(body.start(), VARIABLES).unwrap_or_default() {
                reserved.push(b.name().to_owned());
            }
        }
        suggest_variable_names(VarKind::Parameter, declaring.name(), 0, &reserved, &options, true).into_iter().next().filter(|n| !n.contains('$')).unwrap_or_else(|| "arg".to_owned())
    };

    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    for a in [&ast, &target_ast] {
        if !units.contains_key(&a.uri) {
            let o = env.options(&a.uri).await;
            let cu = CuRewrite::new(a, &o);
            units.insert(a.uri.clone(), Unit { ast: a.clone(), options: o, cu });
        }
    }

    // ── MemberVisibilityAdjustor.adjustVisibility (outgoing) and the adjustments of createMethodCopy ──
    let target_package = target_type_declaration.package_name().unwrap_or("").to_owned();
    let method_binding = method.binding().expect("binding");
    let method_key = method_binding.method_declaration().unwrap_or(method_binding).key().to_owned();
    let mut adjustments = Adjustments::default();
    {
        let referencing = Referencing::Type { binding: target_type_declaration, uri: target_ast.uri.clone() };
        adjustments.adjust_outgoing(env, &ast, &referencing, method, &method_key).await;
    }
    // `RefactoringStatus.hasError()`: the non-fatal errors of the final conditions and of the call sites.
    let mut status = conflicting_errors(env, &target_ast, method, target, target_type_declaration, &target_name, needs_target).await;
    // VisibilityAdjustingArgumentFactory.adjustTypeVisibility (createMethodArguments)
    {
        let parameters = method.list("parameters");
        for p in &parameters {
            let Some(b) = p.binding() else { continue };
            if same_key(b, target) {
                if needs_target {
                    adjust_type_visibility(env, &ast, &mut adjustments, declaring, &target_package).await;
                }
            } else if let Some(t) = b.var_type() {
                adjust_type_visibility(env, &ast, &mut adjustments, t, &target_package).await;
            }
        }
        if needs_target && target.is_field() {
            adjust_type_visibility(env, &ast, &mut adjustments, declaring, &target_package).await;
        }
    }
    // MethodBodyRewriter.visit(ClassInstanceCreation): non-public constructors
    if let Some(body) = method.child("body") {
        for creation in body.descendants().filter(|n| n.is(NodeKind::ClassInstanceCreation) && !n.parent().is_some_and(|p| p.is(NodeKind::ClassInstanceCreation))) {
            let Some(constructor) = creation.method_binding() else { continue };
            if constructor.modifiers() & modifier::PUBLIC != 0 || !constructor.declaring_class().is_some_and(|d| d.is_from_source()) {
                continue;
            }
            let same = constructor.declaring_class().is_some_and(|d| package_of(d) == target_package);
            let keyword = if same { None } else { Some("public") };
            adjustments.put_outgoing(env, &ast, constructor.method_declaration().unwrap_or(constructor), keyword).await;
        }
    }

    // ── createMethodCopy ──
    let use_this = match Url::parse(&target_ast.uri) {
        Ok(target_url) => crate::features::accessors::profile(env.dispatcher, &target_url).await.use_this,
        Err(_) => false,
    };
    let stub_text = {
        let mut sr = ASTRewrite::new(ast.clone());
        let target_decl = target_ast.node(target_decl_id);
        let mut scratch = ImportRewrite::create_for_corrections(target_ast.clone(), &options);
        let target_imports: &mut ImportRewrite = if same_cu { &mut scratch } else { &mut units.get_mut(&target_ast.uri).expect("target").cu.imports };
        let same_package = declaring.package_name() == target_type_declaration.package_name();
        // visibility
        let binding = method.binding().expect("binding");
        let method_flags = binding.modifiers();
        let rank = |m: i32| -> i32 {
            if m & modifier::PRIVATE != 0 {
                0
            } else if m & modifier::PROTECTED != 0 {
                2
            } else if m & modifier::PUBLIC != 0 {
                3
            } else {
                1
            }
        };
        let is_default_method = method.modifiers() & modifier::DEFAULT != 0;
        let target_is_interface = target_type.is_interface();
        if is_default_method && !target_is_interface {
            crate::correction::modifier_corrections::set_modifiers(&mut sr, RNode::Orig(method.id), modifier::PUBLIC, modifier::PRIVATE | modifier::PROTECTED | modifier::DEFAULT);
        } else if !is_default_method && target_is_interface {
            crate::correction::modifier_corrections::set_modifiers(&mut sr, RNode::Orig(method.id), modifier::DEFAULT, modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE | modifier::FINAL);
        } else if !same_package && rank(method_flags) < rank(modifier::PUBLIC) {
            crate::correction::modifier_corrections::set_modifiers(&mut sr, RNode::Orig(method.id), modifier::PUBLIC, modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE);
        } else if same_package && rank(method_flags) < rank(0) {
            // private methods become package visible
            crate::correction::modifier_corrections::set_modifiers(&mut sr, RNode::Orig(method.id), 0, modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE);
        }
        // @Override annotations
        for m in method.list("modifiers") {
            if m.kind().is_annotation() && m.type_binding().or_else(|| m.binding()).is_some_and(|b| b.qualified_name() == "java.lang.Override") {
                sr.remove(RNode::Orig(m.id));
            }
        }
        let context = import_context(&target_ast, target_decl, &options);
        // createMethodArguments
        let anonymous_refs = anonymous_references(method, declaring);
        let source_imports_target = imported_type_names(&ast, &target_ast);
        {
            let mut arguments: Vec<RNode> = Vec::new();
            let parameters = method.list("parameters");
            let size = parameters.len();
            for (i, p) in parameters.iter().enumerate() {
                let Some(b) = p.binding() else { continue };
                if same_key(b, target) {
                    if needs_target {
                        arguments.push(target_parameter(&mut sr, target_imports, declaring, &target_name, anonymous_refs));
                    }
                } else {
                    let last = i + 1 == size;
                    arguments.push(argument_parameter(&mut sr, target_imports, &context, b, last, method));
                }
            }
            if needs_target && target.is_field() {
                arguments.insert(0, target_parameter(&mut sr, target_imports, declaring, &target_name, anonymous_refs));
            }
            for p in &parameters {
                sr.list_remove(RNode::Orig(method.id), "parameters", RNode::Orig(p.id));
            }
            for a in arguments {
                sr.list_insert_last(RNode::Orig(method.id), "parameters", a);
            }
            // return type
            if let Some(return_type) = binding.return_type() {
                let mut node = target_imports.add_import_type(return_type, &mut sr, &context, TypeLocation::ReturnType);
                if sr.kind(node) == NodeKind::SimpleType && source_imports_target.contains(return_type.name()) {
                    let name = sr.new_name(return_type.qualified_name());
                    node = sr.new_simple_type(name);
                }
                sr.set(RNode::Orig(method.id), "returnType2", Some(node));
            }
        }
        // createMethodComment
        if method.child("javadoc").is_some() {
            update_javadoc(&mut sr, method, target, needs_target, target.is_field(), &target_name, &options);
        }
        // createMethodBody
        if let Some(body) = method.child("body") {
            let (_, statics) = crate::features::organize_imports::operation::import_references(method);
            let static_imports: HashSet<String> = statics.iter().filter_map(|n| n.binding()).map(|b| b.method_declaration().or_else(|| b.variable_declaration()).unwrap_or(b).key().to_owned()).collect();
            let package_name = ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier());
            let mut rewriter = BodyRewriter { method, target, target_type, target_name: &target_name, rw: &mut sr, imports: target_imports, static_imports, anonymous: 0, same_cu, package_name, use_this };
            rewriter.visit(body);
        }
        // createMethodContent
        sr.set_source_range(method.id, method.start(), method.length());
        sr.track(method.id);
        let tree = crate::rewrite::formatter::rewrite_with_bridge(&sr, &options, env.dispatcher).await.map_err(|e| e.to_string())?;
        let marker = tree
            .edits
            .iter()
            .position(|e| matches!(e.kind, EditKind::RangeMarker) && e.offset == method.start() as i32 && e.length == method.length() as i32)
            .ok_or_else(|| "Failed to move instance method because the moved method could not be tracked.".to_owned())?;
        let content = indent::from_u16(&tree.rendered(marker, &ast.source));
        let (tab, width) = (indent::tab_width(&options), indent::indent_width(&options));
        let line_start = ast.source[..method.start()].iter().rposition(|c| *c == b'\n' as u16 || *c == b'\r' as u16).map_or(0, |i| i + 1);
        let line_end = ast.source[method.start()..].iter().position(|c| *c == b'\n' as u16 || *c == b'\r' as u16).map_or(ast.source.len(), |i| method.start() + i);
        let units = indent::measure_indent_units(&ast.source[line_start..line_end], tab, width);
        let delimiter = crate::rewrite::analyzer::default_line_delimiter(&ast.source);
        indent::change_indent(&content, units, tab, width, "", &delimiter)
    };

    // ── createMethodImports ──
    if !same_cu {
        let unit = units.get_mut(&target_ast.uri).expect("target");
        let target_decl = target_ast.node(target_decl_id);
        let _ = target_decl;
        let (types, statics) = crate::features::organize_imports::operation::import_references(method);
        for name in types {
            if let Some(b) = name.binding().filter(|b| b.is_type()) {
                unit.cu.imports.add_import_binding(b, &DefaultContext);
                unit.cu.remover.register_added_import(name.identifier().as_str());
            }
        }
        for name in statics {
            let Some(b) = name.binding() else { continue };
            let Some(owner) = b.declaring_class() else { continue };
            if b.is_variable() {
                unit.cu.imports.add_static_import(owner.qualified_name(), b.name(), true, &DefaultContext);
                unit.cu.remover.register_added_static_import(owner.qualified_name(), b.name(), true);
            } else if b.is_method() {
                unit.cu.imports.add_static_import(owner.qualified_name(), b.name(), false, &DefaultContext);
                unit.cu.remover.register_added_static_import(owner.qualified_name(), b.name(), false);
            }
        }
    }

    // ── The references to the method: invocations and Javadoc references ──
    let url = Url::parse(&ast.uri).map_err(|e| e.to_string())?;
    let name_node = method.child("name").ok_or_else(|| "Failed to move instance method because the selected element is not a method.".to_owned())?;
    let mut sites: Vec<Site> = Vec::new();
    if let Some(locations) = crate::features::navigation::references(env.dispatcher, &url, ast.position(name_node.start()), false).await {
        let mut known: Vec<Arc<Ast>> = Vec::new();
        let binary = match name_node.binding() {
            Some(declared) => has_binary_references(env, &url, declared).await,
            None => false,
        };
        if binary {
            status.add_error(msg("ReferencesInBinaryContext_binaryRefsNotUpdated"));
        }
        for location in locations {
            let location_ast = match known.iter().find(|a| a.uri == location.uri.as_str()) {
                Some(a) => a.clone(),
                None => {
                    let fetched = if location.uri.as_str() == ast.uri {
                        ast.clone()
                    } else {
                        match crate::semantic_ast::fetch(env.dispatcher, &location.uri).await {
                            Ok(a) => a,
                            Err(_) => continue,
                        }
                    };
                    known.push(fetched.clone());
                    fetched
                }
            };
            let (Some(start), Some(end)) = (location_ast.offset_of(location.range.start), location_ast.offset_of(location.range.end)) else { continue };
            let finder = crate::semantic_ast::finder::NodeFinder::new(location_ast.root(), start, end.saturating_sub(start));
            let Some(node) = finder.covered.filter(|n| n.start() == start && n.length() == end - start).or(finder.covering) else { continue };
            // A Javadoc reference `{@link Type#method(..)}`
            if let Some(reference) = std::iter::once(node).chain(node.ancestors()).find(|a| a.is(NodeKind::MethodRef)) {
                sites.push(Site { ast: location_ast.clone(), id: reference.id, javadoc: true });
                continue;
            }
            let mut node = node;
            if node.is(NodeKind::SimpleName) {
                if let Some(p) = node.parent().filter(|p| matches!(p.kind(), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation)) {
                    node = p;
                }
            }
            if !matches!(node.kind(), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation) {
                continue;
            }
            sites.push(Site { ast: location_ast.clone(), id: node.id, javadoc: false });
        }
    }

    // ── createMethodJavadocReferences ──
    for site in sites.iter().filter(|s| s.javadoc) {
        ensure_unit(&mut units, env, &site.ast).await;
        let unit = units.get_mut(&site.ast.uri).expect("javadoc unit");
        // `rewrite.replace(node, ast.newMethodRef(), null)`: the successor has no qualifier and the name `MISSING`.
        let successor = unit.cu.rewrite.new_node(NodeKind::MethodRef);
        let name = unit.cu.rewrite.new_simple_name("MISSING");
        unit.cu.rewrite.put_child(successor, "name", name);
        unit.cu.rewrite.replace(RNode::Orig(site.id), Some(successor));
    }

    // ── createMethodDelegator: inline the call sites ──
    let mut removable = true;
    if is_overridden_or_overriding(env, &ast, declaring, method_binding).await {
        // `MoveInstanceMethodProcessor_inline_overridden` (a warning): no call site is inlined.
        removable = false;
    } else {
        for site in sites.iter().filter(|s| !s.javadoc) {
            ensure_unit(&mut units, env, &site.ast).await;
            let invocation = site.ast.node(site.id);
            // createInlinedTargetExpression for qualified calls with a field target
            let mut getter = None;
            if target.is_field() && invocation.is(NodeKind::MethodInvocation) && invocation.child("expression").is_some() {
                let call_package = site.ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
                let access = adjusted_target_access(env, &ast, &mut adjustments, target, target_type, &call_package, &options).await;
                if access.error {
                    status.add_error(crate::correction::messages::format(msg("MoveInstanceMethodProcessor_cannot_access_or_adjust"), &[target_type.qualified_name()]));
                }
                getter = access.getter;
            }
            let unit = units.get_mut(&site.ast.uri).expect("call site unit");
            let inliner = Inliner { method, target, needs_target, method_name: &method_name, getter };
            if !inliner.inline(unit, invocation, &mut status) {
                removable = false;
            }
        }
    }
    if removable {
        // fRemove
        let unit = units.get_mut(&ast.uri).expect("source");
        unit.cu.rewrite.remove(RNode::Orig(method.id));
        if !same_cu {
            unit.cu.remover.register_removed_node(method.id);
        }
    } else {
        // createMethodDelegation: the original method keeps its signature and delegates.
        let unit = units.get_mut(&ast.uri).expect("source");
        create_delegate(env, unit, method, target, &method_name, needs_target, same_cu).await?;
    }

    // Do not adjust visibility of a target field; references to the field will be removed anyway.
    if target.is_field() && method.modifiers() & modifier::PRIVATE != 0 {
        adjustments.remove(target.variable_declaration().unwrap_or(target).key());
    }
    for adjustment in &adjustments.items {
        ensure_unit(&mut units, env, &adjustment.ast).await;
        let unit = units.get_mut(&adjustment.ast.uri).expect("adjusted unit");
        adjustment.rewrite(&mut unit.cu.rewrite);
    }

    // ── createMethodSignature: insert the moved method ──
    {
        let unit = units.get_mut(&target_ast.uri).expect("target");
        let target_decl = target_ast.node(target_decl_id);
        let stub = unit.cu.rewrite.create_string_placeholder(&stub_text, NodeKind::MethodDeclaration);
        let container = target_decl.list("bodyDeclarations");
        let index = insertion_index(NodeKind::MethodDeclaration, &container);
        unit.cu.rewrite.list_insert_at(RNode::Orig(target_decl.id), "bodyDeclarations", stub, index as i32);
    }

    // The change: source, target, others.
    let mut changes: Vec<CuChange> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    order.push(ast.uri.clone());
    if !same_cu {
        order.push(target_ast.uri.clone());
    }
    for uri in units.keys() {
        if !order.contains(uri) {
            order.push(uri.clone());
        }
    }
    for uri in order {
        if let Some(unit) = units.remove(&uri) {
            changes.push(unit.cu.into_change());
        }
    }
    Ok(Moved { ops: cu_ops(env, changes).await?, status })
}

/// A reference to the moved method.
struct Site {
    ast: Arc<Ast>,
    /// The invocation, or the `MethodRef` of a Javadoc reference.
    id: NodeId,
    javadoc: bool,
}

async fn ensure_unit(units: &mut BTreeMap<String, Unit>, env: &Env<'_>, ast: &Arc<Ast>) {
    if !units.contains_key(&ast.uri) {
        let options = env.options(&ast.uri).await;
        let cu = CuRewrite::new(ast, &options);
        units.insert(ast.uri.clone(), Unit { ast: ast.clone(), options, cu });
    }
}

/// `Bindings.equals(a.getPackage(), b.getPackage())` as the package name of a type.
fn package_of(b: BindingRef<'_>) -> String {
    b.type_declaration().unwrap_or(b).package_name().unwrap_or("").to_owned()
}

/// The non-fatal problems `MoveInstanceMethodProcessor.checkFinalConditions` finds before the change
/// is created.
async fn conflicting_errors(env: &Env<'_>, target_ast: &Arc<Ast>, method: Node<'_>, target: BindingRef<'_>, target_type: BindingRef<'_>, target_name: &str, needs_target: bool) -> Status {
    let format = crate::correction::messages::format;
    let mut status = Status::ok();
    let method_name = method.child("name").map(|n| n.identifier()).unwrap_or_default();
    // checkConflictingTarget
    let parameters = method.list("parameters");
    if parameters.iter().any(|p| p.child("name").is_some_and(|n| n.identifier() == target_name)) {
        status.add_error(msg("MoveInstanceMethodProcessor_target_name_already_used"));
    }
    // checkConflictingMethod
    let count = parameters.len() as i32 - i32::from(!target.is_field()) + i32::from(needs_target);
    for _ in target_type.declared_methods().unwrap_or_default().iter().filter(|m| m.name() == method_name && m.parameter_types().len() as i32 == count) {
        status.add_error(format(msg("MoveInstanceMethodProcessor_method_already_exists"), &[&method_name, target_type.name()]));
    }
    // checkOverrideOuterMethod
    let types: Vec<String> = parameters.iter().filter_map(|p| p.child("type")).map(|t| t.source_text()).collect();
    let key = target_type.key().to_owned();
    for (unit, id) in super::make_static::all_subtypes(env, target_ast, target_type).await {
        let subtype = unit.node(id);
        let Some(binding) = subtype.binding().filter(|b| b.is_local() || b.is_anonymous()) else { continue };
        let direct = binding.superclass().into_iter().chain(binding.interfaces()).any(|s| s.type_declaration().unwrap_or(s).key() == key);
        let mut inherited: Vec<String> = Vec::new();
        let mut current = (!binding.is_anonymous()).then_some(binding);
        while let Some(t) = current {
            inherited.push(t.qualified_name().to_owned());
            current = t.superclass();
        }
        let conflict = direct && subtype.descendants().filter(|n| n.is(NodeKind::MethodInvocation)).any(|call| {
            let Some(called) = call.method_binding().filter(|b| b.name() == method_name) else { return false };
            let own = called.declaring_class().is_some_and(|d| inherited.iter().any(|i| i == d.qualified_name()));
            !own && called.parameter_types().iter().map(|p| p.qualified_name()).eq(types.iter().map(String::as_str))
        });
        if conflict {
            status.add_error(format(msg("MoveInstanceMethodProcessor_method_will_override_call_in_inner_subclass"), &[binding.qualified_name()]));
        }
    }
    // checkTargetNullCheck
    let compared = method.descendants().any(|n| {
        n.is(NodeKind::InfixExpression)
            && matches!(n.simple("operator"), Some("==") | Some("!="))
            && n.child("rightOperand").is_some_and(|r| r.is(NodeKind::NullLiteral))
            && n.child("leftOperand").is_some_and(|l| l.kind().is_name() && l.binding().is_some_and(|b| same_key(b, target)))
    });
    if compared {
        status.add_error(format(msg("MoveInstanceMethodProcessor_target_null_comparison"), &[target.name()]));
    }
    status
}

/// `BindingLabelProviderCore.getBindingLabel(method, ALL_FULLY_QUALIFIED)`.
fn method_label(method: BindingRef<'_>) -> String {
    let declaring = method.declaring_class().map(|d| d.qualified_name().to_owned()).unwrap_or_default();
    format!("{declaring}.{}({})", method.name(), if method.parameter_types().is_empty() { "" } else { "..." })
}

/// `VisibilityAdjustingArgumentFactory.adjustTypeVisibility(binding)`.
async fn adjust_type_visibility(env: &Env<'_>, ast: &Arc<Ast>, adjustments: &mut Adjustments, binding: BindingRef<'_>, target_package: &str) {
    if binding.is_array() || binding.is_primitive() || binding.is_type_variable() || binding.is_wildcard_type() || binding.is_capture() {
        return;
    }
    let declaration = binding.type_declaration().unwrap_or(binding);
    if !declaration.is_from_source() || declaration.modifiers() & modifier::PUBLIC != 0 {
        return;
    }
    let same = package_of(declaration) == target_package;
    let keyword = if same { None } else { Some("public") };
    adjustments.put_outgoing(env, ast, declaration, keyword).await;
}

/// The result of `createAdjustedTargetExpression`.
#[derive(Default)]
struct TargetAccess {
    /// The getter that replaces the access to the field.
    getter: Option<String>,
    /// `MoveInstanceMethodProcessor_cannot_access_or_adjust` was added to the status.
    error: bool,
}

/// `createAdjustedTargetExpression` for a call site in the package `call_package`: the adjustment
/// of the non-public target field (or its getter).
async fn adjusted_target_access(
    env: &Env<'_>,
    ast: &Arc<Ast>,
    adjustments: &mut Adjustments,
    target: BindingRef<'_>,
    target_type: BindingRef<'_>,
    call_package: &str,
    options: &BTreeMap<String, String>,
) -> TargetAccess {
    use super::move_visibility::{has_lower_visibility, keyword_flag};
    let mut access = TargetAccess::default();
    if target.modifiers() & modifier::PUBLIC != 0 || !target.is_field() {
        return access;
    }
    let field = target.variable_declaration().unwrap_or(target);
    let Some(declaring) = field.declaring_class().filter(|d| d.is_from_source()) else { return access };
    let same = package_of(declaring) == call_package;
    let keyword = if same { None } else { Some("public") };
    // GetterSetterUtil.getGetter(field)
    let boolean = target_type.is_primitive() && target_type.name() == "boolean";
    let declared = declaring.type_declaration().unwrap_or(declaring).declared_methods().unwrap_or_default();
    let candidate = |use_is: bool| -> Option<BindingRef<'_>> {
        let decl = crate::features::java_model::FieldDecl {
            name: field.name().to_owned(),
            name_range: (0, 0),
            source: (0, 0),
            flags: field.modifiers() as u32,
            enum_constant: false,
            record_component: false,
            type_label: boolean.then(|| "boolean".to_owned()),
            type_signature: None,
            children: Vec::new(),
        };
        let name = crate::features::accessors::naming::getter_of_field(&decl, options, use_is);
        declared.iter().copied().find(|m| m.name() == name && m.parameter_types().is_empty() && !m.is_constructor())
    };
    let mut getter = candidate(true);
    if boolean && getter.is_none() {
        getter = candidate(false);
    }
    if let Some(getter) = getter {
        // ASTNodeSearchUtil.getMethodDeclarationNode(getter, fSourceRewrite.getRoot())
        if ast.binding_by_key(getter.key()).and_then(|b| b.declaring_node()).is_some() {
            if has_lower_visibility(getter.modifiers(), keyword_flag(keyword)) && adjustments.needs(getter.key(), keyword) {
                adjustments.put_outgoing(env, ast, getter, keyword).await;
            }
            access.getter = Some(getter.name().to_owned());
            return access;
        }
    }
    if has_lower_visibility(field.modifiers(), keyword_flag(keyword)) && adjustments.needs(field.key(), keyword) {
        if has_lower_visibility(target_type.type_declaration().unwrap_or(target_type).modifiers(), keyword_flag(keyword)) {
            access.error = true;
        }
        adjustments.put_outgoing(env, ast, field, keyword).await;
    }
    access
}

/// The method is found in a sub- or supertype of its declaring type (`inline_overridden`).
async fn is_overridden_or_overriding(env: &Env<'_>, ast: &Arc<Ast>, declaring: BindingRef<'_>, method: BindingRef<'_>) -> bool {
    use super::make_static::{all_subtypes, is_similar};
    for (unit, id) in all_subtypes(env, ast, declaring).await {
        let Some(b) = unit.node(id).binding() else { continue };
        if b.declared_methods().unwrap_or_default().iter().any(|m| !m.is_constructor() && is_similar(*m, method)) {
            return true;
        }
    }
    let supers = super::make_static::all_supertypes(declaring);
    supers.iter().any(|s| s.declared_methods().unwrap_or_default().iter().any(|m| !m.is_constructor() && is_similar(*m, method)))
}

/// `createMethodDelegation`: `DelegateInstanceMethodCreator.prepareDelegate()` and `createEdit()` with
/// `setCopy(false)`. The body of the original method delegates to the moved method; the Javadoc is
/// only extended when delegates are deprecated (jdt.ls turns that off).
async fn create_delegate(env: &Env<'_>, unit: &mut Unit, method: Node<'_>, target: BindingRef<'_>, method_name: &str, needs_target: bool, same_cu: bool) -> Result<(), String> {
    let ast = unit.ast.clone();
    let Some(body) = method.child("body") else { return Ok(()) };
    let Some(parent) = method.parent() else { return Ok(()) };
    let declaring = method.binding().and_then(|b| b.declaring_class()).expect("declaring class");
    let mut dr = ASTRewrite::new(ast.clone());
    // createSimpleTargetAccessExpression
    let parameters = method.list("parameters");
    let mut expression = None;
    let shadows = parameters.iter().filter_map(|p| p.binding()).any(|b| declaring.type_declaration().unwrap_or(declaring).declared_fields().unwrap_or_default().iter().any(|f| f.name() == b.name()));
    if target.declaring_class().is_some() && shadows {
        let this = dr.new_this_expression();
        let name = dr.new_simple_name(target.name());
        expression = Some(dr.new_field_access(this, name));
    }
    let expression = expression.unwrap_or_else(|| dr.new_simple_name(target.name()));
    // createArgumentList
    let mut arguments: Vec<RNode> = Vec::new();
    for p in &parameters {
        let binding = p.binding();
        if binding.is_some_and(|b| same_key(b, target)) {
            if needs_target {
                arguments.push(dr.new_this_expression());
            }
        } else if let Some(name) = p.child("name") {
            arguments.push(dr.new_simple_name(&name.identifier()));
        }
    }
    if needs_target && target.is_field() {
        let this = dr.new_this_expression();
        arguments.insert(0, this);
    }
    let invocation = dr.new_method_invocation(Some(expression), method_name, arguments);
    let is_void = method.child("returnType2").is_none_or(|t| t.is(NodeKind::PrimitiveType) && t.simple("primitiveTypeCode") == Some("void"));
    let statement = if is_void { dr.new_expression_statement(invocation) } else { dr.new_return_statement(Some(invocation)) };
    let block = dr.new_block(vec![statement]);
    dr.set(RNode::Orig(method.id), "body", Some(block));
    dr.track(method.id);
    let tree = crate::rewrite::formatter::rewrite_with_bridge(&dr, &unit.options, env.dispatcher).await.map_err(|e| e.to_string())?;
    let (start, length) = dr.extended_range(method.id);
    let marker = tree
        .edits
        .iter()
        .position(|e| matches!(e.kind, EditKind::RangeMarker) && e.offset == start as i32 && e.length == length as i32)
        .ok_or_else(|| "Failed to move instance method because the delegate could not be tracked.".to_owned())?;
    let text = indent::from_u16(&tree.rendered(marker, &ast.source));
    let (tab, width) = (indent::tab_width(&unit.options), indent::indent_width(&unit.options));
    let text = super::move_static::trim_indentation(&text, tab, width);
    let placeholder = unit.cu.rewrite.create_string_placeholder(&text, NodeKind::MethodDeclaration);
    unit.cu.rewrite.list_replace(RNode::Orig(parent.id), "bodyDeclarations", RNode::Orig(method.id), placeholder);
    if !same_cu {
        unit.cu.remover.register_removed_node(body.id);
    }
    Ok(())
}

/// `AnonymousClassReferenceFinder.getResult().size() > 0`.
fn anonymous_references(method: Node<'_>, declaring: BindingRef<'_>) -> bool {
    fn visit(n: Node<'_>, depth: i32, declaring: BindingRef<'_>, found: &mut bool) {
        let depth = if n.is(NodeKind::AnonymousClassDeclaration) { depth + 1 } else { depth };
        match n.kind() {
            NodeKind::MethodInvocation if depth > 0 => {
                if n.method_binding().is_some() && n.child("expression").is_none() && !n.method_binding().is_some_and(is_static) {
                    *found = true;
                }
            }
            NodeKind::SimpleName => {
                if depth > 0 && !n.parent().is_some_and(|p| p.is(NodeKind::FieldAccess)) {
                    if let Some(v) = n.binding().filter(|b| b.is_variable()) {
                        if v.declaring_class().is_some_and(|d| type_key(d) == type_key(declaring)) {
                            *found = true;
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        for c in n.children() {
            visit(c, depth, declaring, found);
        }
    }
    let mut found = false;
    visit(method, 0, declaring, &mut found);
    found
}

/// `getTargetNode()` of `createMethodArguments`.
fn target_parameter(rw: &mut ASTRewrite, imports: &mut ImportRewrite, declaring: BindingRef<'_>, target_name: &str, final_modifier: bool) -> RNode {
    let variable = rw.new_node(NodeKind::SingleVariableDeclaration);
    let type_name = imports.add_import_binding(declaring, &DefaultContext);
    let name = rw.new_name(&type_name);
    let ty = rw.new_simple_type(name);
    rw.put_child(variable, "type", ty);
    let simple = rw.new_simple_name(target_name);
    rw.put_child(variable, "name", simple);
    rw.put_simple(variable, "varargs", "false");
    if final_modifier {
        let modifiers = rw.new_modifiers(modifier::FINAL);
        rw.put_list(variable, "modifiers", modifiers);
    }
    variable
}

/// `getArgumentNode(binding, last)` of `createMethodArguments`.
fn argument_parameter(rw: &mut ASTRewrite, imports: &mut ImportRewrite, context: &dyn crate::rewrite::import_rewrite::ImportRewriteContext, binding: BindingRef<'_>, last: bool, method: Node<'_>) -> RNode {
    let variable = rw.new_node(NodeKind::SingleVariableDeclaration);
    let simple = rw.new_simple_name(binding.name());
    rw.put_child(variable, "name", simple);
    let modifiers = rw.new_modifiers(binding.modifiers());
    rw.put_list(variable, "modifiers", modifiers);
    let type_binding = binding.var_type();
    let varargs = last && method.binding().is_some_and(|m| m.is_varargs());
    if let (true, Some(t)) = (varargs, type_binding) {
        rw.put_simple(variable, "varargs", "true");
        let element = if t.is_array() { t.element_type().unwrap_or(t) } else { t };
        let name = element.name().to_owned();
        let ty = match primitive_code(&name) {
            Some(code) => {
                let n = rw.new_node(NodeKind::PrimitiveType);
                rw.put_simple(n, "primitiveTypeCode", code)
            }
            None => {
                let n = rw.new_simple_name(&name);
                rw.new_simple_type(n)
            }
        };
        rw.put_child(variable, "type", ty);
    } else {
        rw.put_simple(variable, "varargs", "false");
        if let Some(t) = type_binding {
            let ty = imports.add_import_type(t, rw, context, TypeLocation::Parameter);
            rw.put_child(variable, "type", ty);
        }
    }
    variable
}

fn primitive_code(name: &str) -> Option<&'static str> {
    ["int", "long", "short", "byte", "char", "float", "double", "boolean", "void"].into_iter().find(|p| *p == name)
}

/// `createMethodComment`: the parameter tags follow the new parameter list.
fn update_javadoc(rw: &mut ASTRewrite, method: Node<'_>, target: BindingRef<'_>, needs_target: bool, target_is_field: bool, target_name: &str, options: &BTreeMap<String, String>) {
    let Some(comment) = method.child("javadoc") else { return };
    let tags = comment.list("tags");
    let mut remaining: Vec<NodeId> = tags.iter().map(|t| t.id).collect();
    let mut param_tags: Vec<(String, Node<'_>)> = Vec::new();
    let mut reference: Option<Node<'_>> = None;
    let parameters: Vec<(String, BindingRef<'_>)> = method.list("parameters").iter().filter_map(|p| Some((p.child("name")?.identifier(), p.binding()?))).collect();
    for (name, binding) in &parameters {
        for tag in &tags {
            let tag_name = tag.simple("tagName");
            if let Some(tag_name) = tag_name {
                let fragments = tag.list("fragments");
                if tag_name == "@param" && fragments.first().is_some_and(|f| f.is(NodeKind::SimpleName) && f.identifier() == *name) {
                    param_tags.push((binding.key().to_owned(), *tag));
                    remaining.retain(|i| *i != tag.id);
                } else if reference.is_none() {
                    reference = Some(*tag);
                }
            }
        }
    }
    if parameters.is_empty() && reference.is_none() {
        for tag in &tags {
            if let Some(name) = tag.simple("tagName") {
                if name != "@param" {
                    reference = Some(*tag);
                }
            }
        }
    }
    let todo = options.get("org.eclipse.jdt.core.compiler.taskTags").and_then(|t| t.split(',').next()).filter(|t| !t.is_empty()).unwrap_or("TODO").to_owned();
    let create_param_tag = |rw: &mut ASTRewrite, name: &str| -> RNode {
        // `JavadocUtil.createParamTag`: the tag comment is the first task tag
        let tag = rw.new_node(NodeKind::TagElement);
        rw.put_simple(tag, "tagName", "@param");
        let simple = rw.new_simple_name(name);
        let text = rw.new_node(NodeKind::TextElement);
        rw.put_simple(text, "text", &todo);
        rw.put_list(tag, "fragments", vec![simple, text])
    };
    let mut arguments: Vec<RNode> = Vec::new();
    let size = parameters.len();
    for (i, (name, binding)) in parameters.iter().enumerate() {
        let _ = i;
        let _ = size;
        if same_key(*binding, target) {
            if needs_target {
                arguments.push(create_param_tag(rw, target_name));
            }
        } else if let Some((_, tag)) = param_tags.iter().find(|(k, _)| k == binding.key()) {
            arguments.push(rw.create_copy_target(tag.id));
        } else {
            arguments.push(create_param_tag(rw, name));
        }
    }
    if needs_target && target_is_field {
        let tag = create_param_tag(rw, target_name);
        arguments.insert(0, tag);
    }
    for tag in &tags {
        if !remaining.contains(&tag.id) {
            rw.list_remove(RNode::Orig(comment.id), "tags", RNode::Orig(tag.id));
        }
    }
    for a in arguments {
        match reference {
            Some(r) => rw.list_insert_before(RNode::Orig(comment.id), "tags", a, RNode::Orig(r.id)),
            None => rw.list_insert_last(RNode::Orig(comment.id), "tags", a),
        }
    }
}

// ─── MethodBodyRewriter ─────────────────────────────────────────────────────

struct BodyRewriter<'a, 'b> {
    method: Node<'a>,
    target: BindingRef<'a>,
    target_type: BindingRef<'a>,
    target_name: &'b str,
    rw: &'b mut ASTRewrite,
    imports: &'b mut ImportRewrite,
    static_imports: HashSet<String>,
    anonymous: i32,
    /// The method and the target type are declared in the same compilation unit.
    same_cu: bool,
    /// The package declaration of the source unit.
    package_name: Option<String>,
    /// `StubUtility.useThisForFieldAccess(project)`.
    use_this: bool,
}

/// `ASTNodes.getEnclosingType(node)`.
fn enclosing_type_binding(node: Node<'_>) -> Option<BindingRef<'_>> {
    std::iter::once(node).chain(node.ancestors()).find(|a| a.kind().is_abstract_type_declaration() || a.is(NodeKind::AnonymousClassDeclaration)).and_then(|a| a.binding())
}

impl<'a, 'b> BodyRewriter<'a, 'b> {
    /// `visit(ClassInstanceCreation)`: `new Member()` of a non-static member type becomes `target.new Member()`.
    fn visit_class_instance_creation(&mut self, node: Node<'a>) {
        if node.parent().is_some_and(|p| p.is(NodeKind::ClassInstanceCreation)) {
            if let Some(declaration) = node.child("anonymousClassDeclaration") {
                self.visit(declaration);
            }
            return;
        }
        if let Some(ty) = node.child("type").filter(|t| t.is(NodeKind::SimpleType)) {
            if node.child("expression").is_none() {
                let enclosing = enclosing_type_binding(node);
                if let (Some(enclosing), Some(created)) = (enclosing, ty.binding()) {
                    if created.is_member() && !same_key(enclosing, created) && !is_static(created) {
                        self.replace_creation(node, ty);
                    }
                }
            }
        }
        self.visit_children(node);
    }

    /// `target.new Type(arguments) { .. }` with copies of the original parts.
    fn replace_creation(&mut self, node: Node<'a>, ty: Node<'a>) {
        let creation = self.rw.new_node(NodeKind::ClassInstanceCreation);
        let type_copy = self.rw.create_copy_target(ty.id);
        self.rw.put_child(creation, "type", type_copy);
        let expression = self.rw.new_name(self.target_name);
        self.rw.put_child(creation, "expression", expression);
        let arguments: Vec<RNode> = node.list("arguments").iter().map(|a| self.rw.create_copy_target(a.id)).collect();
        self.rw.put_list(creation, "arguments", arguments);
        let type_arguments: Vec<RNode> = node.list("typeArguments").iter().map(|a| self.rw.create_copy_target(a.id)).collect();
        self.rw.put_list(creation, "typeArguments", type_arguments);
        if let Some(anonymous) = node.child("anonymousClassDeclaration") {
            let copy = self.rw.create_copy_target(anonymous.id);
            self.rw.put_child(creation, "anonymousClassDeclaration", copy);
        }
        self.rw.replace(RNode::Orig(node.id), Some(creation));
    }

    /// `visit(SimpleType)`: member types of other types are qualified when both types are in one unit.
    fn visit_simple_type(&mut self, node: Node<'a>) {
        let enclosing = enclosing_type_binding(node);
        let Some(binding) = node.binding() else { return self.visit_children(node) };
        if let Some(enclosing) = enclosing.filter(|e| !same_key(*e, binding) && binding.is_member()) {
            let _ = enclosing;
            let creation = node.parent().filter(|p| p.is(NodeKind::ClassInstanceCreation) && p.child("expression").is_none() && !is_static(binding));
            if let Some(parent) = creation {
                self.replace_creation(parent, node);
            } else if self.same_cu {
                if let Some(package) = &self.package_name {
                    let qualified = binding.type_declaration().unwrap_or(binding).qualified_name().to_owned();
                    if let Some(index) = qualified.rfind('.') {
                        let start = if !package.is_empty() && qualified.starts_with(package.as_str()) { package.len() + 1 } else { 0 };
                        if let (Some(qualifier), Some(name)) = (qualified.get(start..index), node.child("name")) {
                            let qualifier = self.rw.create_string_placeholder(qualifier, NodeKind::QualifiedName);
                            let name_copy = self.rw.create_copy_target(name.id);
                            let qualified_type = self.rw.new_node(NodeKind::NameQualifiedType);
                            self.rw.put_child(qualified_type, "qualifier", qualifier);
                            self.rw.put_child(qualified_type, "name", name_copy);
                            self.rw.replace(RNode::Orig(node.id), Some(qualified_type));
                        }
                    }
                }
            }
        }
        self.visit_children(node);
    }

    fn is_target(&self, b: Option<BindingRef<'_>>) -> bool {
        b.is_some_and(|b| same_key(b, self.target))
    }

    fn is_parameter_name(&self, name: &str) -> bool {
        self.method.list("parameters").iter().any(|p| p.child("name").is_some_and(|n| n.identifier() == name))
    }

    /// `getFieldReference(oldNameNode)`.
    fn field_reference(&mut self, name: Node<'a>) -> RNode {
        let moved = self.rw.create_move_target(name.id);
        if self.is_parameter_name(&name.identifier()) || self.use_this {
            let this = self.rw.new_this_expression();
            return self.rw.new_field_access(this, moved);
        }
        moved
    }

    fn this_for_target(&mut self) -> RNode {
        let this = self.rw.new_this_expression();
        if self.anonymous > 0 {
            let qualifier = self.rw.new_simple_name(self.target_type.name());
            self.rw.put_child(this, "qualifier", qualifier);
        }
        this
    }

    fn visit_children(&mut self, node: Node<'a>) {
        for c in node.children() {
            self.visit(c);
        }
    }

    fn visit(&mut self, node: Node<'a>) {
        match node.kind() {
            NodeKind::AnonymousClassDeclaration => {
                self.anonymous += 1;
                self.visit_children(node);
                self.anonymous = (self.anonymous - 1).max(0);
            }
            NodeKind::ClassInstanceCreation => self.visit_class_instance_creation(node),
            NodeKind::SimpleType => self.visit_simple_type(node),
            NodeKind::FieldAccess => self.visit_field_access(node),
            NodeKind::MethodInvocation => self.visit_method_invocation(node),
            NodeKind::QualifiedName => self.visit_qualified_name(node),
            NodeKind::SimpleName => self.visit_simple_name(node),
            NodeKind::ThisExpression => {
                let name = self.rw.new_simple_name(self.target_name);
                self.rw.replace(RNode::Orig(node.id), Some(name));
            }
            _ => self.visit_children(node),
        }
    }

    fn visit_field_access(&mut self, node: Node<'a>) {
        let expression = node.child("expression");
        let variable = node.binding();
        match expression {
            Some(e) if e.is(NodeKind::ThisExpression) => {
                if self.is_target(variable) {
                    let replacement = self.this_for_target();
                    self.rw.replace(RNode::Orig(node.id), Some(replacement));
                } else {
                    self.visit(e);
                }
            }
            Some(e) if e.is(NodeKind::FieldAccess) => {
                let binding = e.child("name").and_then(|n| n.binding());
                if e.child("expression").is_some_and(|x| x.is(NodeKind::ThisExpression)) && self.is_target(binding) {
                    if let Some(name) = node.child("name") {
                        let reference = self.field_reference(name);
                        self.rw.replace(RNode::Orig(node.id), Some(reference));
                    }
                } else {
                    self.visit_children(node);
                }
            }
            Some(e) => self.visit(e),
            None => self.visit_children(node),
        }
    }

    fn visit_method_invocation(&mut self, node: Node<'a>) {
        let expression = node.child("expression");
        let Some(method) = node.method_binding() else {
            self.visit_children(node);
            return;
        };
        match expression {
            None => {
                if !is_static(method) {
                    let name = self.rw.new_simple_name(self.target_name);
                    self.rw.set(RNode::Orig(node.id), "expression", Some(name));
                } else if !self.static_imports.contains(method.method_declaration().unwrap_or(method).key()) {
                    if let Some(declaring) = method.declaring_class() {
                        let name = self.rw.new_name(&type_qualified_name(declaring));
                        self.rw.set(RNode::Orig(node.id), "expression", Some(name));
                        let mut root = declaring;
                        while root.is_nested() {
                            match root.declaring_class() {
                                Some(d) => root = d,
                                None => break,
                            }
                        }
                        self.imports.add_import_binding(root, &DefaultContext);
                    }
                }
                self.visit_children(node);
            }
            Some(e) => {
                let is_target = match e.kind() {
                    NodeKind::FieldAccess => self.is_target(e.child("name").and_then(|n| n.binding())),
                    NodeKind::SimpleName | NodeKind::QualifiedName => self.is_target(e.binding()),
                    _ => false,
                };
                if is_target {
                    self.rw.remove(RNode::Orig(e.id));
                    for a in node.list("arguments") {
                        self.visit(a);
                    }
                } else {
                    self.visit_children(node);
                }
            }
        }
    }

    fn visit_qualified_name(&mut self, node: Node<'a>) {
        if let Some(type_binding) = node.binding().filter(|b| b.is_type()) {
            if type_binding.is_class() && type_binding.declaring_class().is_some() {
                let text = self.imports.add_import_binding(type_binding, &DefaultContext);
                let replacement = self.rw.new_name(&text);
                self.rw.replace(RNode::Orig(node.id), Some(replacement));
                return;
            }
        }
        let qualifier = node.child("qualifier");
        if self.is_target(qualifier.and_then(|q| q.binding())) {
            if let Some(name) = node.child("name") {
                let reference = self.field_reference(name);
                self.rw.replace(RNode::Orig(node.id), Some(reference));
                return;
            }
        }
        if let Some(q) = qualifier {
            self.visit(q);
        }
    }

    fn visit_simple_name(&mut self, node: Node<'a>) {
        let binding = node.binding();
        if let Some(type_binding) = binding.filter(|b| b.is_type()) {
            let declaration = type_binding.type_declaration().unwrap_or(type_binding);
            let name = self.imports.add_import_binding(declaration, &DefaultContext);
            if name.contains('.') {
                let replacement = self.rw.new_name(&name);
                self.rw.replace(RNode::Orig(node.id), Some(replacement));
                return;
            }
        }
        if self.is_target(binding) {
            let replacement = self.this_for_target();
            self.rw.replace(RNode::Orig(node.id), Some(replacement));
        } else if let Some(variable) = binding.filter(|b| b.is_variable()) {
            let method = self.method.binding();
            let mut target_type = variable.declaring_class();
            if variable.is_field() {
                let enclosing = node.ancestors().find(|a| a.kind().is_abstract_type_declaration() || a.is(NodeKind::AnonymousClassDeclaration)).and_then(|a| a.binding());
                if let Some(enclosing) = enclosing {
                    if field_in_hierarchy(enclosing, &node.identifier()) {
                        target_type = Some(enclosing);
                    }
                }
            }
            if let (Some(method), Some(target_type)) = (method, target_type) {
                let target_type = target_type.type_declaration().unwrap_or(target_type);
                if method.declaring_class().is_some_and(|d| is_super_type(target_type, d)) {
                    if is_static(variable) {
                        let name = self.imports.add_import_binding(target_type, &DefaultContext);
                        let qualified = self.rw.new_name(&format!("{name}.{}", node.identifier()));
                        self.rw.replace(RNode::Orig(node.id), Some(qualified));
                    } else {
                        let expression = self.rw.new_simple_name(self.target_name);
                        let name = self.rw.new_simple_name(&node.identifier());
                        let access = self.rw.new_field_access(expression, name);
                        self.rw.replace(RNode::Orig(node.id), Some(access));
                    }
                } else if !node.parent().is_some_and(|p| p.is(NodeKind::QualifiedName)) && is_static(variable) && !self.static_imports.contains(variable.variable_declaration().unwrap_or(variable).key()) && !node.parent().is_some_and(|p| p.is(NodeKind::SwitchCase)) {
                    let name = self.imports.add_import_binding(target_type, &DefaultContext);
                    let qualified = self.rw.new_name(&format!("{name}.{}", node.identifier()));
                    self.rw.replace(RNode::Orig(node.id), Some(qualified));
                }
            }
        }
    }
}

/// `Bindings.findFieldInHierarchy(type, name) != null`.
fn field_in_hierarchy(t: BindingRef<'_>, name: &str) -> bool {
    fn visit(t: BindingRef<'_>, name: &str, seen: &mut HashSet<String>) -> bool {
        let t = t.type_declaration().unwrap_or(t);
        if !seen.insert(t.key().to_owned()) {
            return false;
        }
        if t.declared_fields().unwrap_or_default().iter().any(|f| f.name() == name) {
            return true;
        }
        if let Some(s) = t.superclass() {
            if visit(s, name, seen) {
                return true;
            }
        }
        t.interfaces().into_iter().any(|i| visit(i, name, seen))
    }
    visit(t, name, &mut HashSet::new())
}

// ─── createInlinedMethodInvocation ──────────────────────────────────────────

struct Inliner<'a, 'b> {
    method: Node<'a>,
    target: BindingRef<'a>,
    needs_target: bool,
    method_name: &'b str,
    /// The getter that replaces the access to a non-public target field.
    getter: Option<String>,
}

impl Inliner<'_, '_> {
    fn message(&self, key: &str) -> String {
        crate::correction::messages::format(msg(key), &[&self.method.binding().map(method_label).unwrap_or_default()])
    }

    /// `createInlinedMethodInvocation`: `false` when the call site cannot be inlined (the status
    /// gets an error and the invocation stays as it is).
    fn inline(&self, unit: &mut Unit, invocation: Node<'_>, status: &mut Status) -> bool {
        let arguments_prop = "arguments";
        let rw = &mut unit.cu.rewrite;
        if invocation.is(NodeKind::SuperMethodInvocation) {
            let new_invocation = rw.new_node(NodeKind::MethodInvocation);
            let name = rw.new_simple_name(self.method_name);
            rw.put_child(new_invocation, "name", name);
            let mut arguments: Vec<RNode> = Vec::new();
            if self.target.is_field() {
                let field = rw.new_simple_name(self.target.name());
                rw.put_child(new_invocation, "expression", field);
                if self.needs_target {
                    arguments.push(rw.new_this_expression());
                }
                for a in invocation.list(arguments_prop) {
                    arguments.push(rw.create_copy_target(a.id));
                }
            } else {
                let parameters = self.method.list("parameters");
                for (i, arg) in invocation.list(arguments_prop).iter().enumerate() {
                    if parameters.get(i).and_then(|p| p.binding()).is_some_and(|b| same_key(b, self.target)) {
                        if arg.is(NodeKind::NullLiteral) {
                            status.add_error(self.message("MoveInstanceMethodProcessor_no_null_argument"));
                            return false;
                        }
                        if !arg.is(NodeKind::ThisExpression) {
                            let copy = rw.create_copy_target(arg.id);
                            rw.put_child(new_invocation, "expression", copy);
                        }
                        if self.needs_target {
                            arguments.push(rw.new_this_expression());
                        }
                    } else {
                        arguments.push(rw.create_copy_target(arg.id));
                    }
                }
            }
            rw.put_list(new_invocation, "arguments", arguments);
            rw.replace(RNode::Orig(invocation.id), Some(new_invocation));
            return true;
        }
        let expression = invocation.child("expression");
        if self.target.is_field() {
            let mut access_is_field = false;
            if let Some(e) = expression {
                // createInlinedTargetExpression: `expression.target`, or `expression.getTarget()`
                if status.has_error() {
                    return false;
                }
                let copy = rw.create_copy_target(e.id);
                let access = match &self.getter {
                    Some(getter) => rw.new_method_invocation(Some(copy), getter, Vec::new()),
                    None => {
                        access_is_field = true;
                        let name = rw.new_simple_name(self.target.name());
                        rw.new_field_access(copy, name)
                    }
                };
                rw.set(RNode::Orig(invocation.id), "expression", Some(access));
            } else {
                let name = rw.new_simple_name(self.target.name());
                rw.set(RNode::Orig(invocation.id), "expression", Some(name));
            }
            if self.needs_target {
                match expression {
                    Some(e) if access_is_field => {
                        let copy = rw.create_copy_target(e.id);
                        rw.list_insert_first(RNode::Orig(invocation.id), arguments_prop, copy);
                    }
                    _ => {
                        let this = rw.new_this_expression();
                        rw.list_insert_first(RNode::Orig(invocation.id), arguments_prop, this);
                    }
                }
            }
        } else {
            let parameters = self.method.list("parameters");
            let bindings: Vec<BindingRef<'_>> = parameters.iter().filter_map(|p| p.binding()).collect();
            if !bindings.is_empty() {
                let index = bindings.iter().position(|b| same_key(*b, self.target)).unwrap_or(bindings.len());
                let arguments = invocation.list(arguments_prop);
                if index < bindings.len() && arguments.len() > index {
                    let argument = arguments[index];
                    if argument.is(NodeKind::NullLiteral) || argument.is(NodeKind::LambdaExpression) {
                        let key = if argument.is(NodeKind::NullLiteral) { "MoveInstanceMethodProcessor_no_null_argument" } else { "MoveInstanceMethodProcessor_no_lambdas" };
                        status.add_error(self.message(key));
                        return false;
                    }
                    if argument.is(NodeKind::ThisExpression) {
                        if let Some(e) = expression {
                            rw.remove(RNode::Orig(e.id));
                        }
                    } else {
                        let copy = rw.create_copy_target(argument.id);
                        rw.set(RNode::Orig(invocation.id), "expression", Some(copy));
                    }
                    if self.needs_target {
                        if let Some(e) = expression {
                            let copy = rw.create_copy_target(e.id);
                            rw.list_replace(RNode::Orig(invocation.id), arguments_prop, RNode::Orig(argument.id), copy);
                        } else {
                            let this = rw.new_this_expression();
                            let member = invocation.ancestors().find(|a| a.kind().is_abstract_type_declaration());
                            if let Some(member) = member {
                                let resolved = member.binding();
                                let anonymous = invocation.ancestors().any(|a| a.is(NodeKind::AnonymousClassDeclaration));
                                if anonymous || resolved.is_some_and(|r| r.is_member()) {
                                    if let Some(declaring) = self.method.binding().and_then(|m| m.declaring_class()) {
                                        let qualifier = rw.new_simple_name(declaring.name());
                                        rw.put_child(this, "qualifier", qualifier);
                                    }
                                }
                            }
                            rw.list_replace(RNode::Orig(invocation.id), arguments_prop, RNode::Orig(argument.id), this);
                        }
                    } else {
                        rw.list_remove(RNode::Orig(invocation.id), arguments_prop, RNode::Orig(argument.id));
                    }
                }
            }
        }
        // (`rewrite.set(invocation, NAME_PROPERTY, newSimpleName(fMethodName))`: the name is unchanged.)
        true
    }
}
