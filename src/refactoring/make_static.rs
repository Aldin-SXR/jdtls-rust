//! Port of jdt.core.manipulation's `MakeStaticRefactoring` (with the
//! `makestatic` package: `InitialConditionsChecker`, `FinalConditionsChecker`,
//! `InstanceUsageRewriter`, `MethodReferenceFinder`, `ChangeCalculator`),
//! behind `RefactorProcessor.getMakeMethodStaticRefactoringProposal`.
//!
//! The Java model queries (type hierarchy of the declaring type, search for
//! references to the method) run over the project's units: the candidate
//! units are those whose text mentions the searched name, and the matches are
//! decided on their resolved ASTs.

use std::collections::HashSet;
use std::sync::Arc;

use super::{msg, Status};
use crate::correction::edit::Env;
use crate::correction::{kind, relevance, Change, Context, CuChange, LazyChange, Proposal};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// `JavadocUtil.tagOrder`.
const TAG_ORDER: [&str; 13] = [
    "@author", "@version", "@param", "@return", "@throws", "@exception", "@see", "@since", "@serial", "@serialField", "@serialData", "@deprecated", "@value",
];

/// `CodeActionUtility.inferASTNode(node, MethodDeclaration.class)`.
fn infer_method_declaration(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        if node.is(NodeKind::MethodDeclaration) {
            return Some(node);
        }
        if node.kind().is_statement() || node.kind().is_body_declaration() {
            return None;
        }
        node = node.parent()?;
    }
}

/// `RefactorProcessor.getMakeMethodStaticRefactoringProposal`.
pub async fn make_static_proposal(env: &Env<'_>, ctx: &Context, covering: Node<'_>, out: &mut Vec<Proposal>) -> bool {
    let Some(method) = infer_method_declaration(covering) else { return false };
    let Some(binding) = method.binding() else { return false };
    // `Checks.isAvailable(element)`: the element exists and is not read-only.
    if !binding.declaring_class().is_some_and(|c| c.is_from_source()) {
        return false;
    }
    if binding.modifiers() & modifier::DEFAULT != 0 {
        return false;
    }
    if !check_initial_conditions(env, &ctx.ast, method).await.is_ok() {
        return false;
    }
    let label = msg("MakeStaticRefactoring_name").to_owned();
    let change = MakeStaticChange { ast: ctx.ast.clone(), method: method.id };
    out.push(Proposal::new(label, kind::REFACTOR_INLINE, relevance::CHANGE_METHOD_SIGNATURE, Change::Lazy(Box::new(change))));
    true
}

/// The change behind the proposal (`CreateChangeOperation` over the
/// refactoring's final conditions).
struct MakeStaticChange {
    ast: Arc<Ast>,
    method: NodeId,
}

#[tower_lsp::async_trait]
impl LazyChange for MakeStaticChange {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        Ok(create_change(env, &self.ast, self.ast.node(self.method)).await.unwrap_or_default())
    }
}

// ─── Helpers over the project ─────────────────────────────────────────────────

/// The units of the project that mention one of `names` (the search engine's
/// candidates), with the current unit's AST reused first.
async fn candidate_units(env: &Env<'_>, ast: &Arc<Ast>, names: &[String]) -> Vec<Arc<Ast>> {
    let Ok(url) = tower_lsp::lsp_types::Url::parse(&ast.uri) else { return vec![ast.clone()] };
    let ctx = env.dispatcher.context_for(Some(&url)).await;
    let mut uris: Vec<&String> = ctx.files.iter().filter(|(u, src)| **u != ast.uri && u.ends_with(".java") && names.iter().any(|n| src.contains(n.as_str()))).map(|(u, _)| u).collect();
    uris.sort();
    let mut units = vec![ast.clone()];
    for uri in uris {
        if let Ok(unit) = crate::semantic_ast::fetch_with(env.dispatcher, uri, ctx.clone()).await {
            units.push(unit);
        }
    }
    units
}

/// The key identifying a type declaration binding.
fn type_key(b: BindingRef<'_>) -> String {
    b.type_declaration().unwrap_or(b).key().to_owned()
}

/// Whether `t` has a super type with key `key` (excluding itself).
fn inherits_from(t: BindingRef<'_>, key: &str) -> bool {
    fn walk(t: BindingRef<'_>, key: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(t.key().to_owned()) {
            return false;
        }
        let supers = t.superclass().into_iter().chain(t.interfaces());
        for s in supers {
            if type_key(s) == key || walk(s, key, seen) {
                return true;
            }
        }
        false
    }
    walk(t, key, &mut HashSet::new())
}

/// `IMethod.isSimilar(IMethod)`: same name and parameter types.
pub(crate) fn is_similar(a: BindingRef<'_>, b: BindingRef<'_>) -> bool {
    if a.name() != b.name() {
        return false;
    }
    let (pa, pb) = (a.parameter_types(), b.parameter_types());
    pa.len() == pb.len() && pa.iter().zip(&pb).all(|(x, y)| x.erasure().unwrap_or(*x).name() == y.erasure().unwrap_or(*y).name())
}

/// The declared type nodes of a unit (`IType`s, including local and
/// anonymous ones).
fn type_nodes(unit: &Ast) -> impl Iterator<Item = Node<'_>> {
    unit.all_nodes().filter(|n| n.kind().is_abstract_type_declaration() || n.is(NodeKind::AnonymousClassDeclaration))
}

/// `ITypeHierarchy.getAllSubtypes(type)`: the type nodes in the project's
/// units that inherit from the type, with the unit they are declared in.
pub(crate) async fn all_subtypes(env: &Env<'_>, ast: &Arc<Ast>, declaring: BindingRef<'_>) -> Vec<(Arc<Ast>, NodeId)> {
    let key = type_key(declaring);
    let mut names = vec![declaring.name().to_owned()];
    let mut result: Vec<(Arc<Ast>, NodeId)> = Vec::new();
    for _ in 0..8 {
        let units = candidate_units(env, ast, &names).await;
        result.clear();
        let mut grown = false;
        for unit in units {
            for n in type_nodes(&unit) {
                let Some(b) = n.binding() else { continue };
                if type_key(b) == key || !inherits_from(b, &key) {
                    continue;
                }
                if !b.is_anonymous() && !names.iter().any(|x| x == b.name()) {
                    names.push(b.name().to_owned());
                    grown = true;
                }
                result.push((unit.clone(), n.id));
            }
        }
        if !grown {
            break;
        }
    }
    result
}

/// `InitialConditionsChecker.checkMethodNotOverridden`'s `isOverridden`.
async fn is_overridden(env: &Env<'_>, ast: &Arc<Ast>, declaring: BindingRef<'_>, method: BindingRef<'_>) -> bool {
    for (unit, id) in all_subtypes(env, ast, declaring).await {
        for body in unit.node(id).list("bodyDeclarations") {
            if !body.is(NodeKind::MethodDeclaration) {
                continue;
            }
            let Some(mb) = body.binding() else { continue };
            if is_similar(mb, method) {
                let flags = mb.modifiers();
                if flags & modifier::PRIVATE == 0 || flags & modifier::STATIC == 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// `ITypeHierarchy.getAllSupertypes(type)`.
pub(crate) fn all_supertypes(t: BindingRef<'_>) -> Vec<BindingRef<'_>> {
    fn visit<'a>(t: BindingRef<'a>, out: &mut Vec<BindingRef<'a>>, seen: &mut HashSet<String>) {
        for s in t.superclass().into_iter().chain(t.interfaces()) {
            if seen.insert(s.key().to_owned()) {
                out.push(s);
                visit(s, out, seen);
            }
        }
    }
    let mut out = Vec::new();
    visit(t, &mut out, &mut HashSet::new());
    out
}

/// `FinalConditionsChecker.isOverriding`.
fn is_overriding(declaring: BindingRef<'_>, method: BindingRef<'_>) -> bool {
    all_supertypes(declaring).iter().any(|s| s.declared_methods().unwrap_or_default().iter().any(|m| is_similar(*m, method)))
}

// ─── Initial conditions ───────────────────────────────────────────────────────

/// `MakeStaticRefactoring.checkInitialConditions` for an `IMethod` input.
async fn check_initial_conditions(env: &Env<'_>, ast: &Arc<Ast>, method: Node<'_>) -> Status {
    let mut status = Status::ok();
    let Some(method_binding) = method.binding() else { return Status::fatal(msg("MakeStaticRefactoring_not_available_on_this_selection")) };
    let Some(declaring) = method_binding.declaring_class() else { return Status::fatal(msg("MakeStaticRefactoring_not_available_on_this_selection")) };
    if declaring.is_annotation() {
        status.add_fatal(msg("MakeStaticRefactoring_not_available_on_annotation"));
        return status;
    }
    if method_binding.is_constructor() {
        return Status::fatal(msg("MakeStaticRefactoring_not_available_for_constructors"));
    }
    if declaring.is_local() || declaring.is_anonymous() {
        return Status::fatal(msg("MakeStaticRefactoring_not_available_for_local_or_anonymous_types"));
    }
    if method_binding.modifiers() & modifier::STATIC != 0 {
        return Status::fatal(msg("MakeStaticRefactoring_method_already_static"));
    }
    if is_overridden(env, ast, declaring, method_binding).await {
        return Status::fatal(msg("MakeStaticRefactoring_method_is_overridden_in_subtype"));
    }
    status
}

// ─── Final conditions and changes ─────────────────────────────────────────────

/// `FinalConditionsChecker` status and `InstanceUsageRewriter` state.
struct Rewriter<'a> {
    method: Node<'a>,
    status: Status,
    has_instance_usage: bool,
    replacements: Vec<(NodeId, Replacement)>,
}

/// The replacement an `InstanceUsageRewriter` makes.
enum Replacement {
    /// `this` (or a qualified this) to the parameter name.
    Param,
    /// A field access `param.name`.
    FieldAccess(String),
    /// The expression of an unqualified invocation set to the parameter.
    InvocationExpression,
    /// `new Type(args)` to `param.new Type(args)`.
    ClassInstanceCreation,
}

impl<'a> Rewriter<'a> {
    /// `ASTVisitor` traversal of the method body.
    fn walk(&mut self, n: Node<'a>) {
        // `new ASTVisitor()` does not visit doc tags.
        if n.is(NodeKind::Javadoc) {
            return;
        }
        match n.kind() {
            NodeKind::SimpleName => self.visit_simple_name(n),
            NodeKind::ThisExpression => self.visit_this(n),
            NodeKind::ClassInstanceCreation => self.visit_class_instance_creation(n),
            NodeKind::SuperMethodInvocation => self.status.merge(Status::fatal(msg("MakeStaticRefactoring_explicit_super_method_invocation"))),
            _ => {}
        }
        for c in n.children() {
            self.walk(c);
        }
    }

    fn visit_simple_name(&mut self, node: Node<'a>) {
        let Some(binding) = node.binding() else { return };
        if binding.is_variable() {
            self.modify_field_usage(node, binding);
        } else if binding.is_method() {
            self.modify_instance_method_usage(node, binding);
        }
    }

    fn modify_field_usage(&mut self, node: Node<'a>, variable: BindingRef<'a>) {
        if self.is_access_to_anonymous_class(node, variable.declaring_class()) && (!variable.is_field() || variable.modifiers() & modifier::PRIVATE == 0) {
            return;
        }
        if variable.is_field() && variable.modifiers() & modifier::STATIC == 0 {
            let parent = node.parent();
            // Only the leftmost SimpleName or QualifiedName gets changed.
            if let Some(p) = parent {
                let concatenated = match p.kind() {
                    NodeKind::FieldAccess => p.child("expression").is_none_or(|e| e.id != node.id),
                    NodeKind::QualifiedName => p.child("qualifier").is_none_or(|q| q.id != node.id),
                    _ => false,
                };
                if concatenated {
                    return;
                }
            }
            let identifier = node.identifier();
            if parent.is_some_and(|p| p.is(NodeKind::SuperFieldAccess)) {
                // A warning informs the user of possible changes in semantics.
                self.status.merge(Status::warning(msg("MakeStaticRefactoring_selected_method_uses_super_field_access")));
                self.replacements.push((parent.expect("parent").id, Replacement::FieldAccess(identifier)));
            } else {
                self.replacements.push((node.id, Replacement::FieldAccess(identifier)));
            }
            self.has_instance_usage = true;
        }
    }

    fn modify_instance_method_usage(&mut self, node: Node<'a>, method: BindingRef<'a>) {
        if self.is_access_to_anonymous_class(node, method.declaring_class()) {
            return;
        }
        if method.modifiers() & modifier::STATIC == 0 {
            // `checkIsNotRecursive`.
            if self.method.binding().is_some_and(|outer| outer.key() == method.key()) {
                self.status.merge(Status::fatal(msg("MakeStaticRefactoring_not_available_for_recursive_methods")));
            }
            // `replaceMethodInvocation`.
            if let Some(parent) = node.parent().filter(|p| p.is(NodeKind::MethodInvocation)) {
                if parent.child("expression").is_none() {
                    self.replacements.push((parent.id, Replacement::InvocationExpression));
                    self.has_instance_usage = true;
                }
            }
        }
    }

    /// `isAccessToAnonymousClass(node, declaringClass)`.
    fn is_access_to_anonymous_class(&self, node: Node<'a>, declaring_class: Option<BindingRef<'a>>) -> bool {
        let Some(refactored) = self.method.binding() else { return true };
        let Some(type_of_refactored) = refactored.declaring_class() else { return true };
        let mut current = node.parent();
        while let Some(c) = current {
            if c.kind().is_abstract_type_declaration() && c.binding().is_some_and(|b| b.key() == type_of_refactored.key()) {
                return false;
            }
            if c.is(NodeKind::AnonymousClassDeclaration) {
                if let (Some(anonymous), Some(declaring)) = (c.binding(), declaring_class) {
                    if is_assignment_compatible(anonymous, declaring) {
                        return true;
                    }
                }
            }
            current = c.parent();
        }
        false
    }

    fn visit_this(&mut self, node: Node<'a>) {
        if node.child("qualifier").is_none() && node.ancestors().any(|a| a.is(NodeKind::AnonymousClassDeclaration)) {
            return;
        }
        self.has_instance_usage = true;
        self.replacements.push((node.id, Replacement::Param));
    }

    fn visit_class_instance_creation(&mut self, node: Node<'a>) {
        let type_binding = node.child("type").and_then(|t| t.type_binding().or_else(|| t.binding()));
        if let Some(t) = type_binding {
            if t.is_member() && t.modifiers() & modifier::STATIC == 0 {
                self.has_instance_usage = true;
                self.replacements.push((node.id, Replacement::ClassInstanceCreation));
            }
        }
    }
}

/// `ITypeBinding.isAssignmentCompatible(other)` for class types.
fn is_assignment_compatible(t: BindingRef<'_>, other: BindingRef<'_>) -> bool {
    let key = type_key(other);
    type_key(t) == key || inherits_from(t, &key) || other.qualified_name() == "java.lang.Object"
}

/// `makestatic.ChangeCalculator.generateUniqueParameterName`.
fn unique_parameter_name(class_name: &str, parameters: &[Node<'_>]) -> String {
    let mut chars = class_name.chars();
    let base: String = match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    };
    let mut count = 1;
    let mut unique = base.clone();
    while parameters.iter().any(|p| p.child("name").is_some_and(|n| n.identifier() == unique)) {
        count += 1;
        unique = format!("{base}{count}");
    }
    unique
}

/// `JavadocUtil.findTagElementToInsertAfter(tags, "@param")`.
fn tag_to_insert_after<'a>(tags: &[Node<'a>]) -> Option<Node<'a>> {
    let goal = TAG_ORDER.iter().position(|t| *t == "@param").expect("@param") as i64;
    for (i, tag) in tags.iter().enumerate() {
        let ordinal = tag.simple("tagName").and_then(|n| TAG_ORDER.iter().position(|t| *t == n)).map(|p| p as i64).unwrap_or(-1);
        if ordinal >= goal {
            return if i == 0 { None } else { Some(tags[i - 1]) };
        }
    }
    tags.last().copied()
}

/// `JavadocUtil.findTagElementToInsertBefore(tags, "@param")`.
fn tag_to_insert_before<'a>(tags: &[Node<'a>]) -> Option<Node<'a>> {
    let goal = TAG_ORDER.iter().position(|t| *t == "@param").expect("@param") as i64;
    for i in (0..tags.len()).rev() {
        let ordinal = tags[i].simple("tagName").and_then(|n| TAG_ORDER.iter().position(|t| *t == n)).map(|p| p as i64).unwrap_or(-1);
        if ordinal <= goal {
            return if i == tags.len() - 1 { None } else { Some(tags[i + 1]) };
        }
    }
    None
}

/// `Type.toString()` of a parameter type.
fn type_to_string(rw: &ASTRewrite, ty: Node<'_>) -> String {
    crate::rewrite::flattener::Flattener::as_string(rw, RNode::Orig(ty.id))
}

/// A `Checks.findMethod` signature of a parameter type as an `IMethod`
/// reports it (`Q`-prefixed simple names).
fn parameter_signature(ty: Node<'_>) -> String {
    match ty.kind() {
        NodeKind::PrimitiveType => match ty.simple("primitiveTypeCode").unwrap_or("") {
            "int" => "I",
            "long" => "J",
            "short" => "S",
            "byte" => "B",
            "char" => "C",
            "boolean" => "Z",
            "float" => "F",
            "double" => "D",
            "void" => "V",
            _ => "",
        }
        .to_owned(),
        NodeKind::ArrayType => {
            let dims = ty.list("dimensions").len();
            format!("{}{}", "[".repeat(dims), ty.child("elementType").map(parameter_signature).unwrap_or_default())
        }
        NodeKind::ParameterizedType => {
            let base = ty.child("type").map(|t| t.source_text()).unwrap_or_default();
            let args: String = ty.list("typeArguments").into_iter().map(parameter_signature).collect();
            format!("Q{base}<{args}>;")
        }
        _ => format!("Q{};", ty.source_text()),
    }
}

/// `FinalConditionsChecker.checkMethodIsNotDuplicate`.
fn check_method_is_not_duplicate(method: Node<'_>, status: &mut Status) {
    let parameters = method.list("parameters");
    let amount = parameters.len() + 1;
    let name = method.child("name").map(|n| n.identifier()).unwrap_or_default();
    let Some(parent) = method.parent() else { return };
    let found = parent.list("bodyDeclarations").into_iter().find(|b| b.is(NodeKind::MethodDeclaration) && !b.flag("constructor") && b.child("name").is_some_and(|n| n.identifier() == name) && b.list("parameters").len() == amount);
    let Some(found) = found else { return };
    let class_name = parent.child("name").map(|n| n.identifier()).unwrap_or_default();
    let mut selected = vec![format!("Q{class_name};")];
    selected.extend(parameters.iter().filter_map(|p| p.child("type")).map(parameter_signature));
    let found_types: Vec<String> = found.list("parameters").iter().filter_map(|p| p.child("type")).map(parameter_signature).collect();
    for (i, t) in found_types.iter().enumerate() {
        if selected.get(i) != Some(t) {
            return;
        }
    }
    status.merge(Status::fatal(msg("MakeStaticRefactoring_duplicate_method_signature")));
}

/// `MakeStaticRefactoring.checkFinalConditions` and `createChange`: the
/// changes per unit, or `None` if a final condition has a fatal error (or the
/// upstream code would throw).
async fn create_change(env: &Env<'_>, ast: &Arc<Ast>, method: Node<'_>) -> Option<Vec<CuChange>> {
    let method_binding = method.binding()?;
    let declaring = method_binding.declaring_class()?;
    let parent = method.parent()?;
    // `(TypeDeclaration) fTargetMethodDeclaration.getParent()`.
    if !parent.is(NodeKind::TypeDeclaration) {
        return None;
    }
    let body = method.child("body")?;
    let class_name = parent.child("name")?.identifier();
    let param_name = unique_parameter_name(&class_name, &method.list("parameters"));

    let mut rewriter = Rewriter { method, status: Status::ok(), has_instance_usage: false, replacements: Vec::new() };
    rewriter.walk(body);
    // `checkMethodWouldHideParentMethod`, `checkMethodIsNotDuplicate`.
    if !rewriter.has_instance_usage && is_overriding(declaring, method_binding) {
        rewriter.status.merge(Status::fatal(msg("MakeStaticRefactoring_hiding_method_of_parent_type")));
    }
    check_method_is_not_duplicate(method, &mut rewriter.status);

    let mut rw = ASTRewrite::new(ast.clone());
    // `addStaticModifierToTargetMethod`.
    // (`ModifierRewrite.setModifiers(modifiers | STATIC)`: the existing modifiers
    // stay and `static`, which is not a visibility modifier, is appended.)
    let static_modifier = rw.new_modifier("static");
    rw.list_insert_last(RNode::Orig(method.id), "modifiers", static_modifier);
    // The instance usages.
    for (id, replacement) in &rewriter.replacements {
        let node = ast.node(*id);
        match replacement {
            Replacement::Param => {
                let n = rw.new_simple_name(&param_name);
                rw.replace(RNode::Orig(*id), Some(n));
            }
            Replacement::FieldAccess(identifier) => {
                let expression = rw.new_simple_name(&param_name);
                let name = rw.new_simple_name(identifier);
                let access = rw.new_field_access(expression, name);
                rw.replace(RNode::Orig(*id), Some(access));
            }
            Replacement::InvocationExpression => {
                let n = rw.new_simple_name(&param_name);
                rw.set(RNode::Orig(*id), "expression", Some(n));
            }
            Replacement::ClassInstanceCreation => {
                let creation = rw.new_node(NodeKind::ClassInstanceCreation);
                if let Some(t) = node.child("type") {
                    let copy = rw.copy_subtree(RNode::Orig(t.id));
                    rw.put_child(creation, "type", copy);
                }
                let expression = rw.new_simple_name(&param_name);
                rw.put_child(creation, "expression", expression);
                let arguments = node.list("arguments").iter().map(|a| rw.copy_subtree(RNode::Orig(a.id))).collect();
                rw.put_list(creation, "arguments", arguments);
                rw.replace(RNode::Orig(*id), Some(creation));
            }
        }
    }
    let class_type_parameters = parent.list("typeParameters");
    let javadoc = method.child("javadoc");
    if rewriter.has_instance_usage {
        // `addInstanceAsParameterIfUsed`.
        let new_param = rw.new_node(NodeKind::SingleVariableDeclaration);
        let name = rw.new_name(&class_name);
        let simple = rw.new_simple_type(name);
        let ty = if class_type_parameters.is_empty() {
            simple
        } else {
            let parameterized = rw.new_node(NodeKind::ParameterizedType);
            rw.put_child(parameterized, "type", simple);
            let mut arguments = Vec::new();
            for p in &class_type_parameters {
                let n = rw.new_simple_name(&p.child("name")?.identifier());
                arguments.push(rw.new_simple_type(n));
            }
            rw.put_list(parameterized, "typeArguments", arguments);
            parameterized
        };
        rw.put_child(new_param, "type", ty);
        let n = rw.new_simple_name(&param_name);
        rw.put_child(new_param, "name", n);
        rw.list_insert_first(RNode::Orig(method.id), "parameters", new_param);
        if let Some(javadoc) = javadoc {
            // `addParameterToJavaDoc`.
            let tag = rw.new_node(NodeKind::TagElement);
            rw.put_simple(tag, "tagName", "@param");
            let fragment = rw.new_simple_name(&param_name);
            rw.put_list(tag, "fragments", vec![fragment]);
            let tags = javadoc.list("tags");
            match tag_to_insert_after(&tags) {
                None => rw.list_insert_first(RNode::Orig(javadoc.id), "tags", tag),
                Some(previous) => rw.list_insert_after(RNode::Orig(javadoc.id), "tags", tag, RNode::Orig(previous.id)),
            }
        }
    }
    // `updateTargetMethodTypeParamList`.
    if !class_type_parameters.is_empty() {
        let mut method_parameter_types: Vec<String> = Vec::new();
        for p in method.list("parameters") {
            let Some(ty) = p.child("type") else { continue };
            if ty.is(NodeKind::ParameterizedType) {
                for argument in ty.list("typeArguments") {
                    if let Some(b) = argument.type_binding().or_else(|| argument.binding()) {
                        method_parameter_types.push(b.name().to_owned());
                    }
                }
            }
            method_parameter_types.push(type_to_string(&rw, ty));
        }
        let method_type_parameter_names: Vec<String> = method.list("typeParameters").iter().filter_map(|t| t.child("name").map(|n| n.identifier())).collect();
        for class_parameter in &class_type_parameters {
            let parameter_name = class_parameter.child("name")?.identifier();
            let type_parameter = rw.new_node(NodeKind::TypeParameter);
            let n = rw.new_simple_name(&parameter_name);
            rw.put_child(type_parameter, "name", n);
            let mut bounds = Vec::new();
            for bound in class_parameter.list("typeBounds") {
                let text = bound.source_text();
                // `FinalConditionsChecker.checkBoundNotContainingWildCardType`.
                if text.contains('?') {
                    rewriter.status.merge(Status::fatal(msg("MakeStaticRefactoring_not_available_for_wildCardTypes_as_bound")));
                    return None;
                }
                // `ast.newSimpleName(bound)` throws for anything but an identifier.
                if !is_identifier(&text) {
                    return None;
                }
                let n = rw.new_simple_name(&text);
                bounds.push(rw.new_simple_type(n));
            }
            rw.put_list(type_parameter, "typeBounds", bounds);
            let as_array = format!("{parameter_name}[]");
            let needed = method_parameter_types.contains(&parameter_name) || method_parameter_types.contains(&as_array);
            if (rewriter.has_instance_usage || needed) && !method_type_parameter_names.contains(&parameter_name) {
                rw.list_insert_last(RNode::Orig(method.id), "typeParameters", type_parameter);
                if let Some(javadoc) = javadoc {
                    // `addTypeParamToJavaDoc`.
                    let text = rw.new_node(NodeKind::TextElement);
                    rw.put_simple(text, "text", &format!("<{parameter_name}>"));
                    let tag = rw.new_node(NodeKind::TagElement);
                    rw.put_simple(tag, "tagName", "@param");
                    rw.put_list(tag, "fragments", vec![text]);
                    let tags = javadoc.list("tags");
                    match tag_to_insert_before(&tags) {
                        None => rw.list_insert_last(RNode::Orig(javadoc.id), "tags", tag),
                        Some(subsequent) => rw.list_insert_before(RNode::Orig(javadoc.id), "tags", tag, RNode::Orig(subsequent.id)),
                    }
                }
            }
        }
    }
    // `deleteOverrideAnnotation`.
    for annotation in method.list("modifiers") {
        if annotation.is(NodeKind::MarkerAnnotation) && annotation.child("typeName").is_some_and(|n| n.identifier() == "Override") {
            rw.list_remove(RNode::Orig(method.id), "modifiers", RNode::Orig(annotation.id));
        }
    }

    // `handleMethodInvocations`.
    let name = method.child("name")?.identifier();
    let target_key = method_binding.method_declaration().unwrap_or(method_binding).key().to_owned();
    let declaring_key = type_key(declaring);
    let units = candidate_units(env, ast, &[name]).await;
    let mut others: Vec<ASTRewrite> = Vec::new();
    for unit in units {
        // `MethodReferenceFinder`.
        for n in unit.all_nodes().filter(|n| matches!(n.kind(), NodeKind::ExpressionMethodReference | NodeKind::SuperMethodReference)) {
            let Some(reference) = n.method_binding().or_else(|| n.binding()) else { continue };
            let same_method = reference.method_declaration().unwrap_or(reference).key() == target_key;
            let same_type = reference.declaring_class().is_some_and(|c| type_key(c) == declaring_key);
            if same_method && same_type {
                return None;
            }
        }
        let same_unit = Arc::ptr_eq(&unit, ast);
        let mut unit_rw = if same_unit { None } else { Some(ASTRewrite::new(unit.clone())) };
        let mut changed = false;
        for invocation in unit.all_nodes().filter(|n| n.is(NodeKind::MethodInvocation)) {
            if invocation.type_binding().is_none() {
                continue;
            }
            let Some(b) = invocation.method_binding().or_else(|| invocation.binding()) else { continue };
            if b.method_declaration().unwrap_or(b).key() != target_key {
                continue;
            }
            let target = unit_rw.as_mut().unwrap_or(&mut rw);
            create_method_invocation_change(target, invocation, rewriter.has_instance_usage, &class_name);
            changed = true;
        }
        if let (Some(unit_rw), true) = (unit_rw, changed) {
            others.push(unit_rw);
        }
    }
    if rewriter.status.has_fatal_error() {
        return None;
    }
    let mut changes = vec![CuChange::rewrite(rw)];
    changes.extend(others.into_iter().map(CuChange::rewrite));
    Some(changes)
}

/// `ChangeCalculator.createMethodInvocationChange`.
fn create_method_invocation_change(rw: &mut ASTRewrite, invocation: Node<'_>, has_instance_usage: bool, class_name: &str) {
    if has_instance_usage {
        let new_arg = match invocation.child("expression") {
            Some(e) => rw.copy_subtree(RNode::Orig(e.id)),
            None => {
                // The class this invocation is inside.
                let parent = invocation.ancestors().find(|a| a.kind().is_abstract_type_declaration() || a.is(NodeKind::AnonymousClassDeclaration));
                let is_member = match parent {
                    Some(p) if p.kind().is_abstract_type_declaration() => p.parent().is_some_and(|pp| pp.kind().is_abstract_type_declaration() || pp.is(NodeKind::AnonymousClassDeclaration)),
                    Some(_) => true,
                    None => false,
                };
                let this = rw.new_this_expression();
                if is_member {
                    let outer = invocation.method_binding().or_else(|| invocation.binding()).and_then(|b| b.declaring_class()).map(|c| c.name().to_owned()).unwrap_or_default();
                    let qualifier = rw.new_simple_name(&outer);
                    rw.put_child(this, "qualifier", qualifier);
                }
                this
            }
        };
        rw.list_insert_first(RNode::Orig(invocation.id), "arguments", new_arg);
    }
    let expression = rw.new_simple_name(class_name);
    rw.set(RNode::Orig(invocation.id), "expression", Some(expression));
}

/// Whether `s` is a Java identifier.
fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if super::naming::is_java_identifier_start(c) => chars.all(super::naming::is_java_identifier_part),
        _ => false,
    }
}
