//! Port of `VariableDeclarationFixCore` (the "change modifiers to final"
//! fix), `VariableDeclarationRewrite.rewriteModifiers` and the final-modifier
//! actions of `SourceAssistProcessor`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tower_lsp::lsp_types::CodeActionOrCommand;

use super::edit::Env;
use super::handler::{priority, ActionData, Entry, Request};
use super::modifier_corrections::{copy_all_annotations, set_modifiers};
use super::{kind, messages, relevance, Change, CuChange, LazyChange, Proposal};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{bflag, modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// `AbortSearchException`.
struct Abort;

/// `WrittenNamesFinder` results: binding key -> written names, plus the
/// names that could not be resolved.
#[derive(Default)]
struct Written {
    names: HashMap<String, Vec<NodeId>>,
    unresolved: HashSet<String>,
}

/// `VariableDeclarationFixCore.WrittenNamesFinder`.
fn find_written_names(node: Node<'_>, out: &mut Written) -> Result<(), Abort> {
    match node.kind() {
        NodeKind::QualifiedName | NodeKind::SimpleName => {
            let skip_parent = node.parent().is_some_and(|p| matches!(p.kind(), NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration));
            if skip_parent {
                return visit_children(node, out);
            }
            let binding = node.binding();
            match binding {
                None => {
                    out.unresolved.insert(if node.is(NodeKind::QualifiedName) { node.source_text() } else { node.identifier() });
                }
                Some(b) if b.is_recovered() => return Err(Abort),
                _ => {}
            }
            let is_qualified = node.is(NodeKind::QualifiedName);
            let Some(binding) = binding.filter(|b| b.is_variable()) else {
                return if is_qualified { Ok(()) } else { visit_children(node, out) };
            };
            let declaration = binding.variable_declaration().unwrap_or(binding);
            if super::unresolved_elements::is_write_access(node) {
                out.names.entry(declaration.key().to_owned()).or_default().push(node.id);
            }
            if is_qualified {
                Ok(())
            } else {
                visit_children(node, out)
            }
        }
        _ => visit_children(node, out),
    }
}

fn visit_children(node: Node<'_>, out: &mut Written) -> Result<(), Abort> {
    for child in node.children() {
        find_written_names(child, out)?;
    }
    Ok(())
}

/// `VariableDeclarationFixCore.ModifierChangeOperation`.
struct Operation {
    declaration: NodeId,
    to_change: Vec<NodeId>,
}

/// `VariableDeclarationFixCore.canAddFinal`.
fn can_add_final(binding: Option<BindingRef<'_>>, decl: Node<'_>) -> bool {
    let Some(binding) = binding.filter(|b| b.is_variable()) else { return false };
    let modifiers = binding.modifiers();
    if modifiers & (modifier::FINAL | modifier::VOLATILE | modifier::TRANSIENT) != 0 {
        return false;
    }
    if decl.ancestors().find(|a| a.is(NodeKind::VariableDeclarationExpression)).is_some_and(|p| p.list("fragments").len() > 1) {
        return false;
    }
    if binding.is_field() && modifiers & modifier::PRIVATE == 0 {
        return false;
    }
    if binding.has(bflag::RECORD_COMPONENT) {
        return false;
    }
    if binding.is_parameter() {
        if let Some(method) = decl.parent().filter(|p| p.is(NodeKind::MethodDeclaration)) {
            if method.child("body").is_none() {
                return false;
            }
        }
    }
    true
}

/// `VariableDeclarationFixCore.createAddFinalOperation`.
fn create_add_final_operation(name: Node<'_>, decl: Node<'_>) -> Option<Operation> {
    if !can_add_final(name.binding(), decl) {
        return None;
    }
    match decl.kind() {
        NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationExpression => Some(Operation { declaration: decl.id, to_change: Vec::new() }),
        NodeKind::VariableDeclarationFragment => {
            let parent = decl.parent()?;
            match parent.kind() {
                NodeKind::FieldDeclaration | NodeKind::VariableDeclarationStatement => Some(Operation { declaration: parent.id, to_change: vec![decl.id] }),
                NodeKind::VariableDeclarationExpression => Some(Operation { declaration: parent.id, to_change: Vec::new() }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `VariableDeclarationFixCore.VariableDeclarationFinder`.
struct Finder<'a> {
    add_fields: bool,
    add_parameters: bool,
    add_locals: bool,
    written: &'a Written,
    result: Vec<Operation>,
}

impl<'a> Finder<'a> {
    fn visit(&mut self, node: Node<'_>) {
        match node.kind() {
            NodeKind::FieldDeclaration => {
                if self.add_fields {
                    self.handle_fragments(node.list("fragments"), node);
                }
                self.visit_initializers(node);
            }
            NodeKind::VariableDeclarationStatement => {
                if self.add_locals {
                    self.handle_fragments(node.list("fragments"), node);
                }
                self.visit_initializers(node);
            }
            NodeKind::VariableDeclarationExpression => {
                let fragments = node.list("fragments");
                if self.add_locals && fragments.len() == 1 {
                    let Some(name) = fragments[0].child("name") else { return };
                    let Some(binding) = name.binding() else { return };
                    if self.written.names.contains_key(binding.key()) {
                        return;
                    }
                    if let Some(op) = create_add_final_operation(name, node) {
                        self.result.push(op);
                    }
                }
            }
            NodeKind::VariableDeclarationFragment => {
                if let Some(name) = node.child("name") {
                    if let Some(binding) = name.binding() {
                        if !self.written.names.contains_key(binding.key()) {
                            if let Some(op) = create_add_final_operation(name, node) {
                                self.result.push(op);
                            }
                        }
                    }
                }
                for child in node.children() {
                    self.visit(child);
                }
            }
            NodeKind::SingleVariableDeclaration => {
                let Some(name) = node.child("name") else { return };
                let Some(binding) = name.binding().filter(|b| b.is_variable()) else { return };
                if self.written.names.contains_key(binding.key()) {
                    return;
                }
                let applies = if self.add_parameters && self.add_locals {
                    true
                } else if self.add_parameters {
                    binding.is_parameter()
                } else if self.add_locals {
                    !binding.is_parameter()
                } else {
                    false
                };
                if applies {
                    if let Some(op) = create_add_final_operation(name, node) {
                        self.result.push(op);
                    }
                }
            }
            _ => {
                for child in node.children() {
                    self.visit(child);
                }
            }
        }
    }

    fn visit_initializers(&mut self, declaration: Node<'_>) {
        for fragment in declaration.list("fragments") {
            if let Some(initializer) = fragment.child("initializer") {
                self.visit(initializer);
            }
        }
    }

    /// `VariableDeclarationFinder.handleFragments`.
    fn handle_fragments(&mut self, fragments: Vec<Node<'_>>, declaration: Node<'_>) {
        let mut to_change = Vec::new();
        for fragment in fragments {
            let Some(name) = fragment.child("name") else { continue };
            let binding = name.binding();
            if can_add_final(binding, declaration) {
                let binding = binding.expect("checked by can_add_final");
                if binding.is_field() {
                    if self.field_can_be_final(fragment, binding) {
                        to_change.push(fragment.id);
                    }
                } else if !self.written.names.contains_key(binding.key()) {
                    to_change.push(fragment.id);
                }
            }
        }
        if !to_change.is_empty() {
            self.result.push(Operation { declaration: declaration.id, to_change });
        }
    }

    /// `VariableDeclarationFinder.fieldCanBeFinal`.
    fn field_can_be_final(&self, fragment: Node<'_>, binding: BindingRef<'_>) -> bool {
        let Some(field) = fragment.parent() else { return false };
        if field.modifiers() & modifier::STATIC != 0 {
            return false;
        }
        let writes = self.written.names.get(binding.key());
        if writes.is_none() && !self.written.unresolved.contains(binding.name()) {
            // variable is not written: final only when initialized
            return fragment.child("initializer").is_some();
        }
        if fragment.child("initializer").is_some() {
            // initialized and written
            return false;
        }
        let Some(declaring_class) = binding.declaring_class() else { return false };
        let Some(writes) = writes else { return false };
        let ast = fragment.ast;
        let writes: Vec<Node<'_>> = writes.iter().map(|id| ast.node(*id)).collect();
        if !is_written_in_type_constructors(&writes, declaring_class) {
            return false;
        }
        let mut writing_binding_keys: HashSet<String> = HashSet::new();
        let mut writing_constructors: Vec<Node<'_>> = Vec::new();
        for name in &writes {
            let Some(constructor) = writing_constructor(*name) else { return false };
            if writing_constructors.contains(&constructor) {
                // written twice or more in the constructor
                return false;
            }
            if constructor.descendants().any(|n| n.is(NodeKind::ReturnStatement)) {
                return false;
            }
            writing_constructors.push(constructor);
            let Some(constructor_binding) = constructor.binding() else { return false };
            writing_binding_keys.insert(constructor_binding.key().to_owned());
        }
        for constructor in &writing_constructors {
            if calls_writing_constructor(*constructor, &writing_binding_keys) {
                return false;
            }
        }
        let Some(type_declaration) = writing_constructors[0].ancestors().find(|a| a.kind().is_abstract_type_declaration()) else { return false };
        for body_declaration in type_declaration.list("bodyDeclarations") {
            if body_declaration.is(NodeKind::MethodDeclaration) && body_declaration.flag("constructor") {
                let Some(method_binding) = body_declaration.binding() else { return false };
                if !writing_binding_keys.contains(method_binding.key()) && !calls_writing_constructor(body_declaration, &writing_binding_keys) {
                    // a non-writing constructor must call a writing constructor
                    return false;
                }
            }
        }
        // A field initialized with a lambda that refers to the field in question
        // cannot be made final.
        for field_declaration in type_declaration.descendants().filter(|n| n.is(NodeKind::FieldDeclaration)) {
            for lambda in field_declaration.descendants().filter(|n| n.is(NodeKind::LambdaExpression)) {
                for name in lambda.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
                    match name.binding() {
                        None => return false,
                        Some(b) if b.is_variable() && b.variable_declaration().is_some_and(|d| d.key() == binding.key()) => return false,
                        _ => {}
                    }
                }
            }
        }
        true
    }
}

/// `VariableDeclarationFinder.getWritingConstructor`.
fn writing_constructor(name: Node<'_>) -> Option<Node<'_>> {
    let assignment = name.ancestors().find(|a| a.is(NodeKind::Assignment))?;
    let expression = assignment.parent().filter(|p| p.is(NodeKind::ExpressionStatement))?;
    let block = expression.parent().filter(|p| p.is(NodeKind::Block))?;
    block.parent().filter(|p| p.is(NodeKind::MethodDeclaration))
}

/// `VariableDeclarationFinder.isWrittenInTypeConstructors`.
fn is_written_in_type_constructors(writes: &[Node<'_>], declaring_class: BindingRef<'_>) -> bool {
    for name in writes {
        let Some(method) = writing_constructor(*name) else { return false };
        if !method.flag("constructor") {
            return false;
        }
        let Some(constructor) = method.binding() else { return false };
        if constructor.declaring_class().map(|c| c.key()) != Some(declaring_class.key()) {
            return false;
        }
        let Some(written_binding) = name.binding() else { return false };
        for node in method.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
            let Some(node_binding) = node.binding() else { return false };
            if node_binding.key() == written_binding.key() && node.start() < name.start() {
                return false;
            }
        }
    }
    true
}

/// `VariableDeclarationFinder.callsWritingConstructor`.
fn calls_writing_constructor(method: Node<'_>, writing: &HashSet<String>) -> bool {
    let mut visited: HashSet<NodeId> = HashSet::new();
    visited.insert(method.id);
    calls_writing_constructor_visited(method, writing, &mut visited)
}

fn calls_writing_constructor_visited(method: Node<'_>, writing: &HashSet<String>, visited: &mut HashSet<NodeId>) -> bool {
    let Some(body) = method.child("body") else { return false };
    let statements = body.list("statements");
    let Some(first) = statements.first().filter(|s| s.is(NodeKind::ConstructorInvocation)) else { return false };
    let Some(constructor_binding) = first.method_binding() else { return false };
    if writing.contains(constructor_binding.key()) {
        return true;
    }
    let Some(declaration) = constructor_binding.declaring_node().filter(|d| d.is(NodeKind::MethodDeclaration)) else { return false };
    if visited.contains(&declaration.id) {
        return false;
    }
    visited.insert(method.id);
    calls_writing_constructor_visited(declaration, writing, visited)
}

/// `VariableDeclarationFixCore.createChangeModifierToFinalFix` /
/// `createCleanUp`: the operations, or `None` when the fix is not offered.
fn create_operations(ast: &Ast, selected: Option<&[Node<'_>]>, fields: bool, parameters: bool, locals: bool) -> Option<Vec<Operation>> {
    let mut written = Written::default();
    if find_written_names(ast.root(), &mut written).is_err() {
        return None;
    }
    let mut finder = Finder { add_fields: fields, add_parameters: parameters, add_locals: locals, written: &written, result: Vec::new() };
    match selected {
        Some(nodes) => nodes.iter().for_each(|n| finder.visit(*n)),
        None => finder.visit(ast.root()),
    }
    (!finder.result.is_empty()).then_some(finder.result)
}

/// `MovedFragment`.
#[derive(Clone, Copy)]
struct Moved {
    move_target: RNode,
    declaration: RNode,
    uses_original_modifiers: bool,
}

/// `VariableDeclarationRewrite.rewriteModifiers(FieldDeclaration, toChange, ..)`.
fn rewrite_field(rw: &mut ASTRewrite, decl: Node<'_>, to_change: &[NodeId], included: i32, excluded: i32, lookup: &mut HashMap<NodeId, Moved>) {
    let Some(block) = decl.parent() else { return };
    let fragments = decl.list("fragments");
    let Some((first, rest)) = fragments.split_first() else { return };
    let mut last_fragment = *first;
    let mut last_statement = RNode::Orig(decl.id);
    if to_change.contains(&last_fragment.id) {
        set_modifiers(rw, RNode::Orig(decl.id), included, excluded);
    }
    let mut fragments_rewrite: Option<RNode> = None;
    for &current in rest {
        let current_moved = lookup.get(&current.id).copied();
        let change_last = to_change.contains(&last_fragment.id);
        let change_current = to_change.contains(&current.id);
        if change_last != change_current || lookup.contains_key(&last_fragment.id) {
            let mut modifier_rewrite: Option<RNode> = None;
            if let Some(moved) = current_moved {
                // Current fragment has already been moved.
                if moved.uses_original_modifiers {
                    // Need to put in the right modifiers (removing any existing ones).
                    modifier_rewrite = Some(moved.declaration);
                    for element in rw.list_rewritten(moved.declaration, "modifiers") {
                        if rw.kind(element) == NodeKind::Modifier {
                            rw.remove(element);
                        }
                    }
                }
            } else {
                // need to split an existing field declaration
                let move_target = rw.create_move_target(current.id);
                let new_statement = rw.new_node(NodeKind::FieldDeclaration);
                rw.list_insert_last(new_statement, "fragments", move_target);
                lookup.insert(current.id, Moved { move_target, declaration: new_statement, uses_original_modifiers: !change_current });
                if let Some(t) = decl.child("type") {
                    let copy = rw.create_copy_target(t.id);
                    rw.put_child(new_statement, "type", copy);
                }
                modifier_rewrite = Some(new_statement);
                copy_all_annotations(rw, new_statement, decl);
                rw.list_insert_after(RNode::Orig(block.id), "bodyDeclarations", new_statement, last_statement);
                fragments_rewrite = Some(new_statement);
                last_statement = new_statement;
            }
            if let Some(target) = modifier_rewrite {
                if change_current {
                    set_modifiers(rw, target, (decl.modifiers() & !excluded) | included, excluded);
                } else {
                    set_modifiers(rw, target, decl.modifiers(), 0);
                }
            }
        } else if let Some(target) = fragments_rewrite {
            let (fragment0, uses_original) = match current_moved {
                Some(moved) => {
                    rw.list_remove(moved.declaration, "fragments", moved.move_target);
                    (moved.move_target, moved.uses_original_modifiers)
                }
                None => (rw.create_move_target(current.id), true),
            };
            lookup.insert(current.id, Moved { move_target: fragment0, declaration: last_statement, uses_original_modifiers: uses_original });
            rw.list_insert_last(target, "fragments", fragment0);
        }
        last_fragment = current;
    }
}

/// `VariableDeclarationRewrite.rewriteModifiers(VariableDeclarationStatement, toChange, ..)`.
fn rewrite_statement(rw: &mut ASTRewrite, decl: Node<'_>, to_change: &[NodeId], included: i32, excluded: i32) {
    let Some(block) = decl.parent() else { return };
    let fragments = decl.list("fragments");
    let Some((first, rest)) = fragments.split_first() else { return };
    let mut last_fragment = *first;
    let mut last_statement = RNode::Orig(decl.id);
    if to_change.contains(&last_fragment.id) {
        set_modifiers(rw, RNode::Orig(decl.id), included, excluded);
    }
    let mut fragments_rewrite: Option<RNode> = None;
    for &current in rest {
        if to_change.contains(&last_fragment.id) != to_change.contains(&current.id) {
            let move_target = rw.create_move_target(current.id);
            let new_statement = rw.new_node(NodeKind::VariableDeclarationStatement);
            rw.list_insert_last(new_statement, "fragments", move_target);
            if let Some(t) = decl.child("type") {
                let copy = rw.create_copy_target(t.id);
                rw.put_child(new_statement, "type", copy);
            }
            if to_change.contains(&current.id) {
                copy_all_annotations(rw, new_statement, decl);
                set_modifiers(rw, new_statement, (decl.modifiers() & !excluded) | included, excluded);
            } else {
                for m in decl.list("modifiers") {
                    let copy = rw.create_copy_target(m.id);
                    rw.list_insert_last(new_statement, "modifiers", copy);
                }
            }
            rw.list_insert_after(RNode::Orig(block.id), "statements", new_statement, last_statement);
            fragments_rewrite = Some(new_statement);
            last_statement = new_statement;
        } else if let Some(target) = fragments_rewrite {
            let fragment0 = rw.create_move_target(current.id);
            rw.list_insert_last(target, "fragments", fragment0);
        }
        last_fragment = current;
    }
}

/// `ModifierChangeOperation.rewriteAST` for all operations.
fn rewrite(ast: &Arc<Ast>, operations: &[Operation]) -> ASTRewrite {
    let mut rw = ASTRewrite::new(ast.clone());
    let mut lookup: HashMap<NodeId, Moved> = HashMap::new();
    for op in operations {
        let decl = ast.node(op.declaration);
        match decl.kind() {
            NodeKind::VariableDeclarationStatement => rewrite_statement(&mut rw, decl, &op.to_change, modifier::FINAL, 0),
            NodeKind::FieldDeclaration => rewrite_field(&mut rw, decl, &op.to_change, modifier::FINAL, 0, &mut lookup),
            NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationExpression => set_modifiers(&mut rw, RNode::Orig(decl.id), modifier::FINAL, 0),
            _ => {}
        }
    }
    rw
}

/// `VariableDeclarationFixCore.createCleanUp(ast, addFinalFields,
/// addFinalParameters, addFinalLocals)`: the rewrite of the clean up, or
/// `None` when it changes nothing.
pub(crate) fn create_clean_up(ast: &Arc<Ast>, fields: bool, parameters: bool, locals: bool) -> Option<ASTRewrite> {
    if !fields && !parameters && !locals {
        return None;
    }
    let operations = create_operations(ast, None, fields, parameters, locals)?;
    Some(rewrite(ast, &operations))
}

struct FinalChange {
    rewrite: ASTRewrite,
}

#[tower_lsp::async_trait]
impl LazyChange for FinalChange {
    async fn compute(&self, _env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        Ok(vec![CuChange::rewrite(self.rewrite.clone())])
    }
}

/// `CodeActionUtility.inferASTNode`.
fn infer_ast_node<'a>(mut node: Node<'a>, accepts: impl Fn(NodeKind) -> bool) -> Option<Node<'a>> {
    loop {
        if accepts(node.kind()) {
            return Some(node);
        }
        if node.kind().is_statement() || node.kind().is_body_declaration() {
            return None;
        }
        node = node.parent()?;
    }
}

/// `SourceAssistProcessor.getPossibleASTNodesForFinalModifier`.
fn possible_nodes<'a>(targets: &[Node<'a>]) -> Vec<Node<'a>> {
    let mut results = Vec::new();
    for &target in targets {
        let is_variable_declaration = |k: NodeKind| matches!(k, NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration);
        if let Some(n) = infer_ast_node(target, is_variable_declaration) {
            results.push(n);
        } else if let Some(n) = infer_ast_node(target, |k| k == NodeKind::FieldDeclaration) {
            results.extend(n.list("fragments"));
        } else if let Some(n) = infer_ast_node(target, |k| k == NodeKind::VariableDeclarationStatement) {
            results.push(n);
        }
    }
    results
}

/// `CodeActionUtility.getFieldNamesFromASTNode`.
fn field_names(node: Node<'_>) -> Vec<String> {
    match node.kind() {
        NodeKind::SimpleName => {
            if let Some(parent) = node.parent().filter(|p| p.is(NodeKind::VariableDeclarationFragment)) {
                return field_names(parent);
            }
        }
        NodeKind::VariableDeclarationFragment => {
            if let Some(name) = node.child("name") {
                return vec![name.identifier()];
            }
        }
        NodeKind::FieldDeclaration => return node.list("fragments").into_iter().flat_map(field_names).collect(),
        _ => {}
    }
    if crate::features::preferences::quickfix_show_at() == "line" {
        if let Some(field) = node.ancestors().find(|a| a.is(NodeKind::FieldDeclaration)) {
            return field_names(field);
        }
    }
    Vec::new()
}

/// `CodeActionUtility.getVariableNamesFromASTNode`.
fn variable_names(node: Node<'_>) -> Vec<String> {
    match node.kind() {
        NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration => node.child("name").map(|n| vec![n.identifier()]).unwrap_or_default(),
        NodeKind::VariableDeclarationStatement => node.list("fragments").into_iter().flat_map(field_names).collect(),
        _ => Vec::new(),
    }
}

/// `CodeActionUtility.findASTNode(coveredNodes, coveringNode, FieldDeclaration.class)`.
fn field_declaration<'a>(covered: &[Node<'a>], covering: Option<Node<'a>>) -> Option<Node<'a>> {
    covered.iter().copied().chain(covering).find_map(infer_field)
}

/// `CodeActionUtility.inferASTNode(node, FieldDeclaration.class)`.
fn infer_field(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = Some(node);
    while let Some(n) = current {
        if n.is(NodeKind::FieldDeclaration) {
            return Some(n);
        }
        if n.kind().is_body_declaration() || n.kind().is_statement() {
            return None;
        }
        current = n.parent();
    }
    None
}

/// `getChangeFieldModifierQuickAssist(context, fieldDeclaration)`.
fn change_field_modifier(ast: &std::sync::Arc<Ast>, field: Node<'_>) -> Option<(&'static str, String, i32, ASTRewrite)> {
    let name = field.list("fragments").first()?.child("name")?.identifier();
    let mut rw = ASTRewrite::new(ast.clone());
    let copy = rw.copy_subtree(RNode::Orig(field.id));
    let mut modifiers = rw.new_value(copy, "modifiers").list().to_vec();
    let mut label = messages::format(messages::ls_action("ChangeFieldModifierAction_templateLabel"), &[&name]);
    if modifiers.is_empty() {
        label = messages::ls_action("AddFieldModifierAction_templateLabel").to_owned();
        let private = rw.new_modifier("private");
        rw.put_list(copy, "modifiers", vec![private]);
        modifiers.push(private);
    }
    super::unresolved_elements::new_method::install_linked_visibility_proposals(&mut rw, &modifiers, false);
    rw.replace(RNode::Orig(field.id), Some(copy));
    Some((kind::QUICK_ASSIST, label, relevance::CHANGE_VISIBILITY, rw))
}

/// The final modifier entries of `SourceAssistProcessor.getSourceActionCommands`:
/// the source action and the quick assist.
pub async fn actions(env: &Env<'_>, req: &Request<'_>, first: usize) -> Vec<(Entry, Option<Proposal>)> {
    let mut out: Vec<(Entry, Option<Proposal>)> = Vec::new();
    let ast = &req.context.ast;
    let mut candidates: Vec<(&str, String, i32, ASTRewrite)> = Vec::new();

    if let Some(ops) = create_operations(ast, None, true, true, true) {
        candidates.push((kind::SOURCE_GENERATE_FINAL_MODIFIERS, messages::ls_action("GenerateFinalModifiersAction_label").to_owned(), relevance::MAKE_VARIABLE_DECLARATION_FINAL, rewrite(ast, &ops)));
    }

    let covering = req.context.covering_node();
    let covered = crate::features::accessors::actions::fully_covered(req);
    if let Some(field) = field_declaration(&covered, covering) {
        candidates.extend(change_field_modifier(ast, field));
    }
    let mut possible = possible_nodes(&covered);
    if possible.is_empty() {
        if let Some(covering) = covering {
            possible = possible_nodes(&[covering]);
        }
    }
    let mut names: HashSet<String> = HashSet::new();
    for node in &possible {
        names.extend(variable_names(*node));
    }
    let label = if names.len() == 1 {
        messages::format(messages::ls_action("GenerateFinalModifiersAction_templateLabel"), &[names.iter().next().expect("one name")])
    } else {
        messages::ls_action("GenerateFinalModifiersAction_selectionLabel").to_owned()
    };
    if let Some(ops) = create_operations(ast, Some(&possible), true, true, true) {
        candidates.push((kind::QUICK_ASSIST, label, relevance::MAKE_VARIABLE_DECLARATION_FINAL, rewrite(ast, &ops)));
    }

    let resolve = crate::features::client_caps::resolve_code_action();
    // `proposal.getChange()` fails for a unit without a file on disk.
    let backed = req.uri.to_file_path().map_or(req.uri.scheme() != "file", |p| p.is_file());
    if !resolve && !backed {
        return out;
    }
    for (action_kind, label, relevance, rewrite) in candidates {
        if !resolve && !crate::features::client_caps::supported_code_action_kind(action_kind) {
            continue;
        }
        if req.params.context.only.as_ref().is_some_and(|only| !only.is_empty() && !only.iter().any(|k| action_kind.starts_with(k.as_str()))) {
            continue;
        }
        let mut proposal = Proposal::new(label, action_kind, relevance, Change::Lazy(Box::new(FinalChange { rewrite })));
        let index = first + out.iter().filter(|(_, p)| p.is_some()).count();
        if let Some(mut entry) = super::handler::code_action_from_proposal(env, &req.uri, &mut proposal, &req.params.context.diagnostics, resolve, index).await {
            if let CodeActionOrCommand::CodeAction(action) = &mut entry.action {
                action.diagnostics = Some(Vec::new());
            }
            entry.data = resolve.then_some(ActionData { proposal: Some(index), priority: priority::CHANGE_MODIFIER_TO_FINAL });
            out.push((entry, resolve.then_some(proposal)));
        }
    }
    out
}
