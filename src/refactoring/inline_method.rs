//! Port of jdt.ui `InlineMethodRefactoring`, `TargetProvider`, `CallInliner`
//! and `RefactoringAvailabilityTesterCore.getInlineableMethodNode` over the
//! semantic AST and the Rust `ASTRewrite` (`SourceProvider` and
//! `SourceAnalyzer` live in [`source`]).
//!
//! Not ported: inlining into lambda bodies and method references, calls of
//! a method that is only available in a class file, the check for
//! overriding methods, and the `updateInnerStaticReferences` fix up.

mod scope;
mod source;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use tower_lsp::lsp_types::Url;

use self::scope::Scopes;
pub use self::source::SourceProvider;
use self::source::{is_literal, MarkerMode};
use super::extract_temp::{import_context, CuRewrite};
use super::flow::{self, ComputeMode, FlowAnalyzer, FlowContext, FlowRef};
use super::selection::Selection;
use super::{accept, msg, severity, Status, Visitor};
use crate::correction::edit::Env;
use crate::correction::{kind, relevance, Change, Context, CuChange, LazyChange, Proposal};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// A replacement in the source of the declaration.
#[derive(Clone, Debug)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// An argument of the inlined call.
#[derive(Clone)]
pub enum Argument {
    /// An expression of the target unit.
    Expression(Arc<Ast>, NodeId),
    /// A new local variable that holds the argument.
    Name(String),
}

impl Argument {
    pub fn text(&self) -> String {
        match self {
            Argument::Expression(ast, id) => {
                let n = ast.node(*id);
                if n.is(NodeKind::SimpleName) {
                    n.identifier()
                } else {
                    n.source_text()
                }
            }
            Argument::Name(n) => n.clone(),
        }
    }

    pub fn node(&self) -> Option<Node<'_>> {
        match self {
            Argument::Expression(ast, id) => Some(ast.node(*id)),
            Argument::Name(_) => None,
        }
    }

    pub fn node_kind(&self) -> Option<NodeKind> {
        Some(self.node().map_or(NodeKind::SimpleName, |n| n.kind()))
    }
}

/// `CallContext`.
pub struct CallContext<'t> {
    pub target: Arc<Ast>,
    pub invocation: NodeId,
    pub scope: usize,
    pub scopes: &'t mut Scopes,
    pub call_mode: NodeKind,
    pub imports: &'t RefCell<ImportRewrite>,
    pub arguments: Vec<Argument>,
    pub receiver: Option<String>,
    pub receiver_is_static: bool,
}

impl CallContext<'_> {
    pub fn invocation(&self) -> Option<Node<'_>> {
        Some(self.target.node(self.invocation))
    }

    /// `getReceiverType()`.
    pub fn receiver_type(&self) -> Option<BindingRef<'_>> {
        let invocation = self.invocation()?;
        if let Some(expression) = invocation_expression(invocation) {
            return expression.type_binding();
        }
        invocation_binding(invocation).and_then(|m| m.declaring_class())
    }

    /// `importer.addImport(binding, context)`.
    pub fn type_name(&self, binding: BindingRef<'_>, context: &dyn crate::rewrite::import_rewrite::ImportRewriteContext) -> String {
        self.imports.borrow_mut().add_import_binding(binding, context)
    }

    /// The binary names of the types of the target unit (`getAllTypes`).
    pub fn target_type_names(&self) -> Vec<String> {
        self.target
            .all_nodes()
            .filter(|n| n.kind().is_abstract_type_declaration())
            .filter_map(|n| n.binding().and_then(|b| b.binary_name().map(str::to_owned)))
            .collect()
    }
}

// ─── Invocations ─────────────────────────────────────────────────────────────

/// `Invocations.isInvocation`.
fn is_invocation(n: Node<'_>) -> bool {
    matches!(n.kind(), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation | NodeKind::ConstructorInvocation)
}

/// `Invocations.getArguments`.
fn invocation_arguments(n: Node<'_>) -> Vec<Node<'_>> {
    match n.kind() {
        NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation | NodeKind::ConstructorInvocation | NodeKind::SuperConstructorInvocation | NodeKind::ClassInstanceCreation | NodeKind::EnumConstantDeclaration => n.list("arguments"),
        _ => Vec::new(),
    }
}

/// `Invocations.getExpression`.
fn invocation_expression(n: Node<'_>) -> Option<Node<'_>> {
    match n.kind() {
        NodeKind::MethodInvocation | NodeKind::SuperConstructorInvocation | NodeKind::ClassInstanceCreation => n.child("expression"),
        _ => None,
    }
}

/// `Invocations.resolveBinding`.
fn invocation_binding(n: Node<'_>) -> Option<BindingRef<'_>> {
    match n.kind() {
        NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation | NodeKind::ConstructorInvocation | NodeKind::SuperConstructorInvocation | NodeKind::ClassInstanceCreation | NodeKind::EnumConstantDeclaration => n.method_binding(),
        _ => None,
    }
}

// ─── getInlineableMethodNode ─────────────────────────────────────────────────

/// The text of the selection without leading and trailing white space and comments.
fn trimmed_selection(ast: &Ast, start: usize, length: usize) -> (usize, usize) {
    let end = start + length;
    let mut s = start;
    while s < end {
        let c = ast.char_at(s).unwrap_or(0);
        if c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == b'\r' as u16 || c == 0xc {
            s += 1;
        } else if c == b'/' as u16 && ast.char_at(s + 1) == Some(b'*' as u16) {
            let mut e = s + 2;
            while e + 1 < end && !(ast.char_at(e) == Some(b'*' as u16) && ast.char_at(e + 1) == Some(b'/' as u16)) {
                e += 1;
            }
            s = (e + 2).min(end);
        } else if c == b'/' as u16 && ast.char_at(s + 1) == Some(b'/' as u16) {
            while s < end && ast.char_at(s) != Some(b'\n' as u16) {
                s += 1;
            }
        } else {
            break;
        }
    }
    let mut e = end;
    while e > s {
        let c = ast.char_at(e - 1).unwrap_or(0);
        if c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == b'\r' as u16 || c == 0xc {
            e -= 1;
        } else if c == b'/' as u16 && e >= 2 && ast.char_at(e - 2) == Some(b'*' as u16) {
            // a trailing block comment
            let mut b = e - 2;
            while b > s && !(ast.char_at(b - 1) == Some(b'/' as u16) && ast.char_at(b) == Some(b'*' as u16)) {
                b -= 1;
            }
            if b > s {
                e = b - 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    (s, e)
}

/// `NodeFinder.perform(root, start, length, typeRoot)`.
fn node_for_selection<'a>(ast: &'a Ast, start: usize, length: usize) -> Option<Node<'a>> {
    let finder = NodeFinder::new(ast.root(), start, length);
    if let Some(covered) = finder.covered {
        let (s, e) = trimmed_selection(ast, start, length);
        if s == covered.start() && e == covered.end() {
            return Some(covered);
        }
    }
    finder.covering
}

fn inlineable_node(node: Option<Node<'_>>) -> Option<NodeId> {
    let mut node = node?;
    if node.is(NodeKind::SimpleName) {
        let parent = node.parent()?;
        return match (node.location(), parent.kind()) {
            (Some("name"), NodeKind::MethodDeclaration) => Some(parent.id),
            (Some("name"), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation) => Some(parent.id),
            _ => None,
        };
    }
    if node.is(NodeKind::ExpressionStatement) {
        node = node.child("expression")?;
    }
    matches!(node.kind(), NodeKind::MethodDeclaration | NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation | NodeKind::ConstructorInvocation).then_some(node.id)
}

/// `RefactoringAvailabilityTesterCore.getInlineableMethodNode(typeRoot, root, offset, length)`.
pub fn inlineable_method_node(ast: &Ast, offset: usize, length: usize) -> Option<NodeId> {
    inlineable_node(node_for_selection(ast, offset, length)).or_else(|| inlineable_node(NodeFinder::perform(ast.root(), offset, length)))
}

// ─── The refactoring ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    InlineAll,
    InlineSingle,
}

/// `InlineMethodRefactoring`.
pub struct InlineMethod {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    initial_node: NodeId,
    mode: Mode,
    source: Option<SourceProvider>,
    delete_source: bool,
}

impl InlineMethod {
    /// `InlineMethodRefactoring.create(unit, root, selectionStart, selectionLength)`.
    pub async fn create(env: &Env<'_>, ast: &Arc<Ast>, start: usize, length: usize) -> Option<InlineMethod> {
        let target = inlineable_method_node(ast, start, length)?;
        let options = env.options(&ast.uri).await;
        let node = ast.node(target);
        let (mode, source, delete) = if node.is(NodeKind::MethodDeclaration) {
            (Mode::InlineAll, Some(SourceProvider::new(ast.clone(), options.clone(), node)), true)
        } else {
            (Mode::InlineSingle, None, false)
        };
        Some(InlineMethod { ast: ast.clone(), options, initial_node: target, mode, source, delete_source: delete })
    }

    /// `checkInitialConditions(pm)`.
    pub async fn check_initial_conditions(&mut self, env: &Env<'_>) -> Status {
        let mut result = Status::ok();
        if self.source.is_none() {
            let invocation = self.ast.node(self.initial_node);
            if is_invocation(invocation) {
                match self.resolve_source_provider(env, invocation.id).await {
                    Ok(provider) => self.source = Some(provider),
                    Err(status) => {
                        result.merge(status);
                        return result;
                    }
                }
            }
        }
        match self.source.as_mut() {
            Some(source) => result.merge(source.check_activation()),
            None => result.add_fatal(msg("InlineMethodRefactoring_error_noMethodDeclaration")),
        }
        result
    }

    /// `resolveSourceProvider(status, typeRoot, invocation)`.
    async fn resolve_source_provider(&self, env: &Env<'_>, invocation: NodeId) -> Result<SourceProvider, Status> {
        let ast = &self.ast;
        let node = ast.node(invocation);
        let Some(binding) = invocation_binding(node) else {
            return Err(Status::fatal(msg("InlineMethodRefactoring_error_noMethodDeclaration")));
        };
        if let Some(decl) = binding.declaring_node().filter(|d| d.is(NodeKind::MethodDeclaration)) {
            return Ok(SourceProvider::new(ast.clone(), self.options.clone(), decl));
        }
        // The declaration is in another unit.
        let name = match node.kind() {
            NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation => node.child("name"),
            _ => None,
        };
        let position = name.map(|n| ast.position(n.start())).unwrap_or_else(|| ast.position(node.start()));
        let uri = Url::parse(&ast.uri).map_err(|_| Status::fatal(msg("InlineMethodRefactoring_error_noMethodDeclaration")))?;
        let locations = crate::features::navigation::definition(env.dispatcher, &uri, position).await.unwrap_or_default();
        for location in locations {
            if crate::classfile::is_class_file_uri(&location.uri) {
                let label = format!("{}({})", binding.name(), binding.parameter_types().iter().map(|t| t.name().to_owned()).collect::<Vec<_>>().join(", "));
                return Err(Status::fatal(crate::correction::messages::format(msg("InlineMethodRefactoring_error_classFile"), &[&label])));
            }
            let Ok(other) = crate::semantic_ast::fetch(env.dispatcher, &location.uri).await else { continue };
            let Some(offset) = other.offset_of(location.range.start) else { continue };
            let Some(found) = NodeFinder::perform(other.root(), offset, 0) else { continue };
            let decl = std::iter::once(found).chain(found.ancestors()).find(|n| n.is(NodeKind::MethodDeclaration));
            if let Some(decl) = decl {
                let options = env.options(&other.uri).await;
                return Ok(SourceProvider::new(other.clone(), options, decl));
            }
        }
        Err(Status::fatal(msg("InlineMethodRefactoring_error_noMethodDeclaration")))
    }

    /// The affected units of the target provider.
    async fn affected_units(&self, env: &Env<'_>, source: &SourceProvider) -> Vec<Arc<Ast>> {
        if self.mode == Mode::InlineSingle {
            return vec![self.ast.clone()];
        }
        let decl = source.declaration();
        let mut units: Vec<Arc<Ast>> = Vec::new();
        let local_type = decl.binding().and_then(|b| b.declaring_class()).is_some_and(|c| c.is_local() || c.is_anonymous());
        if local_type {
            return vec![source.ast.clone()];
        }
        let (Some(name), Ok(uri)) = (decl.child("name"), Url::parse(&source.ast.uri)) else { return units };
        let Some(locations) = crate::features::navigation::references(env.dispatcher, &uri, source.ast.position(name.start()), false).await else { return units };
        for location in locations {
            let target = if location.uri.as_str() == source.ast.uri {
                source.ast.clone()
            } else if location.uri.as_str() == self.ast.uri {
                self.ast.clone()
            } else {
                match crate::semantic_ast::fetch(env.dispatcher, &location.uri).await {
                    Ok(a) => a,
                    Err(_) => continue,
                }
            };
            if !units.iter().any(|u| u.uri == target.uri) {
                units.push(target);
            }
        }
        units
    }

    /// `checkFinalConditions` + `createChange`.
    pub async fn create_changes(&mut self, env: &Env<'_>) -> (Status, Vec<CuChange>) {
        let mut result = Status::ok();
        let Some(mut source) = self.source.take() else { return (Status::fatal(msg("InlineMethodRefactoring_error_noMethodDeclaration")), Vec::new()) };
        source.initialize();
        let units = self.affected_units(env, &source).await;
        check_overridden(env, &source, &mut result).await;
        let status_severity = if self.mode == Mode::InlineSingle { severity::FATAL } else { severity::ERROR };
        let single = (self.mode == Mode::InlineSingle).then_some(self.initial_node);
        let mut changes: Vec<CuChange> = Vec::new();
        for ast in units {
            let options = env.options(&ast.uri).await;
            let bodies = invocation_bodies(&ast, &source, single);
            if bodies.is_empty() {
                continue;
            }
            let mut inliner = CallInliner::new(ast.clone(), options.clone(), &mut source);
            let mut added = false;
            for (body, invocations) in bodies {
                inliner.initialize_body(body);
                let mut nested = Status::ok();
                let invocations = remove_nested_calls(&mut nested, &ast, invocations);
                for invocation in invocations {
                    result.merge(inliner.initialize_invocation(invocation, status_severity));
                    if result.has_fatal_error() {
                        break;
                    }
                    if result.severity() < status_severity {
                        added = true;
                        result.merge(inliner.perform());
                    } else {
                        self.delete_source = false;
                    }
                }
                if !nested.is_ok() {
                    result.merge(nested);
                    self.delete_source = false;
                }
                if result.has_fatal_error() {
                    break;
                }
            }
            if added {
                changes.push(inliner.into_change());
            }
            if result.has_fatal_error() {
                break;
            }
        }
        if result.has_fatal_error() {
            self.source = Some(source);
            return (result, Vec::new());
        }
        if self.delete_source && self.mode == Mode::InlineAll {
            if let Some(tree) = delete_edit(env, &source).await {
                match changes.iter_mut().find(|c| c.ast.uri == source.ast.uri) {
                    Some(change) => change.edits = Some(tree),
                    None => changes.push(CuChange::edits(source.ast.clone(), tree)),
                }
            }
        }
        self.source = Some(source);
        (result, changes)
    }
}

/// `InlineMethodRefactoring.checkOverridden(status, pm)`.
async fn check_overridden(env: &Env<'_>, source: &SourceProvider, status: &mut Status) {
    use super::make_static::{all_subtypes, all_supertypes, is_similar};
    use crate::semantic_ast::modifier;
    let Some(method) = source.ast.node(source.decl).binding() else { return };
    let Some(declaring) = method.declaring_class().filter(|_| method.modifiers() & modifier::PRIVATE == 0) else { return };
    let mut check = |t: BindingRef<'_>, key: &str| {
        if t.declared_methods().unwrap_or_default().iter().any(|m| !m.is_constructor() && is_similar(*m, method)) {
            let mut label = t.name().to_owned();
            let parameters: Vec<&str> = t.type_declaration().unwrap_or(t).type_parameters().iter().map(|p| p.name()).collect();
            if !parameters.is_empty() && !label.contains('<') {
                label = format!("{label}<{}>", parameters.join(", "));
            }
            status.add_error(crate::correction::messages::format(msg(key), &[&label]));
        }
    };
    for (unit, id) in all_subtypes(env, &source.ast, declaring).await {
        if let Some(t) = unit.node(id).binding() {
            check(t, "InlineMethodRefactoring_checking_overridden_error");
        }
    }
    let (interfaces, classes): (Vec<_>, Vec<_>) = all_supertypes(declaring).into_iter().partition(|t| t.is_interface());
    classes.into_iter().for_each(|t| check(t, "InlineMethodRefactoring_checking_overrides_error"));
    interfaces.into_iter().for_each(|t| check(t, "InlineMethodRefactoring_checking_implements_error"));
}

/// `SourceProvider.getDeleteEdit()`.
async fn delete_edit(env: &Env<'_>, source: &SourceProvider) -> Option<crate::rewrite::text_edit::EditTree> {
    let mut rewrite = ASTRewrite::new(source.ast.clone());
    rewrite.remove(RNode::Orig(source.decl));
    let options = env.options(&source.ast.uri).await;
    crate::rewrite::formatter::rewrite_with_bridge(&rewrite, &options, env.dispatcher).await.ok()
}

/// `removeNestedCalls(status, unit, invocations)`.
fn remove_nested_calls(status: &mut Status, ast: &Arc<Ast>, invocations: Vec<NodeId>) -> Vec<NodeId> {
    if invocations.len() <= 1 {
        return invocations;
    }
    let parents: Vec<Option<Node<'_>>> = invocations.iter().map(|i| ast.node(*i).parent()).collect();
    let mut keep = vec![true; invocations.len()];
    for (index, invocation) in invocations.iter().enumerate() {
        for parent in &parents {
            let mut p = *parent;
            while let Some(n) = p {
                if n.id == *invocation {
                    status.add_error(msg("InlineMethodRefactoring_nestedInvocation"));
                    keep[index] = false;
                }
                p = n.parent();
            }
        }
    }
    invocations.into_iter().zip(keep).filter_map(|(i, k)| k.then_some(i)).collect()
}

// ─── InvocationFinder ────────────────────────────────────────────────────────

/// The body declarations of `ast` with the invocations of the inlined method
/// (`TargetProvider.InvocationFinder`).
fn invocation_bodies(ast: &Arc<Ast>, source: &SourceProvider, single: Option<NodeId>) -> Vec<(NodeId, Vec<NodeId>)> {
    if let Some(invocation) = single {
        let node = ast.node(invocation);
        return node.ancestors().find(|a| a.kind().is_body_declaration()).map(|b| vec![(b.id, vec![invocation])]).unwrap_or_default();
    }
    let Some(key) = source.declaration().binding().map(|b| b.method_declaration().unwrap_or(b).key().to_owned()) else { return Vec::new() };
    struct Finder<'k> {
        key: &'k str,
        current: Option<usize>,
        stack: Vec<Option<usize>>,
        bodies: Vec<(NodeId, Vec<NodeId>)>,
    }
    impl Finder<'_> {
        fn matches(&self, binding: Option<BindingRef<'_>>) -> bool {
            binding.is_some_and(|b| b.is_method() && b.method_declaration().unwrap_or(b).key() == self.key)
        }
        fn add(&mut self, n: Node<'_>) {
            if let Some(i) = self.current {
                self.bodies[i].1.push(n.id);
            }
        }
    }
    impl<'a> Visitor<'a> for Finder<'_> {
        fn pre_visit(&mut self, n: Node<'a>) -> bool {
            !n.is(NodeKind::Javadoc)
        }

        fn visit(&mut self, n: Node<'a>) -> bool {
            match n.kind() {
                NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::RecordDeclaration => {
                    self.stack.push(self.current);
                    self.current = None;
                }
                NodeKind::EnumConstantDeclaration | NodeKind::FieldDeclaration | NodeKind::MethodDeclaration | NodeKind::Initializer => {
                    self.stack.push(self.current);
                    self.bodies.push((n.id, Vec::new()));
                    self.current = Some(self.bodies.len() - 1);
                }
                NodeKind::MethodInvocation => {
                    if n.type_binding().is_some() && self.matches(n.method_binding()) {
                        self.add(n);
                    }
                }
                NodeKind::SuperMethodInvocation => {
                    if self.matches(n.child("name").and_then(|x| x.binding())) {
                        self.add(n);
                    }
                }
                NodeKind::ConstructorInvocation | NodeKind::ClassInstanceCreation => {
                    if self.matches(n.method_binding()) {
                        self.add(n);
                    }
                }
                k if k.is_method_reference() => {
                    if n.type_binding().is_some() && self.matches(n.method_binding()) {
                        self.add(n);
                    }
                }
                _ => {}
            }
            true
        }

        fn end_visit(&mut self, n: Node<'a>) {
            if matches!(
                n.kind(),
                NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::RecordDeclaration | NodeKind::EnumConstantDeclaration | NodeKind::FieldDeclaration | NodeKind::MethodDeclaration | NodeKind::Initializer
            ) {
                self.current = self.stack.pop().flatten();
            }
        }
    }
    let mut finder = Finder { key: &key, current: None, stack: Vec::new(), bodies: Vec::new() };
    accept(ast.root(), &mut finder);
    finder.bodies.into_iter().filter(|(_, invocations)| !invocations.is_empty()).collect()
}

// ─── CallInliner ─────────────────────────────────────────────────────────────

/// `CallInliner`: inlines the calls of one unit.
struct CallInliner<'s> {
    target: Arc<Ast>,
    options: BTreeMap<String, String>,
    source: &'s mut SourceProvider,
    rewrite: ASTRewrite,
    imports: RefCell<ImportRewrite>,
    remover: super::import_remover::ImportRemover,
    // per body
    body: NodeId,
    scopes: Scopes,
    root_scope: usize,
    number_of_locals: i32,
    // per invocation
    invocation: NodeId,
    locals: Vec<RNode>,
    arguments: Vec<Argument>,
    receiver: Option<String>,
    receiver_is_static: bool,
    call_mode: NodeKind,
    target_node: Option<NodeId>,
    field_initializer: bool,
    invocation_scope: usize,
    flow_context: Option<FlowContext>,
    flow_info: Option<FlowRef>,
    needs_statement: bool,
    list_parent: Option<(RNode, &'static str)>,
    insert_before: Option<RNode>,
    block: Option<RNode>,
}

impl<'s> CallInliner<'s> {
    fn new(target: Arc<Ast>, options: BTreeMap<String, String>, source: &'s mut SourceProvider) -> Self {
        let imports = ImportRewrite::create_for_corrections(target.clone(), &options);
        // `new NoCommentSourceRangeComputer()`
        let mut rewrite = ASTRewrite::new(target.clone());
        rewrite.set_no_comment_source_ranges();
        CallInliner {
            rewrite,
            target,
            options,
            source,
            imports: RefCell::new(imports),
            remover: Default::default(),
            body: NodeId(0),
            scopes: Scopes::default(),
            root_scope: 0,
            number_of_locals: 0,
            invocation: NodeId(0),
            locals: Vec::new(),
            arguments: Vec::new(),
            receiver: None,
            receiver_is_static: false,
            call_mode: NodeKind::Unknown,
            target_node: None,
            field_initializer: false,
            invocation_scope: 0,
            flow_context: None,
            flow_info: None,
            needs_statement: false,
            list_parent: None,
            insert_before: None,
            block: None,
        }
    }

    /// The change of the unit (`getModifications` + `getImportEdit`).
    fn into_change(self) -> CuChange {
        let mut imports = self.imports.into_inner();
        // Imports of types of the unit itself are not needed.
        let own: Vec<String> = self
            .target
            .all_nodes()
            .filter(|n| n.kind().is_abstract_type_declaration())
            .filter_map(|n| n.binding().map(|b| b.qualified_name().to_owned()))
            .collect();
        for added in imports.added_imports() {
            if own.iter().any(|t| added.starts_with(t.as_str())) {
                imports.remove_import(&added);
            }
        }
        let _ = self.remover;
        CuChange::rewrite(self.rewrite).with_imports(imports)
    }

    fn invocation_node(&self) -> Node<'_> {
        self.target.node(self.invocation)
    }

    /// `initialize(BodyDeclaration)`.
    fn initialize_body(&mut self, body: NodeId) {
        self.body = body;
        let target = self.target.clone();
        let node = target.node(body);
        let ignore = self.source.declaration().binding().map(|b| b.key().to_owned());
        let (scopes, root) = Scopes::perform(node, ignore.as_deref());
        self.scopes = scopes;
        self.root_scope = root;
        self.number_of_locals = 0;
        if matches!(node.kind(), NodeKind::MethodDeclaration | NodeKind::Initializer) {
            self.number_of_locals = flow::local_variable_index(node);
        }
    }

    /// `initialize(invocation, severity)`.
    fn initialize_invocation(&mut self, invocation: NodeId, severity: i32) -> Status {
        let mut result = Status::ok();
        self.invocation = invocation;
        self.locals.clear();
        self.block = None;
        self.check_method_declaration(&mut result, severity);
        if result.severity() >= severity {
            return result;
        }
        self.check_inlining_to_static(&mut result, severity);
        self.initialize_rewrite_state();
        self.initialize_target_node();
        self.flow_analysis();
        self.call_mode = self.target_node_kind();
        self.compute_real_arguments();
        self.compute_receiver();
        self.check_invocation_context(&mut result, severity);
        self.check_access_compatibility(&mut result, severity);
        result
    }

    fn target_node_kind(&self) -> NodeKind {
        let target = self.target.clone();
        match self.target_node {
            Some(id) => target.node(id).kind(),
            None => NodeKind::Unknown,
        }
    }

    fn check_method_declaration(&self, result: &mut Status, severity: i32) {
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        let declaration = self.source.declaration();
        if !invocation.is(NodeKind::ConstructorInvocation) && declaration.flag("constructor") {
            result.add_entry(severity, msg("CallInliner_constructors"), 0);
        }
        if self.source.has_super_method_invocation && invocation.is(NodeKind::MethodInvocation) {
            if invocation.child("expression").is_some_and(|e| e.is(NodeKind::ThisExpression)) {
                result.add_entry(severity, msg("CallInliner_super_into_this_expression"), 0);
            }
        }
    }

    fn check_inlining_to_static(&self, result: &mut Status, severity: i32) {
        if !self.source.is_static() {
            let target = self.target.clone();
            let invocation = target.node(self.invocation);
            let method = invocation.ancestors().find(|a| a.is(NodeKind::MethodDeclaration));
            if let Some(method) = method {
                if method.modifiers() & modifier::STATIC != 0 && (self.source.has_super_method_invocation || self.source.has_super_field_access) {
                    result.add_entry(severity, msg("CallInliner_incompatible_super_call_for_static_method"), 0);
                }
            }
        }
    }

    fn initialize_rewrite_state(&mut self) {
        self.field_initializer = false;
        let mut parent = self.invocation_node().parent();
        while let Some(p) = parent {
            if p.is(NodeKind::FieldDeclaration) {
                self.field_initializer = true;
                return;
            } else if p.is(NodeKind::Block) {
                return;
            }
            parent = p.parent();
        }
    }

    fn initialize_target_node(&mut self) {
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        self.target_node = Some(match invocation.parent() {
            Some(p) if matches!(p.kind(), NodeKind::ExpressionStatement | NodeKind::ReturnStatement | NodeKind::YieldStatement) => p.id,
            _ => invocation.id,
        });
    }

    fn flow_analysis(&mut self) {
        let target = self.target.clone();
        let target_node = target.node(self.target_node.expect("target node"));
        let root = self.root_scope;
        let scope = self.scopes.find_scope(root, target_node.start(), target_node.length()).unwrap_or(root);
        self.invocation_scope = scope;
        self.scopes.set_cursor(scope, target_node.start());
        let mut context = FlowContext::new(0, self.number_of_locals + 1);
        context.set_consider_access_mode(true);
        context.set_compute_mode(ComputeMode::Arguments);
        let invocation = target.node(self.invocation);
        let selection = Selection::from_start_length(invocation.start(), invocation.length());
        let body = target.node(self.body);
        self.flow_info = if matches!(body.kind(), NodeKind::Initializer | NodeKind::FieldDeclaration | NodeKind::MethodDeclaration | NodeKind::EnumConstantDeclaration) {
            FlowAnalyzer::input(&context, selection, true, body)
        } else {
            None
        };
        self.flow_context = Some(context);
    }

    // ── Checks ──────────────────────────────────────────────────────────────

    fn check_invocation_context(&self, result: &mut Status, severity: i32) {
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        if invocation.is(NodeKind::MethodInvocation) && invocation.type_binding().is_none() {
            result.add_entry(severity, msg("CallInliner_receiver_type"), 0);
            return;
        }
        let Some(target_node) = self.target_node.map(|id| target.node(id)) else { return };
        match target_node.kind() {
            NodeKind::ExpressionStatement => {
                if self.source.interrupted_execution_flow {
                    result.add_entry(severity, msg("CallInliner_execution_flow"), 0);
                }
            }
            NodeKind::MethodInvocation => {
                let Some(parent) = target_node.parent() else { return };
                if parent.is(NodeKind::ReturnStatement) {
                    // support inlining even if the execution flow is interrupted
                    return;
                }
                if self.source.interrupted_execution_flow {
                    result.add_entry(severity, msg("CallInliner_execution_flow"), 0);
                    return;
                }
                if parent.is(NodeKind::Assignment) || is_single_declaration(parent) || parent.is(NodeKind::LambdaExpression) {
                    // we support inlining expression in assignment and initializers as long as the execution flow isn't interrupted.
                    return;
                }
                let is_field_declaration = invocation.ancestors().any(|a| a.is(NodeKind::FieldDeclaration));
                if !self.source.is_simple_function() {
                    if is_multi_declaration_fragment(parent) {
                        result.add_entry(severity, msg("CallInliner_multiDeclaration"), 0);
                    } else if is_field_declaration {
                        result.add_entry(severity, msg("CallInliner_field_initializer_simple"), 0);
                    } else {
                        result.add_entry(severity, msg("CallInliner_simple_functions"), 0);
                    }
                    return;
                }
                if is_field_declaration {
                    for i in 0..self.arguments.len() {
                        if self.source.parameters.get(i).is_some_and(|p| p.is_write()) {
                            result.add_entry(severity, msg("CallInliner_field_initialize_write_parameter"), 0);
                            return;
                        }
                    }
                    if !self.locals.is_empty() {
                        result.add_entry(severity, msg("CallInliner_field_initialize_new_local"), 0);
                        return;
                    }
                    let fragment = invocation.ancestors().find(|a| a.is(NodeKind::VariableDeclarationFragment));
                    if let Some(key) = fragment.and_then(|f| f.child("name")).and_then(|n| n.binding()).map(|b| b.key().to_owned()) {
                        if self.source.is_variable_referenced(&key) {
                            result.add_entry(severity, msg("CallInliner_field_initialize_self_reference"), 0);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn check_access_compatibility(&self, result: &mut Status, _severity: i32) {
        let target = self.target.clone();
        if let Some(node) = self.target_node.map(|id| target.node(id)) {
            result.merge(self.source.check_access_compatible(node));
        }
    }

    // ── Arguments and receiver ──────────────────────────────────────────────

    fn can_inline(&self, expression: Node<'_>, parameter: &source::ParameterData) -> bool {
        let access_mode = parameter.simplified_access_mode();
        match expression.kind() {
            NodeKind::SimpleName | NodeKind::FieldAccess | NodeKind::SuperFieldAccess => {
                let name = if expression.is(NodeKind::SimpleName) { expression } else { match expression.child("name") { Some(n) => n, None => return false } };
                match name.binding().filter(|b| b.is_variable()) {
                    Some(binding) => {
                        if parameter.is_final && binding.modifiers() & modifier::FINAL == 0 {
                            return false;
                        }
                        if access_mode == flow::READ || access_mode == flow::UNUSED {
                            return true;
                        }
                        // from now on we only have write accesses.
                        if binding.is_field() {
                            return false;
                        }
                        match (&self.flow_info, &self.flow_context) {
                            (Some(info), Some(context)) => info.borrow().has_access_mode(context, binding.id, flow::UNUSED | flow::WRITE),
                            _ => false,
                        }
                    }
                    None => false,
                }
            }
            NodeKind::ThisExpression => access_mode == flow::READ || access_mode == flow::UNUSED,
            _ => {
                if access_mode == flow::WRITE {
                    return false;
                }
                if access_mode == flow::UNUSED {
                    return true;
                }
                if is_literal(expression) {
                    return true;
                }
                parameter.number_of_accesses() <= 1
            }
        }
    }

    /// `crossCheckArguments(arguments)`.
    fn cross_check_arguments(arguments: &[Node<'_>]) -> Vec<NodeId> {
        let mut assigned: Vec<String> = Vec::new();
        let mut result: Vec<NodeId> = Vec::new();
        for expression in arguments {
            for n in expression.descendants() {
                if n.is(NodeKind::Assignment) {
                    if let Some(lhs) = n.child("leftHandSide").filter(|l| l.kind().is_name()) {
                        if let Some(b) = lhs.binding().filter(|b| b.is_variable()) {
                            assigned.push(b.key().to_owned());
                            if !result.contains(&expression.id) {
                                result.push(expression.id);
                            }
                        }
                    }
                }
            }
        }
        for expression in arguments {
            if result.contains(&expression.id) {
                continue;
            }
            let uses_assigned = expression.descendants().any(|n| n.kind().is_name() && n.binding().is_some_and(|b| assigned.iter().any(|a| a == b.key())));
            if uses_assigned {
                result.push(expression.id);
            }
        }
        // if there is only 1 argument that has assignment and no others use it, there is no issue
        if result.len() == 1 {
            return Vec::new();
        }
        result
    }

    fn needs_vararg_boxing(&self, arguments: &[Node<'_>]) -> bool {
        if !self.source.is_varargs() {
            return false;
        }
        let index = self.source.vararg_index();
        if index >= arguments.len() {
            return true;
        }
        if index == arguments.len() - 1 {
            return match arguments[index].type_binding() {
                None => false,
                Some(t) => !t.is_array() && !t.is_null_type(),
            };
        }
        true
    }

    /// `createLocalDeclaration(type, name, initializer)`.
    fn create_local_declaration(&mut self, type_binding: Option<BindingRef<'_>>, name: &str, initializer: RNode) -> RNode {
        let target = self.target.clone();
        let target_node = self.target_node.map(|id| target.node(id)).unwrap_or(target.root());
        let type_name = match type_binding {
            Some(b) if b.ast.uri == target.uri => {
                let context = import_context(&target, target_node, &self.options);
                self.imports.borrow_mut().add_import_binding(b, &context)
            }
            Some(b) => super::change_signature::TypeExpr::from_binding(b).render(&mut self.imports.borrow_mut(), false),
            None => "Object".to_owned(),
        };
        let rw = &mut self.rewrite;
        let typ = rw.create_string_placeholder(&type_name, NodeKind::SimpleType);
        let fragment = rw.new_variable_declaration_fragment(name, Some(initializer));
        let statement = rw.new_node(NodeKind::VariableDeclarationStatement);
        rw.put_child(statement, "type", typ);
        rw.put_list(statement, "fragments", vec![fragment]);
        statement
    }

    fn compute_real_arguments(&mut self) {
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        let arguments = invocation_arguments(invocation);
        let can_not_inline = Self::cross_check_arguments(&arguments);
        let needs_boxing = self.needs_vararg_boxing(&arguments);
        let vararg_index = self.source.vararg_index();
        let count = if needs_boxing { vararg_index } else { arguments.len() };
        let mut real: Vec<Argument> = Vec::new();
        let source = self.source.ast.clone();
        let decl = source.node(self.source.decl);
        let parameter_nodes = decl.list("parameters");
        for i in 0..count {
            let Some(expression) = arguments.get(i).copied() else { continue };
            let Some(parameter) = self.source.parameters.get(i).cloned() else { continue };
            if self.can_inline(expression, &parameter) && !can_not_inline.contains(&expression.id) {
                real.push(Argument::Expression(target.clone(), expression.id));
            } else {
                let name = self.scopes.create_name(self.invocation_scope, &parameter.name, true);
                real.push(Argument::Name(name.clone()));
                let initializer = self.rewrite.create_copy_target(expression.id);
                let type_binding = parameter_nodes.get(i).and_then(|p| p.child("name")).and_then(|n| n.binding()).and_then(|b| b.var_type());
                let declaration = self.create_local_declaration(type_binding, &name, initializer);
                if parameter.is_final {
                    let m = self.rewrite.new_modifiers(modifier::FINAL);
                    self.rewrite.put_list(declaration, "modifiers", m);
                }
                self.locals.push(declaration);
            }
        }
        if needs_boxing {
            if let Some(parameter) = self.source.parameters.get(vararg_index).cloned() {
                let name = self.scopes.create_name(self.invocation_scope, &parameter.name, true);
                real.push(Argument::Name(name.clone()));
                let type_binding = parameter_nodes.get(vararg_index).and_then(|p| p.child("name")).and_then(|n| n.binding()).and_then(|b| b.var_type());
                let type_name = match type_binding {
                    Some(b) => super::change_signature::TypeExpr::from_binding(b).render(&mut self.imports.borrow_mut(), false),
                    None => "Object[]".to_owned(),
                };
                let mut elements = Vec::new();
                for a in arguments.iter().skip(vararg_index) {
                    elements.push(self.rewrite.create_copy_target(a.id));
                }
                let rw = &mut self.rewrite;
                let initializer = rw.new_node(NodeKind::ArrayInitializer);
                rw.put_list(initializer, "expressions", elements);
                let typ = rw.create_string_placeholder(&type_name, NodeKind::SimpleType);
                let fragment = rw.new_variable_declaration_fragment(&name, Some(initializer));
                let statement = rw.new_node(NodeKind::VariableDeclarationStatement);
                rw.put_child(statement, "type", typ);
                rw.put_list(statement, "fragments", vec![fragment]);
                self.locals.push(statement);
            }
        }
        self.arguments = real;
    }

    fn compute_receiver(&mut self) {
        self.receiver = None;
        self.receiver_is_static = false;
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        let Some(receiver) = invocation_expression(invocation) else { return };
        let is_name = receiver.kind().is_name();
        if is_name {
            self.receiver_is_static = receiver.binding().is_some_and(|b| b.is_type());
        }
        if is_literal(receiver) || is_name || receiver.is(NodeKind::ThisExpression) {
            self.receiver = Some(receiver.source_text());
            return;
        }
        match self.source.receivers_to_be_updated() {
            0 => {
                let name = self.scopes.create_name(self.invocation_scope, "r", true);
                let copy = self.rewrite.create_copy_target(receiver.id);
                let declaration = self.create_local_declaration(receiver.type_binding(), &name, copy);
                self.locals.push(declaration);
            }
            1 => self.receiver = Some(receiver.source_text()),
            _ => {
                let local = self.scopes.create_name(self.invocation_scope, "r", true);
                let copy = self.rewrite.create_copy_target(receiver.id);
                let declaration = self.create_local_declaration(receiver.type_binding(), &local, copy);
                self.locals.push(declaration);
                self.receiver = Some(local);
            }
        }
    }

    // ── Insertion point ─────────────────────────────────────────────────────

    /// `initializeInsertionPoint(nos)`.
    fn initialize_insertion_point(&mut self, nos: usize) {
        self.needs_statement = false;
        self.list_parent = None;
        self.insert_before = None;
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        let parent_statement = if invocation.kind().is_statement() { Some(invocation) } else { invocation.ancestors().find(|a| a.kind().is_statement()) };
        let Some(parent_statement) = parent_statement else { return };
        let Some(container) = parent_statement.parent() else { return };
        match container.kind() {
            NodeKind::Block => {
                self.list_parent = Some((RNode::Orig(container.id), "statements"));
                self.insert_before = Some(RNode::Orig(parent_statement.id));
            }
            NodeKind::SwitchStatement | NodeKind::SwitchExpression => {
                self.list_parent = Some((RNode::Orig(container.id), "statements"));
                self.insert_before = Some(RNode::Orig(parent_statement.id));
            }
            kind => {
                let control = matches!(kind, NodeKind::IfStatement | NodeKind::ForStatement | NodeKind::EnhancedForStatement | NodeKind::WhileStatement | NodeKind::DoStatement);
                if control || kind == NodeKind::LabeledStatement {
                    self.needs_statement = true;
                    if nos > 1 || self.needs_block_around_dangling_if() {
                        let current = match kind {
                            NodeKind::LabeledStatement | NodeKind::ForStatement | NodeKind::EnhancedForStatement | NodeKind::WhileStatement | NodeKind::DoStatement => container.child("body"),
                            _ => {
                                let then_part = container.child("thenStatement");
                                let target_node = self.target_node.map(|id| target.node(id));
                                match (then_part, target_node) {
                                    (Some(t), Some(tn)) if tn.id == t.id || t.is_ancestor_or_self_of(tn) => Some(t),
                                    _ => container.child("elseStatement"),
                                }
                            }
                        };
                        let Some(current) = current else { return };
                        let block = self.rewrite.new_block(Vec::new());
                        self.rewrite.replace(RNode::Orig(current.id), Some(block));
                        self.list_parent = Some((block, "statements"));
                        self.insert_before = None;
                        // The method to be inlined is not the body of the control statement.
                        if Some(current.id) != self.target_node {
                            let copy = self.rewrite.create_copy_target(current.id);
                            self.rewrite.list_insert_last(block, "statements", copy);
                        } else {
                            // We can't replace a copy with something else. So we have to insert all statements to be inlined.
                            self.target_node = None;
                        }
                    }
                }
            }
        }
    }

    fn needs_block_around_dangling_if(&self) -> bool {
        let target = self.target.clone();
        let Some(target_node) = self.target_node.map(|id| target.node(id)) else { return false };
        target_node.location_is("thenStatement") && target_node.parent().is_some_and(|p| p.child("elseStatement").is_some()) && self.source.is_dangling_if()
    }

    fn insert_statement(&mut self, node: RNode) {
        let Some((parent, prop)) = self.list_parent else { return };
        match self.insert_before {
            Some(before) => self.rewrite.list_insert_before(parent, prop, node, before),
            None => self.rewrite.list_insert_last(parent, prop, node),
        }
    }

    // ── perform ─────────────────────────────────────────────────────────────

    /// `perform(textEditGroup)`.
    fn perform(&mut self) -> Status {
        let mut result = Status::ok();
        let mut context = CallContext {
            target: self.target.clone(),
            invocation: self.invocation,
            scope: self.invocation_scope,
            scopes: &mut self.scopes,
            call_mode: self.call_mode,
            imports: &self.imports,
            arguments: self.arguments.clone(),
            receiver: self.receiver.clone(),
            receiver_is_static: self.receiver_is_static,
        };
        let mut blocks = self.source.get_code_blocks(&mut context);
        if !self.field_initializer {
            let count = self.source.number_of_statements() + self.locals.len();
            self.initialize_insertion_point(count);
        }
        self.add_new_locals();
        // an implicit yield statement of a switch expression
        if self.call_mode == NodeKind::YieldStatement && self.block.is_none() {
            let target = self.target.clone();
            if let Some(t) = self.target_node.map(|id| target.node(id)) {
                if t.is(NodeKind::YieldStatement) && !t.flag("explicit") {
                    if let Some(first) = blocks.first_mut() {
                        if let Some(rest) = first.strip_prefix("yield ") {
                            *first = rest.to_owned();
                        }
                    }
                }
            }
        }
        self.replace_call(&mut result, &blocks);
        result
    }

    /// `addNewLocals(textEditGroup)`.
    fn add_new_locals(&mut self) {
        self.block = None;
        if self.locals.is_empty() {
            return;
        }
        let locals = std::mem::take(&mut self.locals);
        if self.need_to_create_block_statement() {
            let block = self.rewrite.new_block(locals);
            if let Some(t) = self.target_node {
                self.rewrite.replace(RNode::Orig(t), Some(block));
            }
            self.block = Some(block);
        } else {
            for local in locals {
                self.insert_statement(local);
            }
        }
    }

    fn need_to_create_block_statement(&self) -> bool {
        if self.call_mode != NodeKind::YieldStatement {
            return false;
        }
        let target = self.target.clone();
        let Some(t) = self.target_node.map(|id| target.node(id)).filter(|t| t.is(NodeKind::YieldStatement)) else { return false };
        let mut parent = Some(t);
        while let Some(p) = parent {
            if p.is(NodeKind::SwitchExpression) {
                return true;
            }
            if p.is(NodeKind::Block) {
                break;
            }
            parent = p.parent();
        }
        false
    }

    fn replace_call(&mut self, status: &mut Status, blocks: &[String]) {
        let target = self.target.clone();
        let target_node = self.target_node.map(|id| target.node(id));
        let in_lambda_body = target_node.is_some_and(|t| t.location_is("body") && t.parent().is_some_and(|p| p.is(NodeKind::LambdaExpression)));
        // Inline empty body
        if blocks.is_empty() && target_node.is_some() {
            let t = target_node.unwrap();
            if self.needs_statement {
                let empty = self.rewrite.new_node(NodeKind::EmptyStatement);
                self.rewrite.replace(RNode::Orig(t.id), Some(empty));
            } else if in_lambda_body {
                let node = self.rewrite.create_string_placeholder("{}", NodeKind::Block);
                self.rewrite.replace(RNode::Orig(t.id), Some(node));
            } else if t.kind().is_method_reference() {
                if let Some(binding) = t.method_binding() {
                    let text = format!("({}) -> {{}}", binding.data().parameter_names.join(", "));
                    let node = self.rewrite.create_string_placeholder(&text, NodeKind::LambdaExpression);
                    self.rewrite.replace(RNode::Orig(t.id), Some(node));
                }
            } else {
                self.rewrite.remove(RNode::Orig(t.id));
            }
            return;
        }
        if blocks.is_empty() {
            return;
        }
        if let Some(t) = target_node.filter(|t| t.kind().is_method_reference()) {
            self.replace_method_reference(status, t, blocks);
            return;
        }
        if let Some(t) = target_node.filter(|_| in_lambda_body) {
            let all_blocks: String = blocks.concat();
            let lines = java_split_str(&all_blocks, "\n");
            let mut builder = String::from("{");
            let mut separator = if lines.len() == 1 { "" } else { "\n\t" };
            for line in &lines {
                builder.push_str(separator);
                builder.push_str(line);
                separator = "\n\t";
            }
            builder.push_str(if lines.len() == 1 { "" } else { "\n" });
            builder.push('}');
            let node = self.rewrite.create_string_placeholder(&builder, NodeKind::Block);
            self.rewrite.replace(RNode::Orig(t.id), Some(node));
            return;
        }
        let mut node: Option<RNode> = None;
        for block in &blocks[..blocks.len() - 1] {
            let statement = self.rewrite.create_string_placeholder(block, NodeKind::ReturnStatement);
            self.insert_statement(statement);
        }
        let block = blocks[blocks.len() - 1].clone();
        let target_node = self.target_node.map(|id| target.node(id));
        let invocation = target.node(self.invocation);
        if self.call_mode == NodeKind::ExpressionStatement && self.source.has_return_value() {
            if self.source.must_eval_returned_expression {
                if self.source.return_value_needs_local_variable {
                    let binding = invocation_binding(invocation).and_then(|b| b.return_type());
                    let name = self.scopes.create_name(self.invocation_scope, &self.source.method_name(), true);
                    let initializer = self.rewrite.create_string_placeholder(&block, NodeKind::MethodInvocation);
                    node = Some(self.create_local_declaration(binding, &name, initializer));
                } else {
                    let expression = self.rewrite.create_string_placeholder(&block, NodeKind::MethodInvocation);
                    node = Some(self.rewrite.new_expression_statement(expression));
                }
                if self.source.is_synchronized() {
                    node = node.and_then(|n| self.create_sync_block(n, status));
                }
            } else {
                node = None;
            }
        } else if target_node.is_some_and(|t| t.kind().is_expression()) {
            let target_node = target_node.unwrap();
            if self.source.is_synchronized() {
                status.add_warning(msg("CallInliner_cannot_synchronize_error"));
            }
            let segments = java_split(&block, ';');
            let mut needs_method_invocation = true;
            if segments.len() == 2 && !segments[1].trim().is_empty() {
                if let Some(statement) = target_node.ancestors().find(|a| a.kind().is_statement()) {
                    let start = statement.start();
                    let text = statement.source_text();
                    let expression_offset = target_node.start() - start;
                    let mut new_statement = text[..byte_offset(&text, expression_offset)].to_owned();
                    new_statement.push_str(&segments[0]);
                    new_statement.push_str(&text[byte_offset(&text, expression_offset + target_node.length())..]);
                    new_statement.push(' ');
                    new_statement.push_str(segments[1].trim());
                    self.target_node = Some(statement.id);
                    node = Some(self.rewrite.create_string_placeholder(&new_statement, statement.kind()));
                    needs_method_invocation = false;
                }
            }
            if needs_method_invocation {
                let mut expression = self.rewrite.create_string_placeholder(&block, NodeKind::MethodInvocation);
                if self.needs_explicit_cast(status, target_node) {
                    let return_type = self.source.return_type().map(|b| super::change_signature::TypeExpr::from_binding(b).render(&mut self.imports.borrow_mut(), false));
                    if let Some(type_name) = return_type {
                        let returned = self.source.return_expressions.first().map(|id| self.source.ast.node(*id));
                        let cast = self.rewrite.new_node(NodeKind::CastExpression);
                        let typ = self.rewrite.create_string_placeholder(&type_name, NodeKind::SimpleType);
                        self.rewrite.put_child(cast, "type", typ);
                        if returned.is_some_and(|r| crate::correction::parentheses::needs_parentheses_for_cast(r, false)) {
                            expression = self.rewrite.new_parenthesized_expression(expression);
                        }
                        self.rewrite.put_child(cast, "expression", expression);
                        expression = cast;
                        if let (Some(parent), Some(location)) = (target_node.parent(), target_node.location()) {
                            if crate::correction::parentheses::needs_parentheses_placeholder(NodeKind::CastExpression, parent, location) {
                                expression = self.rewrite.new_parenthesized_expression(expression);
                            }
                        }
                    }
                } else if let (Some(parent), Some(location)) = (target_node.parent(), target_node.location()) {
                    if self.source.needs_returned_expression_parenthesis(parent, location) {
                        expression = self.rewrite.new_parenthesized_expression(expression);
                    }
                }
                node = Some(expression);
            }
        } else if self.call_mode == NodeKind::YieldStatement {
            let kind = if self.block.is_some() { NodeKind::Block } else { NodeKind::YieldStatement };
            let placeholder = self.rewrite.create_string_placeholder(&block, kind);
            node = Some(placeholder);
            if self.source.is_synchronized() {
                node = self.create_sync_block(placeholder, status);
            }
        } else {
            let placeholder = self.rewrite.create_string_placeholder(&block, NodeKind::ReturnStatement);
            node = Some(placeholder);
            if self.source.is_synchronized() {
                node = self.create_sync_block(placeholder, status);
            }
        }

        // Now replace the target node with the source node
        match node {
            Some(node) => match (self.target_node, self.block) {
                (None, _) => self.insert_statement(node),
                (Some(_), Some(block)) => self.rewrite.list_insert_last(block, "statements", node),
                (Some(t), None) => self.rewrite.replace(RNode::Orig(t), Some(node)),
            },
            None => {
                if let Some(t) = self.target_node {
                    self.rewrite.remove(RNode::Orig(t));
                }
            }
        }
    }

    /// The method reference branch of `replaceCall`: the reference becomes a lambda.
    fn replace_method_reference(&mut self, status: &mut Status, method_ref: Node<'_>, blocks: &[String]) {
        let (Some(binding), Some(type_binding)) = (method_ref.method_binding(), method_ref.type_binding()) else {
            status.add_error(msg("CallInliner_unexpected_model_exception"));
            return;
        };
        let mut builder = format!("({}) -> {{", binding.data().parameter_names.join(", "));
        let all_blocks: String = blocks.concat();
        let lines = java_split_str(&all_blocks, "\n");
        let mut separator = if lines.len() == 1 { "" } else { "\n\t" };
        for line in &lines[..lines.len() - 1] {
            builder.push_str(separator);
            builder.push_str(line);
            separator = "\n\t";
        }
        builder.push_str(separator);
        let statements = java_split_str(&lines[lines.len() - 1], ";");
        for statement in &statements[..statements.len() - 1] {
            builder.push_str(statement);
            builder.push_str("; ");
        }
        let is_void = |t: BindingRef<'_>| t.is_primitive() && t.name() == "void";
        if binding.return_type().is_some_and(|r| !is_void(r)) {
            let function_method = type_binding
                .declared_methods()
                .and_then(|m| m.first().copied())
                .or_else(|| type_binding.data().functional_method.map(|id| type_binding.ast.binding(id)))
                .and_then(|m| m.return_type());
            if function_method.is_some_and(|t| !is_void(t)) {
                builder.push_str("return ");
            } else {
                // we have a method that returns something but the functional interface is void
                // so we will copy over the contents in case they modify something external
                // and instead of a return statement, we will make an unused assignment at the end
                builder.push_str("@SuppressWarnings(\"unused\") ");
                if let Some(r) = binding.return_type() {
                    builder.push_str(r.name());
                    builder.push(' ');
                }
                if let Some(body) = method_ref.ancestors().find(|a| a.kind().is_statement()) {
                    let mut names: Vec<String> = self.source.declaration().descendants().filter(|n| n.is(NodeKind::SimpleName)).map(|n| n.identifier()).collect();
                    names.extend(body.descendants().filter(|n| n.is(NodeKind::SimpleName)).map(|n| n.identifier()));
                    let suggestions = super::naming::variable_name_suggestions(super::naming::VarKind::Local, function_method, None, &names, &self.options);
                    if let Some(name) = suggestions.first() {
                        builder.push_str(name);
                        builder.push_str(" = ");
                    }
                }
            }
        }
        builder.push_str(&statements[statements.len() - 1]);
        builder.push(';');
        builder.push_str(if lines.len() == 1 { "" } else { "\n" });
        builder.push('}');
        let node = self.rewrite.create_string_placeholder(&builder, NodeKind::LambdaExpression);
        self.rewrite.replace(RNode::Orig(method_ref.id), Some(node));
    }

    fn create_sync_block(&mut self, node: RNode, status: &mut Status) -> Option<RNode> {
        let target = self.target.clone();
        let invocation = target.node(self.invocation);
        let expression = if let Some(receiver) = invocation_expression(invocation) {
            self.rewrite.create_copy_target(receiver.id)
        } else if self.source.is_static() {
            let class = self.source.declaration().ancestors().find(|a| a.kind().is_abstract_type_declaration()).and_then(|a| a.binding());
            let Some(class) = class else {
                status.add_error(msg("CallInliner_cast_analysis_error"));
                return None;
            };
            let name = super::change_signature::TypeExpr::from_binding(class).render(&mut self.imports.borrow_mut(), false);
            let typ = self.rewrite.create_string_placeholder(&name, NodeKind::SimpleType);
            let literal = self.rewrite.new_node(NodeKind::TypeLiteral);
            self.rewrite.put_child(literal, "type", typ);
            literal
        } else {
            self.rewrite.new_this_expression()
        };
        let body = self.rewrite.new_block(vec![node]);
        let sync = self.rewrite.new_node(NodeKind::SynchronizedStatement);
        self.rewrite.put_child(sync, "expression", expression);
        self.rewrite.put_child(sync, "body", body);
        Some(sync)
    }

    /// `needsExplicitCast(status)`.
    fn needs_explicit_cast(&self, status: &mut Status, target_node: Node<'_>) -> bool {
        // if the return type of the method is the same as the type of the returned expression then we don't need an explicit cast.
        if self.source.return_type_matches_return_expressions() {
            return false;
        }
        if self.source.return_expressions.len() != 1 {
            return false;
        }
        let returned = self.source.ast.node(self.source.return_expressions[0]);
        if target_node.location_is("arguments") && target_node.parent().is_some_and(|p| p.is(NodeKind::MethodInvocation)) {
            let invocation = target_node.parent().unwrap();
            if invocation.child("expression").is_some_and(|e| e.id == target_node.id) {
                return false;
            }
            if invocation.method_binding().is_none() {
                status.add_error(msg("CallInliner_cast_analysis_error"));
                return false;
            }
            return match returned.type_binding() {
                Some(parameter_type) => crate::correction::local_corrections::conversion::is_target_ambiguous(target_node, parameter_type),
                None => true,
            };
        }
        crate::correction::local_corrections::conversion::explicit_cast(returned, target_node).is_some()
    }
}

fn is_single_declaration(node: Node<'_>) -> bool {
    match node.kind() {
        NodeKind::SingleVariableDeclaration => true,
        NodeKind::VariableDeclarationFragment => node.parent().is_some_and(|p| p.is(NodeKind::VariableDeclarationStatement) && p.list("fragments").len() == 1),
        _ => false,
    }
}

fn is_multi_declaration_fragment(node: Node<'_>) -> bool {
    node.is(NodeKind::VariableDeclarationFragment) && node.parent().is_some_and(|p| p.is(NodeKind::VariableDeclarationStatement) && p.list("fragments").len() > 1)
}

/// `String.split(separator)` (trailing empty strings removed; the input when it is empty).
fn java_split_str(s: &str, separator: &str) -> Vec<String> {
    if s.is_empty() {
        return vec![String::new()];
    }
    let mut parts: Vec<String> = s.split(separator).map(str::to_owned).collect();
    while parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    if parts.len() == 1 && parts[0].is_empty() {
        return vec![String::new()];
    }
    parts
}

/// `String.split(regex)` for a single character separator (trailing empty strings removed).
fn java_split(s: &str, separator: char) -> Vec<String> {
    let mut parts: Vec<String> = s.split(separator).map(str::to_owned).collect();
    while parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    if parts.is_empty() {
        parts.push(s.to_owned());
        if s.is_empty() {
            return parts;
        }
        parts.clear();
    }
    parts
}

/// The byte index of the UTF-16 offset `offset` in `s`.
fn byte_offset(s: &str, offset: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        if units >= offset {
            return i;
        }
        units += c.len_utf16();
    }
    s.len()
}

// ─── Code action ─────────────────────────────────────────────────────────────

/// The change of the "Inline Method" action: computed when the action is resolved.
struct InlineMethodChange {
    ast: Arc<Ast>,
    offset: usize,
    length: usize,
}

#[tower_lsp::async_trait]
impl LazyChange for InlineMethodChange {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let Some(mut refactoring) = InlineMethod::create(env, &self.ast, self.offset, self.length).await else { return Ok(Vec::new()) };
        if !refactoring.check_initial_conditions(env).await.is_ok() {
            return Ok(Vec::new());
        }
        let (status, changes) = refactoring.create_changes(env).await;
        if status.has_fatal_error() {
            return Ok(Vec::new());
        }
        Ok(changes)
    }
}

/// `RefactorProcessor.getInlineProposal`, method part.
pub async fn inline_method_proposal(env: &Env<'_>, ctx: &Context, node: Node<'_>, out: &mut Vec<Proposal>) -> bool {
    let Some(binding) = node.binding().filter(|b| b.is_method()) else { return false };
    // `JDTUtils.isUnnamedClass`
    if ctx.root().children().iter().any(|t| t.is(NodeKind::ImplicitTypeDeclaration)) {
        return false;
    }
    // `RefactoringAvailabilityTesterCore.isInlineMethodAvailable`: a method of a binary type is not inlined.
    if !binding.declaring_class().is_some_and(|c| c.is_from_source()) {
        return false;
    }
    let Some(refactoring) = InlineMethod::create(env, &ctx.ast, ctx.selection_offset, ctx.selection_length).await else { return false };
    drop(refactoring);
    let label = crate::correction::messages::ls_action("InlineMethodRefactoringAction_label");
    let change = InlineMethodChange { ast: ctx.ast.clone(), offset: ctx.selection_offset, length: ctx.selection_length };
    out.push(Proposal::new(label, kind::REFACTOR_INLINE, relevance::INLINE_LOCAL, Change::Lazy(Box::new(change))));
    true
}

#[allow(dead_code)]
fn unused(_: &DefaultContext, _: &CuRewrite, _: MarkerMode) {}
