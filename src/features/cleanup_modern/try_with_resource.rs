//! Port of `TryWithResourceFixCore` (the "tryWithResource" clean up).

use std::collections::BTreeMap;
use std::sync::Arc;

use super::dom::{
    compliance_at_least, as_list, as_statement, as_statement_expression, is_same_variable, next_siblings, null_checked_expression, previous_sibling, unique_fragment,
    uses_given_signature, var_definitions_uses,
};
use crate::refactoring::extract_temp::CuRewrite;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{Ast, Node, NodeId, NodeKind};

struct Operation<'a> {
    visited: Node<'a>,
    previous_declaration: Node<'a>,
    previous_fragment: Node<'a>,
    assign_resource: Option<Node<'a>>,
    nodes_to_remove: Vec<Node<'a>>,
}

struct Finder<'a> {
    java9: bool,
    operations: Vec<Operation<'a>>,
}

impl<'a> Finder<'a> {
    /// `unit.accept(ASTVisitor.visit(Block))`.
    fn visit_blocks(&mut self, node: Node<'a>) {
        if node.is(NodeKind::Block) {
            let mut state = BlockState { result: true };
            for child in node.children() {
                self.visit_in_block(child, &mut state);
            }
            if !state.result {
                return;
            }
        }
        for child in node.children() {
            self.visit_blocks(child);
        }
    }

    /// `DeclarationAndTryVisitor` over the subtree (without nested blocks).
    fn visit_in_block(&mut self, node: Node<'a>, state: &mut BlockState) {
        if node.is(NodeKind::Block) {
            return;
        }
        if node.is(NodeKind::TryStatement) {
            self.visit_try(node, state);
        }
        for child in node.children() {
            self.visit_in_block(child, state);
        }
    }

    fn visit_try(&mut self, visited: Node<'a>, state: &mut BlockState) {
        if !state.result {
            return;
        }
        let previous_declaration = as_statement(previous_sibling(visited), NodeKind::VariableDeclarationStatement);
        let finally_statements = as_list(visited.child("finally"));
        let (Some(previous_declaration), false) = (previous_declaration, finally_statements.is_empty()) else { return };
        let Some(fragment) = unique_fragment(Some(previous_declaration)) else { return };
        let Some(variable) = fragment.binding() else { return };

        let finally_first = finally_statements[0];
        let mut nodes_to_remove = vec![if finally_statements.len() == 1 { visited.child("finally").expect("finally") } else { finally_first }];

        let closeable_used_after = next_siblings(visited).into_iter().any(|next| {
            let (writes, reads) = var_definitions_uses(variable, next, true);
            !reads.is_empty() || !writes.is_empty()
        });
        let closed_variable = closed_variable(fragment, finally_first);
        let Some(closed_variable) = closed_variable else { return };
        if (closeable_used_after && !self.java9) || !is_same_variable(fragment, closed_variable) {
            return;
        }

        // maybeUseTryWithResource
        let (writes, _) = var_definitions_uses(variable, declaring_scope(fragment), true);
        let try_statements = as_list(visited.child("body"));
        let name = fragment.child("name").expect("name");
        if !closeable_used_after {
            if let Some(first) = try_statements.first() {
                if let Some(assignment) = as_statement_expression(Some(*first), NodeKind::Assignment) {
                    let left = assignment.child("leftHandSide").expect("left");
                    if is_same_variable(fragment, left) {
                        if !contains_exactly(&writes, &[name, left]) {
                            return;
                        }
                        nodes_to_remove.push(*first);
                        self.operations.push(Operation {
                            visited,
                            previous_declaration,
                            previous_fragment: fragment,
                            assign_resource: Some(assignment),
                            nodes_to_remove,
                        });
                        state.result = false;
                        return;
                    }
                }
            }
        }
        if contains_exactly(&writes, &[name]) {
            self.operations.push(Operation { visited, previous_declaration, previous_fragment: fragment, assign_resource: None, nodes_to_remove });
            state.result = false;
        }
    }
}

struct BlockState {
    result: bool,
}

fn contains_exactly(occurrences: &[Node<'_>], names: &[Node<'_>]) -> bool {
    occurrences.len() == names.len() && names.iter().all(|n| occurrences.contains(n))
}

/// `VarDefinitionsUsesVisitor.getDeclaringScope`.
fn declaring_scope<'a>(declaration: Node<'a>) -> Node<'a> {
    let mut node = declaration.parent().expect("parent");
    while matches!(
        node.kind(),
        NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationExpression | NodeKind::VariableDeclarationFragment | NodeKind::VariableDeclarationStatement
    ) {
        node = node.parent().expect("parent");
    }
    node
}

/// `getClosedVariable`.
fn closed_variable<'a>(fragment: Node<'a>, finally_statement: Node<'a>) -> Option<Node<'a>> {
    let mut first = finally_statement;
    if let Some(finally_if) = as_statement(Some(finally_statement), NodeKind::IfStatement) {
        let then = as_list(finally_if.child("thenStatement"));
        if then.len() == 1 && as_list(finally_if.child("elseStatement")).is_empty() {
            let checked = null_checked_expression(finally_if.child("expression")?);
            if checked.is_some_and(|c| is_same_variable(fragment, c)) {
                first = then[0];
            }
        }
    }
    let close = as_statement_expression(Some(first), NodeKind::MethodInvocation)?;
    if uses_given_signature(close, "java.io.Closeable", "close") {
        close.child("expression")
    } else {
        None
    }
}

/// `TryWithResourceFixCore.createCleanUp(unit)`.
pub fn cleanup(ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<CuRewrite> {
    let mut finder = Finder { java9: compliance_at_least(options, "9"), operations: Vec::new() };
    finder.visit_blocks(ast.root());
    if finder.operations.is_empty() {
        return None;
    }
    let mut cu = CuRewrite::new(ast, options);
    for op in &finder.operations {
        rewrite(&mut cu.rewrite, finder.java9, op);
    }
    Some(cu)
}

/// `TryWithResourceOperation.rewriteAST`.
fn rewrite(rw: &mut ASTRewrite, java9: bool, op: &Operation<'_>) {
    let id = |n: Node<'_>| -> NodeId { n.id };
    let name = op.previous_fragment.child("name").expect("name");
    let new_resource: RNode;
    if java9 && op.assign_resource.is_none() {
        new_resource = rw.create_copy_target(id(name));
    } else {
        let new_fragment = match op.assign_resource {
            Some(assignment) => {
                let fragment = rw.new_node(NodeKind::VariableDeclarationFragment);
                let moved_name = rw.create_move_target(id(name));
                rw.put_child(fragment, "name", moved_name);
                let right = assignment.child("rightHandSide").expect("right");
                let moved_initializer = rw.create_move_target(id(right));
                rw.put_child(fragment, "initializer", moved_initializer);
                fragment
            }
            None => rw.create_move_target(id(op.previous_fragment)),
        };
        let declaration = rw.new_node(NodeKind::VariableDeclarationExpression);
        rw.put_list(declaration, "fragments", vec![new_fragment]);
        let declared_type = op.previous_declaration.child("type").expect("type");
        let moved_type = rw.create_move_target(id(declared_type));
        rw.put_child(declaration, "type", moved_type);
        new_resource = declaration;
        // removeButKeepComment
        rw.add_tight_source_node(id(op.previous_declaration));
        rw.remove(RNode::Orig(id(op.previous_declaration)));
    }
    rw.list_insert_first(RNode::Orig(id(op.visited)), "resources", new_resource);
    for node in &op.nodes_to_remove {
        rw.add_tight_source_node(id(*node));
        rw.remove(RNode::Orig(id(*node)));
    }
}
