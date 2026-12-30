//! Port of `org.eclipse.jdt.internal.corext.refactoring.structure.MoveStaticMembersProcessor`
//! (`moveStaticMember` and `moveTypeToClass` of `MoveHandler`), with
//! `MoveStaticMemberAnalyzer`, `ReferenceAnalyzer` and `MovedMemberAnalyzer`.
//!
//! Members moved into an interface lose their access modifiers (and `final`, `abstract`,
//! `static` for fields and types); members moved out of an interface get `public static`
//! (`final` for fields). The visibility adjustments (`MemberVisibilityAdjustor`) of members
//! other than the moved ones only reach the units that reference the moved members, exactly as
//! in jdt.ui: its adjustor of the first pass writes into rewrites that are thrown away.
//!
//! Not ported: delegates (`setDelegateUpdating`) -- `MoveHandler` never enables them, the
//! processor default is `false` -- and the warnings of the final conditions (they do not change
//! the computed edits).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use tower_lsp::lsp_types::Url;

use super::extract_temp::{import_context, is_declaration, CuRewrite};
use super::move_handler::{cu_ops, has_binary_references, selected_node, MoveResult, Moved, Selection};
use super::move_visibility::{Adjustments, Referencing};
use super::{msg, Status};
use crate::correction::edit::Env;
use crate::correction::modifier_corrections::set_modifiers;
use crate::correction::CuChange;
use crate::rewrite::text_edit::EditKind;
use crate::rewrite::{indent, ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

const NO_MEMBERS: &str = "Failed to move static member because no members are selected or no destination is specified.";

// ─── Entry points ───────────────────────────────────────────────────────────

/// `JdtFlags.isStatic(BodyDeclaration)`.
pub(crate) fn is_static_declaration(node: Node<'_>) -> bool {
    let parent = node.parent();
    let parent_binding = parent.and_then(|p| p.binding());
    let in_interface = parent_binding.is_some_and(|b| b.is_interface() || b.is_annotation());
    // isNestedInterfaceOrAnnotation
    if node.kind().is_abstract_type_declaration() && node.parent().is_some_and(|p| p.kind().is_abstract_type_declaration()) {
        if let Some(b) = node.binding() {
            if b.is_interface() || b.is_annotation() {
                return true;
            }
        }
    }
    if !matches!(node.kind(), NodeKind::MethodDeclaration | NodeKind::AnnotationTypeMemberDeclaration) && in_interface {
        return true;
    }
    if node.is(NodeKind::EnumConstantDeclaration) {
        return true;
    }
    if node.is(NodeKind::EnumDeclaration) && parent.is_some_and(|p| p.kind().is_abstract_type_declaration()) {
        return true;
    }
    node.modifiers() & modifier::STATIC != 0
}

/// `getSelectedMemberDeclaration(unit, params)`.
fn selected_member_declaration<'a>(sel: &'a Selection, ctx: &'a crate::correction::Context) -> Option<Node<'a>> {
    let _ = sel;
    let mut node = selected_node(ctx)?;
    while !node.kind().is_body_declaration() {
        node = node.parent()?;
    }
    let supported = matches!(node.kind(), NodeKind::MethodDeclaration | NodeKind::FieldDeclaration) || node.kind().is_abstract_type_declaration();
    (supported && is_static_declaration(node)).then_some(node)
}

pub async fn move_static_member(env: &Env<'_>, sel: &Selection, destination: Option<&str>) -> MoveResult {
    let ctx = sel.context();
    let declaration = selected_member_declaration(sel, &ctx);
    let Some(declaration) = declaration else { return Err(NO_MEMBERS.to_owned()) };
    let Some(destination) = destination else { return Err(NO_MEMBERS.to_owned()) };
    let id = declaration.id;
    run(env, sel.ast.clone(), vec![id], destination).await
}

/// `RefactoringAvailabilityTesterCore.isMoveStaticAvailable(type)`.
fn move_static_available(type_declaration: Node<'_>) -> bool {
    let Some(declaring) = type_declaration.parent().filter(|p| p.kind().is_abstract_type_declaration()) else { return false };
    let _ = declaring;
    is_static_declaration(type_declaration)
}

pub async fn move_type_to_class(env: &Env<'_>, sel: &Selection, destination: &str) -> MoveResult {
    let ctx = sel.context();
    let mut node = selected_node(&ctx);
    while let Some(n) = node {
        if n.kind().is_abstract_type_declaration() {
            break;
        }
        node = n.parent();
    }
    let Some(type_declaration) = node else { return Err("Failed to move type to another class because no type is selected.".to_owned()) };
    if !move_static_available(type_declaration) {
        return Err("Moving non-static type to another class is not supported.".to_owned());
    }
    let id = type_declaration.id;
    run(env, sel.ast.clone(), vec![id], destination).await
}

// ─── The processor ──────────────────────────────────────────────────────────

/// `Bindings.equalDeclarations` key of a method, variable or type binding.
fn declaration_key(b: BindingRef<'_>) -> String {
    let decl = if b.is_method() {
        b.method_declaration()
    } else if b.is_variable() {
        b.variable_declaration()
    } else {
        b.type_declaration()
    };
    decl.unwrap_or(b).key().to_owned()
}

/// The names of the members to move, per declaration.
fn member_bindings<'a>(declaration: Node<'a>) -> Vec<BindingRef<'a>> {
    match declaration.kind() {
        NodeKind::FieldDeclaration => declaration.list("fragments").iter().filter_map(|f| f.binding()).collect(),
        _ => declaration.binding().into_iter().collect(),
    }
}

/// The enclosing type declaration of a declaration.
fn declaring_type<'a>(declaration: Node<'a>) -> Option<Node<'a>> {
    declaration.parent().filter(|p| p.kind().is_abstract_type_declaration() || p.is(NodeKind::AnonymousClassDeclaration))
}

struct TypeInfo {
    key: String,
    qualified_name: String,
}

impl TypeInfo {
    fn of(b: BindingRef<'_>) -> TypeInfo {
        let decl = b.type_declaration().unwrap_or(b);
        TypeInfo { key: decl.key().to_owned(), qualified_name: decl.qualified_name().to_owned() }
    }
}

/// The rewrites of the touched compilation units.
struct Units {
    map: BTreeMap<String, Unit>,
}

struct Unit {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    cu: CuRewrite,
}

impl Units {
    async fn get(&mut self, env: &Env<'_>, ast: &Arc<Ast>) -> &mut Unit {
        if !self.map.contains_key(&ast.uri) {
            let options = env.options(&ast.uri).await;
            let cu = CuRewrite::new(ast, &options);
            self.map.insert(ast.uri.clone(), Unit { ast: ast.clone(), options, cu });
        }
        self.map.get_mut(&ast.uri).expect("inserted")
    }
}

/// `type_binding` of the declaration node named `name` in `ast`.
fn find_type_declaration<'a>(ast: &'a Ast, qualified_name: &str) -> Option<Node<'a>> {
    ast.all_nodes().find(|n| n.kind().is_abstract_type_declaration() && n.binding().is_some_and(|b| b.qualified_name() == qualified_name))
}

/// `IJavaProject.findType(name)` (then `findType(package, name)`) for source types.
pub(crate) async fn find_type(env: &Env<'_>, ast: &Arc<Ast>, name: &str) -> Option<(Arc<Ast>, NodeId)> {
    let package = ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
    let mut candidates = vec![name.to_owned()];
    if !package.is_empty() {
        candidates.push(format!("{package}.{name}"));
    }
    let url = Url::parse(&ast.uri).ok()?;
    let ctx = env.dispatcher.context_for(Some(&url)).await;
    for candidate in candidates {
        if let Some(node) = find_type_declaration(ast, &candidate) {
            return Some((ast.clone(), node.id));
        }
        // The top-level type is `candidate` or one of its prefixes.
        let mut top = candidate.as_str();
        loop {
            let path = top.replace('.', "/");
            let suffix = format!("/{path}.java");
            let uris: Vec<&String> = ctx.files.keys().filter(|u| u.ends_with(&suffix) || (!top.contains('.') && u.ends_with(&suffix))).collect();
            for uri in uris {
                let Ok(url) = Url::parse(uri) else { continue };
                let Ok(other) = crate::semantic_ast::fetch(env.dispatcher, &url).await else { continue };
                if let Some(node) = find_type_declaration(&other, &candidate) {
                    let id = node.id;
                    return Some((other, id));
                }
            }
            match top.rfind('.') {
                Some(i) => top = &top[..i],
                None => break,
            }
        }
    }
    None
}

fn fatal(status: Status) -> String {
    format!("Failed to move static member. Reason:\n{}", super::confirmation::messages(&status, true))
}

/// The non-fatal problems of `MoveStaticMembersProcessor.checkFinalConditions`.
fn final_conditions(members: &[Node<'_>], source: BindingRef<'_>, target: Node<'_>, target_binding: BindingRef<'_>) -> Status {
    let format = crate::correction::messages::format;
    let mut status = Status::ok();
    // checkMoveToInterface
    let is_interface = |b: BindingRef<'_>| b.is_interface() || b.is_annotation();
    if is_interface(target_binding) && !is_interface(source) {
        for member in members.iter().filter(|m| m.is(NodeKind::FieldDeclaration)) {
            let initialized = member.list("fragments").iter().all(|f| f.child("initializer").is_some());
            if member.modifiers() & modifier::FINAL == 0 || !initialized {
                status.add_error(msg("MoveMembersRefactoring_only_public_static_18"));
            }
        }
    }
    if declaring_type(target).is_some() && !is_static_declaration(target) {
        status.add_error(msg("MoveMembersRefactoring_static_declaration"));
    }
    // MemberCheckUtil.checkMembersInDestinationType
    let qualified = target_binding.qualified_name();
    for member in members {
        for binding in member_bindings(*member) {
            let name = binding.name();
            if member.is(NodeKind::MethodDeclaration) {
                let methods: Vec<BindingRef<'_>> = target_binding.declared_methods().unwrap_or_default().into_iter().filter(|m| m.name() == name && !m.is_constructor()).collect();
                if methods.iter().any(|m| super::make_static::is_similar(*m, binding)) {
                    status.add_error(format(msg("MemberCheckUtil_signature_exists"), &[name, qualified]));
                } else if methods.iter().any(|m| m.parameter_types().len() == binding.parameter_types().len()) {
                    status.add_warning(format(msg("MemberCheckUtil_same_param_count"), &[name, qualified]));
                }
            } else if member.is(NodeKind::FieldDeclaration) {
                if target_binding.declared_fields().unwrap_or_default().iter().any(|f| f.name() == name) {
                    status.add_error(format(msg("MemberCheckUtil_field_exists"), &[name, qualified]));
                }
            } else {
                type_conflicts(&mut status, *member, binding, target, target_binding);
            }
        }
    }
    // checkNativeMovedMethods
    for member in members.iter().filter(|m| m.is(NodeKind::MethodDeclaration) && m.modifiers() & modifier::NATIVE != 0) {
        if let Some(method) = member.binding() {
            let parameters: Vec<&str> = method.parameter_types().iter().map(|p| p.name()).collect();
            status.add_warning(format(msg("MoveMembersRefactoring_native"), &[&format!("{}({})", method.name(), parameters.join(", "))]));
        }
    }
    status.merge(member_override(members, source, target, target_binding));
    status
}

/// `MemberCheckUtil.checkTypeInType(destinationType, result, type)`.
fn type_conflicts(status: &mut Status, member: Node<'_>, binding: BindingRef<'_>, target: Node<'_>, target_binding: BindingRef<'_>) {
    let format = crate::correction::messages::format;
    let type_name = |n: Node<'_>| n.child("name").map(|n| n.identifier()).unwrap_or_default();
    let name = binding.name();
    let nested = target.list("bodyDeclarations").iter().any(|d| d.kind().is_abstract_type_declaration() && type_name(*d) == name);
    if nested {
        status.add_error(format(msg("MemberCheckUtil_type_name_conflict0"), &[name, target_binding.qualified_name()]));
        return;
    }
    let enclosing: Vec<String> = target.ancestors().filter(|a| a.kind().is_abstract_type_declaration()).map(type_name).collect();
    let target_name = type_name(target);
    if target_name == name {
        status.add_error(format(msg("MemberCheckUtil_type_name_conflict1"), &[binding.qualified_name()]));
    }
    if enclosing.iter().any(|e| e == name) {
        status.add_error(format(msg("MemberCheckUtil_type_name_conflict2"), &[binding.qualified_name()]));
    }
    fn member_types<'a>(n: Node<'a>, out: &mut Vec<Node<'a>>) {
        let types: Vec<Node<'a>> = n.list("bodyDeclarations").into_iter().filter(|d| d.kind().is_abstract_type_declaration()).collect();
        out.extend(types.iter().copied());
        types.into_iter().for_each(|t| member_types(t, out));
    }
    let mut enclosed = Vec::new();
    member_types(member, &mut enclosed);
    for inner in enclosed.into_iter().filter_map(|n| n.binding()) {
        if inner.name() == target_name {
            status.add_error(format(msg("MemberCheckUtil_type_name_conflict3"), &[inner.qualified_name(), binding.qualified_name()]));
        }
        if enclosing.iter().any(|e| e == inner.name()) {
            status.add_error(format(msg("MemberCheckUtil_type_name_conflict4"), &[inner.qualified_name(), binding.qualified_name()]));
        }
    }
}

/// `checkMemberOverride()`: a name in the destination that refers to an inherited or outer member
/// would refer to the moved one.
fn member_override(members: &[Node<'_>], source: BindingRef<'_>, target: Node<'_>, target_binding: BindingRef<'_>) -> Option<Status> {
    let moved: Vec<BindingRef<'_>> = members.iter().filter(|m| !m.kind().is_abstract_type_declaration()).flat_map(|m| member_bindings(*m)).collect();
    for name in target.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
        let parent = name.parent();
        let qualified = name.location_is("name") && parent.is_some_and(|p| matches!(p.kind(), NodeKind::QualifiedName | NodeKind::FieldAccess | NodeKind::SuperFieldAccess));
        if qualified {
            continue;
        }
        let Some(binding) = name.binding().filter(|b| b.is_method() || b.is_field()) else { continue };
        let Some(declaring) = binding.declaring_class() else { continue };
        if declaring.qualified_name() == source.qualified_name() || declaring.qualified_name() == target_binding.qualified_name() {
            continue;
        }
        let overridden = moved.iter().any(|m| {
            m.is_method() == binding.is_method() && m.name() == binding.name() && (!binding.is_method() || super::make_static::is_similar(*m, binding))
        });
        if overridden {
            return Some(Status::error(crate::correction::messages::format(msg("MoveMembersRefactoring_override_ref"), &[target_binding.name(), binding.name(), declaring.name()])));
        }
    }
    None
}

async fn run(env: &Env<'_>, ast: Arc<Ast>, declaration_ids: Vec<NodeId>, destination: &str) -> MoveResult {
    let mut decls: Vec<Node<'_>> = declaration_ids.iter().map(|id| ast.node(*id)).collect();
    // getASTMembers: sort by position, one fragment per field declaration
    decls.sort_by_key(|d| d.start());
    let first = decls[0];
    let Some(declaring) = declaring_type(first) else { return Err(NO_MEMBERS.to_owned()) };
    let Some(source_binding) = declaring.binding() else {
        let status = Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_compile_errors"), &[&file_name(&ast)]));
        return Err(fatal(status));
    };
    if source_binding.qualified_name() == "java.lang.Object" {
        return Err(fatal(Status::fatal(msg("MoveMembersRefactoring_Object"))));
    }
    let mut keys: Vec<String> = Vec::new();
    for d in &decls {
        let bindings = member_bindings(*d);
        if bindings.is_empty() {
            return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_compile_errors"), &[&file_name(&ast)]))));
        }
        if d.is(NodeKind::FieldDeclaration) && d.list("fragments").len() != 1 {
            return Err(fatal(Status::fatal(msg("MoveMembersRefactoring_multi_var_fields"))));
        }
        keys.extend(bindings.iter().map(|b| declaration_key(*b)));
    }
    let source = TypeInfo::of(source_binding);

    // Destination type
    let Some((target_ast, target_id)) = find_type(env, &ast, destination).await else {
        return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_not_found"), &[destination]))));
    };
    let target_node = target_ast.node(target_id);
    let Some(target_binding) = target_node.binding() else {
        return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_compile_errors"), &[&file_name(&target_ast)]))));
    };
    let target = TypeInfo::of(target_binding);
    if target.key == source.key {
        return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_same"), &[&target.qualified_name]))));
    }
    for d in &decls {
        if d.kind().is_abstract_type_declaration() {
            if let Some(b) = d.binding() {
                let moved = TypeInfo::of(b);
                let inside = target_ast.uri == ast.uri && d.is_ancestor_or_self_of(target_node);
                if moved.key == target.key || inside {
                    return Err(fatal(Status::fatal(crate::correction::messages::format(msg("MoveMembersRefactoring_inside"), &[&moved.qualified_name, &target.qualified_name]))));
                }
            }
        }
    }

    let mut status = final_conditions(&decls, source_binding, target_node, target_binding);

    let mut units = Units { map: BTreeMap::new() };
    units.get(env, &ast).await;
    units.get(env, &target_ast).await;

    // ── References to the members (all occurrences) ──
    let mut member_locations: Vec<Vec<tower_lsp::lsp_types::Location>> = Vec::new();
    for d in &decls {
        let mut locations = Vec::new();
        let mut binary = false;
        for name in member_name_nodes(*d) {
            let Ok(uri) = Url::parse(&ast.uri) else { continue };
            if let Some(found) = crate::features::navigation::references(env.dispatcher, &uri, ast.position(name.start()), true).await {
                locations.extend(found);
            }
            if let Some(declared) = name.binding().filter(|_| !binary) {
                binary = has_binary_references(env, &uri, declared).await;
            }
        }
        if binary {
            status.add_error(msg("ReferencesInBinaryContext_binaryRefsNotUpdated"));
        }
        member_locations.push(locations);
    }

    // ── Visibility adjustments (MemberVisibilityAdjustor) ──
    let mut adjustments = Adjustments::default();
    {
        let referencing = Referencing::Type { binding: target_binding, uri: target_ast.uri.clone() };
        for (i, d) in decls.iter().enumerate() {
            // incoming: references from outside the moved member
            let outside = member_locations[i].iter().any(|l| {
                l.uri.as_str() != ast.uri
                    || ast.offset_of(l.range.start).is_none_or(|o| o < d.extended_start() || o > d.end())
            });
            if outside {
                for b in member_bindings(*d) {
                    adjustments.adjust_incoming(env, &ast, &referencing, b).await;
                }
            }
            // outgoing: members referenced from the moved member
            let key = member_bindings(*d).first().map(|b| declaration_key(*b)).unwrap_or_default();
            adjustments.adjust_outgoing(env, &ast, &referencing, *d, &key).await;
        }
    }
    // The incoming adjustments of the moved members themselves go into the extraction rewrite.
    for adjustment in adjustments.items.iter().filter(|a| a.ast.uri == ast.uri && keys.contains(&a.key)) {
        let unit = units.map.get_mut(&ast.uri).expect("source");
        adjustment.rewrite(&mut unit.cu.rewrite);
    }

    // ── getUpdatedMemberSource ──
    let mut needs_source_import = false;
    let is_source_not_target = ast.uri != target_ast.uri;
    let mut type_refs: Vec<String> = Vec::new();
    let exclude: HashSet<String> = keys.iter().cloned().collect();
    for d in &decls {
        if is_source_not_target {
            type_refs.extend(type_references(*d));
        }
        {
            let unit = units.map.get_mut(&ast.uri).expect("source");
            let mut analyzer = Analyzer::new(Mode::Moved, &keys, &source, &target, &ast, &unit.options);
            analyzer.visit(*d, &mut unit.cu);
            needs_source_import |= analyzer.needs_import;
        }
        add_imports(&mut units, &ast, &target_ast, target_id, *d, &exclude);
        {
            // Moving out of / into an interface changes the implicit modifiers.
            let source_is_interface = source_binding.is_interface() || source_binding.is_annotation();
            let target_is_interface = target_binding.is_interface() || target_binding.is_annotation();
            let rw = &mut units.map.get_mut(&ast.uri).expect("source").cu.rewrite;
            if source_is_interface && !target_is_interface {
                let (flags, add) = match d.kind() {
                    NodeKind::FieldDeclaration => (modifier::PUBLIC | modifier::STATIC | modifier::FINAL, false),
                    NodeKind::MethodDeclaration => (modifier::PUBLIC | modifier::STATIC, true),
                    kind if kind.is_abstract_type_declaration() => (modifier::PUBLIC | modifier::STATIC, true),
                    _ => (0, false),
                };
                if flags != 0 && d.modifiers() & flags != flags {
                    let modifiers = if add { d.modifiers() | flags } else { flags };
                    set_modifiers(rw, RNode::Orig(d.id), modifiers, !modifiers);
                }
            }
            if target_is_interface {
                // JdtFlags.clearAccessModifiers, then ABSTRACT | FINAL (and STATIC unless a method)
                let mut modifiers = d.modifiers() & !(modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE);
                modifiers &= !(modifier::ABSTRACT | modifier::FINAL);
                if !d.is(NodeKind::MethodDeclaration) {
                    modifiers &= !modifier::STATIC;
                }
                set_modifiers(rw, RNode::Orig(d.id), modifiers, !modifiers);
            }
        }
        if let NodeKind::MethodDeclaration = d.kind() {
            qualify_conflicting_types(&mut units, &ast, &target_ast, *d);
        }
        units.map.get_mut(&ast.uri).expect("source").cu.rewrite.track(d.id);
    }
    if needs_source_import && is_source_not_target {
        let unit = units.map.get_mut(&target_ast.uri).expect("target");
        let context = import_context(&target_ast, target_ast.node(target_id), &unit.options);
        unit.cu.imports.add_import(&source.qualified_name, &context);
    }
    if is_source_not_target {
        let unit = units.map.get_mut(&target_ast.uri).expect("target");
        let context = import_context(&target_ast, target_ast.node(target_id), &unit.options);
        for t in type_refs {
            unit.cu.imports.add_import(&t, &context);
        }
    }
    // Extract the updated members.
    let sources: Vec<String> = {
        let unit = units.map.get(&ast.uri).expect("source");
        let tree = crate::rewrite::formatter::rewrite_with_bridge(&unit.cu.rewrite, &unit.options, env.dispatcher).await.map_err(|e| e.to_string())?;
        let (tab, width) = (indent::tab_width(&unit.options), indent::indent_width(&unit.options));
        let mut out = Vec::new();
        for d in &decls {
            let (start, length) = unit.cu.rewrite.extended_range(d.id);
            let marker = tree
                .edits
                .iter()
                .position(|e| matches!(e.kind, EditKind::RangeMarker) && e.offset == start as i32 && e.length == length as i32)
                .ok_or_else(|| "Failed to move static member because the moved member could not be tracked.".to_owned())?;
            let text = indent::from_u16(&tree.rendered(marker, &ast.source));
            out.push(trim_indentation(&text, tab, width));
        }
        out
    };
    // fSource.clearASTRewrite()
    {
        let unit = units.map.get_mut(&ast.uri).expect("source");
        unit.cu.rewrite = ASTRewrite::new(ast.clone());
    }

    // ── The references in the affected units, with the visibility adjustments of their members ──
    // (`adjustor.rewriteVisibility(unit)` only reaches the units that reference the moved members;
    // the outgoing adjustments of the first pass go to a rewrite that is thrown away.)
    let mut affected: BTreeMap<String, Arc<Ast>> = BTreeMap::new();
    affected.insert(ast.uri.clone(), ast.clone());
    for locations in &member_locations {
        for location in locations {
            let key = location.uri.to_string();
            if affected.contains_key(&key) {
                continue;
            }
            if key == ast.uri {
                affected.insert(key, ast.clone());
            } else if key == target_ast.uri {
                affected.insert(key, target_ast.clone());
            } else if let Ok(a) = crate::semantic_ast::fetch(env.dispatcher, &location.uri).await {
                affected.insert(key, a);
            }
        }
    }
    let mut other_units: Vec<String> = Vec::new();
    for (uri, unit_ast) in &affected {
        let unit = units.get(env, unit_ast).await;
        for adjustment in adjustments.items.iter().filter(|a| a.ast.uri == *uri && !keys.contains(&a.key)) {
            adjustment.rewrite(&mut unit.cu.rewrite);
        }
        let mut analyzer = Analyzer::new(Mode::Reference, &keys, &source, &target, unit_ast, &unit.options);
        analyzer.visit(unit_ast.root(), &mut unit.cu);
        if *uri != ast.uri && *uri != target_ast.uri {
            other_units.push(uri.clone());
        }
    }

    // ── moveMembers ──
    {
        let unit = units.map.get_mut(&ast.uri).expect("source");
        for d in &decls {
            unit.cu.rewrite.remove(RNode::Orig(d.id));
            if is_source_not_target {
                unit.cu.remover.register_removed_node(d.id);
            }
        }
    }
    {
        let unit = units.map.get_mut(&target_ast.uri).expect("target");
        let destination_node = target_ast.node(target_id);
        let property = "bodyDeclarations";
        for (i, d) in decls.iter().enumerate() {
            let kind = d.kind();
            let node = unit.cu.rewrite.create_string_placeholder(&sources[i], kind);
            let container = destination_node.list(property);
            let index = insertion_index(kind, &container);
            unit.cu.rewrite.list_insert_at(RNode::Orig(destination_node.id), property, node, index as i32);
        }
    }

    // ── The change: other units, source, target ──
    let mut changes: Vec<CuChange> = Vec::new();
    let mut taken: HashMap<String, Unit> = units.map.into_iter().collect();
    let mut remaining: Vec<String> = taken.keys().filter(|u| **u != ast.uri && **u != target_ast.uri && !other_units.contains(u)).cloned().collect();
    remaining.sort();
    other_units.extend(remaining);
    for uri in other_units {
        if let Some(unit) = taken.remove(&uri) {
            changes.push(unit.cu.into_change());
        }
    }
    if let Some(unit) = taken.remove(&ast.uri) {
        changes.push(unit.cu.into_change());
    }
    if is_source_not_target {
        if let Some(unit) = taken.remove(&target_ast.uri) {
            changes.push(unit.cu.into_change());
        }
    }
    Ok(Moved { ops: cu_ops(env, changes).await?, status })
}

fn file_name(ast: &Ast) -> String {
    ast.uri.rsplit('/').next().unwrap_or("").to_owned()
}

/// The name nodes whose references are searched.
fn member_name_nodes<'a>(declaration: Node<'a>) -> Vec<Node<'a>> {
    match declaration.kind() {
        NodeKind::FieldDeclaration => declaration.list("fragments").iter().filter_map(|f| f.child("name")).collect(),
        _ => declaration.child("name").into_iter().collect(),
    }
}

/// `TypeReferenceFinder.perform(declaration)`: the type bindings referenced by simple names
/// (except the types the declaration defines), as qualified names.
fn type_references(declaration: Node<'_>) -> Vec<String> {
    let mut defined: HashSet<String> = HashSet::new();
    let mut result = Vec::new();
    for n in declaration.descendants() {
        if matches!(n.kind(), NodeKind::TypeDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::EnumDeclaration) {
            if let Some(b) = n.binding() {
                defined.insert(b.key().to_owned());
            }
        }
        if n.is(NodeKind::SimpleName) {
            if let Some(b) = n.binding().filter(|b| b.is_type()) {
                if !defined.contains(b.key()) {
                    result.push(b.qualified_name().to_owned());
                }
            }
        }
    }
    result
}

/// `ImportRewriteUtil.addImports(fTarget, context, declaration, .., exclude, false)`.
fn add_imports(units: &mut Units, source: &Arc<Ast>, target_ast: &Arc<Ast>, target_id: NodeId, declaration: Node<'_>, exclude: &HashSet<String>) {
    let (types, statics) = crate::features::organize_imports::operation::import_references(declaration);
    let unit = units.map.get_mut(&target_ast.uri).expect("target");
    let context = import_context(target_ast, target_ast.node(target_id), &unit.options);
    let _ = source;
    for name in types {
        let Some(binding) = name.binding().filter(|b| b.is_type()) else { continue };
        if exclude.contains(&declaration_key(binding)) {
            continue;
        }
        unit.cu.imports.add_import_binding(binding, &context);
        unit.cu.remover.register_added_import(name.identifier().as_str());
    }
    for name in statics {
        let Some(binding) = name.binding() else { continue };
        let Some(declaring) = binding.declaring_class() else { continue };
        if exclude.contains(&declaration_key(binding)) {
            continue;
        }
        if binding.is_variable() {
            unit.cu.imports.add_static_import(declaring.qualified_name(), binding.name(), true, &context);
            unit.cu.remover.register_added_static_import(declaring.qualified_name(), binding.name(), true);
        } else if binding.is_method() {
            unit.cu.imports.add_static_import(declaring.qualified_name(), binding.name(), false, &context);
            unit.cu.remover.register_added_static_import(declaring.qualified_name(), binding.name(), false);
        }
    }
}

/// `MethodTypeVisitor`: qualifies the types the target imports under the same simple name.
fn qualify_conflicting_types(units: &mut Units, source: &Arc<Ast>, target_ast: &Arc<Ast>, method: Node<'_>) {
    let imported = |ast: &Ast| -> HashSet<String> {
        ast.root().list("imports").iter().filter(|i| !i.flag("static") || true).filter_map(|i| i.child("name")).map(|n| n.identifier()).collect()
    };
    let source_imports = imported(source);
    let names: HashSet<String> = imported(target_ast)
        .into_iter()
        .filter(|n| !source_imports.contains(n))
        .map(|n| n.rsplit('.').next().unwrap_or(&n).to_owned())
        .collect();
    if names.is_empty() {
        return;
    }
    let unit = units.map.get_mut(&source.uri).expect("source");
    for n in method.descendants() {
        if n.is(NodeKind::SimpleName) && names.contains(&n.identifier()) && n.location_is("name") {
            let Some(parent) = n.parent().filter(|p| p.is(NodeKind::SimpleType)) else { continue };
            let Some(binding) = n.type_binding().or_else(|| n.binding()).filter(|b| !b.is_local()) else { continue };
            let rw = &mut unit.cu.rewrite;
            let name = rw.new_name(binding.qualified_name());
            let simple_type = rw.new_simple_type(name);
            rw.replace(RNode::Orig(parent.id), Some(simple_type));
        }
    }
}

// ─── Insertion index ────────────────────────────────────────────────────────

/// `BodyDeclarationRewrite.getOrderPreference` of a string placeholder (no modifiers) with the
/// default member sort order.
fn order_preference(kind: NodeKind, modifiers: i32, is_constructor: bool) -> i32 {
    let is_static = modifiers & modifier::STATIC != 0;
    match kind {
        NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration => 2,
        NodeKind::FieldDeclaration => {
            if is_static {
                let index = 2 * 2;
                if modifiers & modifier::FINAL != 0 {
                    return index;
                }
                return index + 1;
            }
            5 * 2
        }
        NodeKind::Initializer => {
            if is_static {
                3 * 2
            } else {
                6 * 2
            }
        }
        NodeKind::AnnotationTypeMemberDeclaration => 8 * 2,
        NodeKind::MethodDeclaration => {
            if is_static {
                4 * 2
            } else if is_constructor {
                7 * 2
            } else {
                8 * 2
            }
        }
        _ => 100,
    }
}

/// `BodyDeclarationRewrite.getInsertionIndex(placeholder, container)`.
pub(crate) fn insertion_index(kind: NodeKind, container: &[Node<'_>]) -> usize {
    let order_index = order_preference(kind, 0, false);
    let mut insert_pos = container.len();
    let mut insert_pos_order_index = -1;
    for i in (0..container.len()).rev() {
        let c = container[i];
        let curr = order_preference(c.kind(), c.modifiers(), c.flag("constructor"));
        if order_index == curr {
            if insert_pos_order_index != order_index {
                insert_pos = i + 1;
                insert_pos_order_index = order_index;
            }
        } else if insert_pos_order_index != order_index {
            if curr < order_index {
                if insert_pos_order_index == -1 {
                    insert_pos = i + 1;
                    insert_pos_order_index = curr;
                }
            } else {
                insert_pos = i;
                insert_pos_order_index = curr;
            }
        }
    }
    insert_pos
}

// ─── Strings.trimIndentation ────────────────────────────────────────────────

fn only_whitespace(line: &str) -> bool {
    line.chars().all(char::is_whitespace)
}

/// `Strings.trimIndentation(source, tabWidth, indentWidth, false)`.
pub(crate) fn trim_indentation(source: &str, tab_width: i32, indent_width: i32) -> String {
    // DefaultLineTracker: lines with their delimiters.
    let mut lines: Vec<&str> = Vec::new();
    let mut delimiters: Vec<&str> = Vec::new();
    let bytes = source.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                lines.push(&source[start..i]);
                delimiters.push("\r\n");
                i += 2;
                start = i;
            }
            b'\r' => {
                lines.push(&source[start..i]);
                delimiters.push("\r");
                i += 1;
                start = i;
            }
            b'\n' => {
                lines.push(&source[start..i]);
                delimiters.push("\n");
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(&source[start..]);
    if lines.len() == 1 {
        return source.to_owned();
    }
    let units = |line: &str| indent::measure_indent_units(&indent::to_u16(line), tab_width, indent_width);
    let mut min_indent = i32::MAX;
    for line in &lines[1..] {
        if only_whitespace(line) {
            continue;
        }
        min_indent = min_indent.min(units(line));
    }
    let mut result: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    if min_indent > 0 {
        for i in 1..lines.len() {
            let line = lines[i];
            if !only_whitespace(line) {
                result[i] = indent::trim_indent(line, min_indent, tab_width, indent_width);
            } else if units(line) > min_indent {
                result[i] = indent::trim_indent(line, min_indent, tab_width, indent_width);
            } else {
                result[i] = line.trim_start_matches([' ', '\t']).to_owned();
            }
        }
    }
    let mut out = String::new();
    for (i, line) in result.iter().enumerate() {
        out.push_str(line);
        if i < delimiters.len() {
            out.push_str(delimiters[i]);
        }
    }
    out
}

// ─── MoveStaticMemberAnalyzer / ReferenceAnalyzer / MovedMemberAnalyzer ─────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `ReferenceAnalyzer`: references to the moved members.
    Reference,
    /// `MovedMemberAnalyzer`: references inside the moved members.
    Moved,
}

struct Analyzer<'a> {
    mode: Mode,
    members: &'a [String],
    source: &'a TypeInfo,
    target: &'a TypeInfo,
    ast: &'a Arc<Ast>,
    options: &'a BTreeMap<String, String>,
    processed: HashSet<NodeId>,
    needs_import: bool,
}

impl<'a> Analyzer<'a> {
    fn new(mode: Mode, members: &'a [String], source: &'a TypeInfo, target: &'a TypeInfo, ast: &'a Arc<Ast>, options: &'a BTreeMap<String, String>) -> Self {
        Analyzer { mode, members, source, target, ast, options, processed: HashSet::new(), needs_import: false }
    }

    fn is_moved_member(&self, b: Option<BindingRef<'_>>) -> bool {
        b.is_some_and(|b| self.members.contains(&declaration_key(b)))
    }

    /// `fProcessed.contains(node)`.
    fn is_processed(&self, n: Node<'_>) -> bool {
        self.processed.contains(&n.id)
    }

    fn static_member_of(&self, b: Option<BindingRef<'_>>, owner: &TypeInfo) -> bool {
        let Some(b) = b else { return false };
        let declaring = if b.is_type() {
            b.declaring_class()
        } else if b.is_method() || (b.is_variable() && b.is_field()) {
            b.declaring_class()
        } else {
            return false;
        };
        b.modifiers() & modifier::STATIC != 0 && declaring.is_some_and(|d| d.type_declaration().unwrap_or(d).key() == owner.key)
    }

    fn is_source_access(&self, b: Option<BindingRef<'_>>) -> bool {
        self.static_member_of(b, self.source)
    }

    fn is_target_access(&self, b: Option<BindingRef<'_>>) -> bool {
        self.static_member_of(b, self.target)
    }

    /// The name to use for `qualified` at `node` (`ImportRewrite.addImport(type, ast, context)` + flatten).
    fn type_name(&mut self, cu: &mut CuRewrite, node: Node<'_>, qualified: &str) -> String {
        let context = import_context(self.ast, node, self.options);
        let name = cu.imports.add_import(qualified, &context);
        cu.remover.register_added_import(qualified);
        name
    }

    fn rewrite_type_for(&self, which: Which) -> &'a TypeInfo {
        match which {
            Which::Source => self.source,
            Which::Target => self.target,
        }
    }

    /// `rewrite(SimpleName, type)`.
    fn rewrite_simple_name(&mut self, cu: &mut CuRewrite, node: Node<'_>, which: Which) {
        let ty = self.rewrite_type_for(which);
        let name = self.type_name(cu, node, &ty.qualified_name);
        let qualified = cu.rewrite.new_name(&format!("{name}.{}", node.identifier()));
        cu.rewrite.replace(RNode::Orig(node.id), Some(qualified));
        cu.remover.register_removed_node(node.id);
        self.processed.insert(node.id);
        self.needs_import = true;
    }

    /// `rewrite(QualifiedName, type)`.
    fn rewrite_qualified_name(&mut self, cu: &mut CuRewrite, node: Node<'_>, which: Which) {
        if let Some(qualifier) = node.child("qualifier") {
            self.rewrite_name(cu, qualifier, which);
        }
        if let Some(name) = node.child("name") {
            self.processed.insert(name.id);
        }
    }

    /// `rewrite(FieldAccess | MethodInvocation, type)`.
    fn rewrite_invocation(&mut self, cu: &mut CuRewrite, node: Node<'_>, which: Which) {
        let ty = self.rewrite_type_for(which);
        match node.child("expression") {
            None => {
                let name = self.type_name(cu, node, &ty.qualified_name);
                let expression = cu.rewrite.new_name(&name);
                cu.rewrite.set(RNode::Orig(node.id), "expression", Some(expression));
                self.needs_import = true;
            }
            Some(expression) if matches!(expression.kind(), NodeKind::SimpleName | NodeKind::QualifiedName) => self.rewrite_name(cu, expression, which),
            Some(expression) => self.rewrite_expression(cu, expression, which),
        }
        if let Some(name) = node.child("name") {
            self.processed.insert(name.id);
        }
    }

    /// `rewrite(MemberRef | MethodRef, type)`.
    fn rewrite_reference(&mut self, cu: &mut CuRewrite, node: Node<'_>, which: Which) {
        let ty = self.rewrite_type_for(which);
        match node.child("qualifier") {
            None => {
                let name = self.type_name(cu, node, &ty.qualified_name);
                let qualifier = cu.rewrite.new_name(&name);
                cu.rewrite.set(RNode::Orig(node.id), "qualifier", Some(qualifier));
                self.needs_import = true;
            }
            Some(qualifier) => self.rewrite_name(cu, qualifier, which),
        }
        if let Some(name) = node.child("name") {
            self.processed.insert(name.id);
        }
    }

    /// `rewriteName(name, type)`.
    fn rewrite_name(&mut self, cu: &mut CuRewrite, name: Node<'_>, which: Which) {
        let ty = self.rewrite_type_for(which);
        let mut fully_qualified = false;
        if name.is(NodeKind::QualifiedName) {
            let mut left = name;
            while left.is(NodeKind::QualifiedName) {
                match left.child("qualifier") {
                    Some(q) => left = q,
                    None => break,
                }
            }
            fully_qualified = left.binding().is_some_and(|b| b.kind() == crate::semantic_ast::BindingKind::Package);
        }
        if fully_qualified {
            let replacement = cu.rewrite.new_name(&ty.qualified_name);
            cu.rewrite.replace(RNode::Orig(name.id), Some(replacement));
            cu.remover.register_removed_node(name.id);
        } else {
            let text = self.type_name(cu, name, &ty.qualified_name);
            let replacement = cu.rewrite.new_name(&text);
            cu.rewrite.replace(RNode::Orig(name.id), Some(replacement));
            cu.remover.register_removed_node(name.id);
            self.needs_import = true;
        }
    }

    /// `rewriteExpression(node, exp, type)`.
    fn rewrite_expression(&mut self, cu: &mut CuRewrite, expression: Node<'_>, which: Which) {
        let ty = self.rewrite_type_for(which);
        let text = self.type_name(cu, expression, &ty.qualified_name);
        let replacement = cu.rewrite.new_name(&text);
        cu.rewrite.replace(RNode::Orig(expression.id), Some(replacement));
        cu.remover.register_removed_node(expression.id);
        self.needs_import = true;
    }

    /// Removes the qualification by the target (`isTargetAccess`).
    fn remove_expression(&mut self, cu: &mut CuRewrite, expression: Node<'_>) {
        cu.rewrite.remove(RNode::Orig(expression.id));
        cu.remover.register_removed_node(expression.id);
    }

    fn replace_by_name(&mut self, cu: &mut CuRewrite, node: Node<'_>) {
        if let Some(name) = node.child("name") {
            let copy = cu.rewrite.create_copy_target(name.id);
            cu.rewrite.replace(RNode::Orig(node.id), Some(copy));
            cu.remover.register_removed_node(node.id);
        }
    }

    fn visit_children(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        for child in node.children() {
            self.visit(child, cu);
        }
    }

    fn visit(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        match node.kind() {
            NodeKind::TypeDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::EnumDeclaration if self.mode == Mode::Reference => {
                if self.is_moved_member(node.binding()) {
                    return;
                }
                self.visit_children(node, cu);
            }
            NodeKind::VariableDeclarationFragment if self.mode == Mode::Reference => {
                if self.is_moved_member(node.binding()) {
                    return;
                }
                self.visit_children(node, cu);
            }
            NodeKind::FieldDeclaration if self.mode == Mode::Reference => {
                let first = node.list("fragments").first().copied();
                if self.is_moved_member(first.and_then(|f| f.binding())) {
                    return;
                }
                self.visit_children(node, cu);
            }
            NodeKind::MethodDeclaration if self.mode == Mode::Reference => {
                if self.is_moved_member(node.binding()) {
                    return;
                }
                self.visit_children(node, cu);
            }
            NodeKind::SimpleName => self.visit_simple_name(node, cu),
            NodeKind::QualifiedName => self.visit_qualified_name(node, cu),
            NodeKind::FieldAccess => self.visit_field_access(node, cu),
            NodeKind::MethodInvocation => self.visit_method_invocation(node, cu),
            NodeKind::MemberRef | NodeKind::MethodRef => self.visit_reference(node, cu),
            _ => self.visit_children(node, cu),
        }
    }

    fn is_var_type(node: Node<'_>) -> bool {
        node.parent().is_some_and(|p| p.is(NodeKind::SimpleType) && p.flag("var")) || node.identifier() == "var" && node.parent().is_some_and(|p| p.is(NodeKind::SimpleType))
    }

    fn visit_simple_name(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        match self.mode {
            Mode::Reference => {
                if !is_declaration(node) && self.is_moved_member(node.binding()) && !Self::is_var_type(node) && !self.is_processed(node) {
                    self.rewrite_simple_name(cu, node, Which::Target);
                }
            }
            Mode::Moved => {
                if is_declaration(node) || self.is_processed(node) {
                    return;
                }
                let binding = node.binding();
                if self.is_moved_member(binding) {
                    return;
                }
                if self.is_source_access(binding) && !Self::is_var_type(node) {
                    self.rewrite_simple_name(cu, node, Which::Source);
                }
            }
        }
    }

    fn visit_qualified_name(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        let binding = node.binding();
        match self.mode {
            Mode::Reference => {
                if self.is_moved_member(binding) {
                    if let Some(import) = node.parent().filter(|p| p.is(NodeKind::ImportDeclaration)) {
                        if import.flag("static") {
                            cu.imports.remove_static_import(&node.identifier());
                        } else {
                            if let Some(type_binding) = node.type_binding() {
                                cu.imports.remove_import(type_binding.qualified_name());
                            }
                            let identifier = node.child("name").map(|n| n.identifier()).unwrap_or_default();
                            let imp = cu.imports.add_import(&format!("{}.{identifier}", self.target.qualified_name), &crate::rewrite::import_rewrite::DefaultContext);
                            cu.remover.register_added_import(&imp);
                        }
                    } else {
                        self.rewrite_qualified_name(cu, node, Which::Target);
                    }
                    return;
                }
                self.visit_children(node, cu);
            }
            Mode::Moved => {
                if self.is_source_access(binding) {
                    if self.is_moved_member(binding) {
                        self.rewrite_qualified_name(cu, node, Which::Target);
                    } else {
                        self.rewrite_qualified_name(cu, node, Which::Source);
                    }
                    return;
                } else if self.is_target_access(binding) {
                    self.replace_by_name(cu, node);
                    return;
                }
                self.visit_children(node, cu);
            }
        }
    }

    fn visit_field_access(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        let binding = node.binding();
        match self.mode {
            Mode::Reference => {
                if self.is_moved_member(binding) {
                    self.rewrite_invocation(cu, node, Which::Target);
                }
            }
            Mode::Moved => {
                if self.is_source_access(binding) {
                    if self.is_moved_member(binding) {
                        if node.child("expression").is_some() {
                            self.rewrite_invocation(cu, node, Which::Target);
                        }
                    } else {
                        self.rewrite_invocation(cu, node, Which::Source);
                    }
                } else if self.is_target_access(binding) {
                    if let Some(expression) = node.child("expression") {
                        self.remove_expression(cu, expression);
                    }
                }
            }
        }
        self.visit_children(node, cu);
    }

    fn visit_method_invocation(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        let binding = node.method_binding();
        match self.mode {
            Mode::Reference => {
                let declaration = binding.map(|b| b.method_declaration().unwrap_or(b));
                if self.is_moved_member(declaration) {
                    self.rewrite_invocation(cu, node, Which::Target);
                }
            }
            Mode::Moved => {
                if self.is_source_access(binding) {
                    if self.is_moved_member(binding) {
                        if node.child("expression").is_some() {
                            self.rewrite_invocation(cu, node, Which::Target);
                        }
                    } else {
                        self.rewrite_invocation(cu, node, Which::Source);
                    }
                } else if self.is_target_access(binding) {
                    if let Some(expression) = node.child("expression") {
                        self.remove_expression(cu, expression);
                    }
                }
            }
        }
        self.visit_children(node, cu);
    }

    fn visit_reference(&mut self, node: Node<'_>, cu: &mut CuRewrite) {
        let binding = node.binding();
        match self.mode {
            Mode::Reference => {
                if self.is_moved_member(binding) {
                    self.rewrite_reference(cu, node, Which::Target);
                }
            }
            Mode::Moved => {
                if self.is_source_access(binding) {
                    if self.is_moved_member(binding) {
                        if node.child("qualifier").is_some() {
                            self.rewrite_reference(cu, node, Which::Target);
                        }
                    } else {
                        self.rewrite_reference(cu, node, Which::Source);
                    }
                } else if self.is_target_access(binding) {
                    self.replace_by_name(cu, node);
                }
                self.visit_children(node, cu);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Which {
    Source,
    Target,
}
