//! Port of `PatternMatchingForInstanceofFixCore` (the "instanceofPatternMatch"
//! clean up).

use std::collections::BTreeMap;
use std::sync::Arc;

use super::dom::{as_list, can_have_siblings, falls_through, is_passive, next_sibling, unique_fragment};
use crate::refactoring::extract_temp::CuRewrite;
use crate::refactoring::naming::{self, VarKind};
use crate::refactoring::scope::ScopeAnalyzer;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::resolve::{subtree_match, unparenthesed_expression};
use crate::semantic_ast::{modifier, Ast, Node, NodeKind};

enum Operation<'a> {
    /// `PatternMatchingForInstanceofFixOperation`.
    Statement { visited: Node<'a>, to_remove: Vec<Node<'a>>, to_convert: Vec<Node<'a>>, to_replace: Vec<Node<'a>>, name: Node<'a> },
    /// `PatternMatchingForConditionalInstanceofFixOperation`.
    Conditional { visited: Node<'a>, to_replace: Vec<Node<'a>>, name: String },
}

fn identifier_name(expression: Option<Node<'_>>) -> Option<String> {
    expression.filter(|e| e.is(NodeKind::SimpleName)).map(|e| e.identifier())
}

fn binding_key(node: Option<Node<'_>>) -> Option<String> {
    node.and_then(|n| n.binding().or_else(|| n.type_binding())).map(|b| b.key().to_owned())
}

/// The cast climbed out of its parentheses.
fn outside_parentheses<'a>(mut expression: Node<'a>) -> Node<'a> {
    while expression.location_is("expression") && expression.parent().is_some_and(|p| p.is(NodeKind::ParenthesizedExpression)) {
        expression = expression.parent().expect("parent");
    }
    expression
}

struct ResultCollector<'a> {
    visited: Node<'a>,
    variable_name: Option<Node<'a>>,
    to_remove: Vec<Node<'a>>,
    to_convert: Vec<Node<'a>>,
    to_replace: Vec<Node<'a>>,
}

impl<'a> ResultCollector<'a> {
    fn has_result(&self) -> bool {
        self.variable_name.is_some() && !self.to_remove.is_empty()
    }

    fn add_matching(&mut self, statement: Node<'a>, name: Node<'a>, convert: bool) {
        if self.variable_name.is_none_or(|v| v.identifier() == name.identifier()) {
            self.variable_name = Some(name);
            if convert {
                self.to_convert.push(statement);
            } else {
                self.to_remove.push(statement);
            }
        }
    }

    /// `ResultCollector.collect(statement)`.
    fn collect(&mut self, statement: Option<Node<'a>>) -> bool {
        let statements = as_list(statement);
        let mut convert_to_assignment = false;
        let left = self.visited.child("leftOperand");
        let right_key = binding_key(self.visited.child("rightOperand"));
        for statement in statements {
            if statement.is(NodeKind::ExpressionStatement) {
                if let Some(assignment) = super::dom::as_expression(statement.child("expression"), NodeKind::Assignment) {
                    let target = assignment.child("leftHandSide");
                    if identifier_name(left) == identifier_name(target) {
                        return true;
                    }
                    if identifier_name(self.variable_name) == identifier_name(target) {
                        return true;
                    }
                }
            }
            if statement.is(NodeKind::VariableDeclarationStatement) {
                if let Some(fragment) = unique_fragment(Some(statement)) {
                    if right_key == binding_key(statement.child("type")) {
                        let cast = super::dom::as_expression(fragment.child("initializer"), NodeKind::CastExpression);
                        if let Some(cast) = cast {
                            if right_key == binding_key(cast.child("type"))
                                && matches!((left, cast.child("expression")), (Some(l), Some(e)) if subtree_match(l, e))
                                && left.is_some_and(is_passive)
                            {
                                if let Some(name) = fragment.child("name") {
                                    self.add_matching(statement, name, convert_to_assignment);
                                }
                            }
                        }
                    }
                }
            }
            if statement.is(NodeKind::IfStatement) {
                if self.collect(statement.child("thenStatement")) {
                    convert_to_assignment = true;
                }
                if let Some(otherwise) = statement.child("elseStatement") {
                    if self.collect(Some(otherwise)) {
                        convert_to_assignment = true;
                    }
                }
            }
        }
        false
    }
}

struct Finder<'a, 'o> {
    options: &'o BTreeMap<String, String>,
    operations: Vec<Operation<'a>>,
}

fn first_ancestor<'a>(node: Node<'a>, kind: NodeKind) -> Option<Node<'a>> {
    node.ancestors().find(|a| a.is(kind))
}

impl<'a> Finder<'a, '_> {
    /// `PatternMatchingForInstanceofFinder.visit(Block)` for every block.
    fn visit_blocks(&mut self, node: Node<'a>) {
        if node.is(NodeKind::Block) {
            for child in node.children() {
                self.visit_in_block(child);
            }
        }
        for child in node.children() {
            self.visit_blocks(child);
        }
    }

    /// `InstanceofVisitor`: the subtree without nested blocks.
    fn visit_in_block(&mut self, node: Node<'a>) {
        if node.is(NodeKind::Block) {
            return;
        }
        if node.is(NodeKind::InstanceofExpression) && !self.visit_instanceof(node) {
            return;
        }
        for child in node.children() {
            self.visit_in_block(child);
        }
    }

    /// `InstanceofVisitor.visit(InstanceofExpression)`; whether to visit the children.
    fn visit_instanceof(&mut self, visited: Node<'a>) -> bool {
        let (Some(left), Some(right)) = (visited.child("leftOperand"), visited.child("rightOperand")) else { return true };
        if !is_passive(left) || right.binding().or_else(|| right.type_binding()).is_none() {
            return true;
        }
        let right_key = binding_key(Some(right));
        let mut positive = true;
        let mut current = visited;
        loop {
            let Some(parent) = current.parent() else { break };
            if (parent.is(NodeKind::IfStatement) || parent.is(NodeKind::ConditionalExpression)) && current.location_is("expression") {
                break;
            }
            match parent.kind() {
                NodeKind::ParenthesizedExpression => {}
                NodeKind::PrefixExpression => {
                    if parent.simple("operator") != Some("!") {
                        return true;
                    }
                    positive = !positive;
                }
                NodeKind::InfixExpression => {
                    let operator = parent.simple("operator");
                    let ok = if positive { matches!(operator, Some("&&") | Some("&")) } else { matches!(operator, Some("||") | Some("|")) };
                    if !ok {
                        return true;
                    }
                }
                _ => return true,
            }
            current = parent;
        }
        let Some(parent) = current.parent() else { return true };
        if current.is(NodeKind::InfixExpression) && !matches!(current.simple("operator"), Some("&&") | Some("||")) {
            return true;
        }

        if parent.is(NodeKind::ConditionalExpression) && left.is(NodeKind::SimpleName) {
            let branch = if positive { parent.child("thenExpression") } else { parent.child("elseExpression") };
            let mut collector = ConditionalCollector { visited, name: left, right_key: right_key.clone(), replacement: None, to_replace: Vec::new(), options: self.options };
            if let Some(branch) = branch {
                collector.visit(branch);
            }
            if collector.replacement.is_some() && !collector.to_replace.is_empty() {
                self.operations.push(Operation::Conditional { visited, to_replace: collector.to_replace, name: collector.replacement.expect("name") });
                return false;
            }
        } else if parent.is(NodeKind::IfStatement) {
            let mut collector = ResultCollector { visited, variable_name: None, to_remove: Vec::new(), to_convert: Vec::new(), to_replace: Vec::new() };
            if positive {
                collector.collect(parent.child("thenStatement"));
            } else if let Some(otherwise) = parent.child("elseStatement") {
                collector.collect(Some(otherwise));
            } else if falls_through(parent.child("thenStatement")) {
                collector.collect(next_sibling(parent));
            }
            if let Some(condition) = parent.child("expression") {
                let original_infix = first_ancestor(visited, NodeKind::InfixExpression);
                let mut casts = Vec::new();
                for node in std::iter::once(condition).chain(condition.descendants().skip(1)) {
                    if node.is(NodeKind::CastExpression) {
                        casts.push(node);
                    }
                }
                for cast in casts {
                    if cast.start() <= visited.start() {
                        continue;
                    }
                    if identifier_name(cast.child("expression")) != identifier_name(Some(left)) {
                        continue;
                    }
                    if cast.type_binding().map(|b| b.key().to_owned()) != right_key || right_key.is_none() {
                        continue;
                    }
                    let mut infix = first_ancestor(cast, NodeKind::InfixExpression);
                    while let Some(candidate) = infix {
                        if Some(candidate) == original_infix {
                            break;
                        }
                        infix = first_ancestor(candidate, NodeKind::InfixExpression);
                    }
                    if let Some(infix) = infix {
                        let wanted = if positive { "&&" } else { "||" };
                        if infix.simple("operator") != Some(wanted) {
                            continue;
                        }
                    }
                    collector.to_replace.push(outside_parentheses(cast));
                }
            }
            if collector.has_result() {
                self.operations.push(Operation::Statement {
                    visited,
                    to_remove: collector.to_remove,
                    to_convert: collector.to_convert,
                    to_replace: collector.to_replace,
                    name: collector.variable_name.expect("name"),
                });
                return true;
            }
        }
        true
    }
}

struct ConditionalCollector<'a, 'o> {
    visited: Node<'a>,
    name: Node<'a>,
    right_key: Option<String>,
    replacement: Option<String>,
    to_replace: Vec<Node<'a>>,
    options: &'o BTreeMap<String, String>,
}

impl<'a> ConditionalCollector<'a, '_> {
    fn visit(&mut self, node: Node<'a>) {
        if node.is(NodeKind::SimpleName) {
            if node.location_is("expression") {
                if let Some(cast) = node.parent().filter(|p| p.is(NodeKind::CastExpression)) {
                    self.add_matching(cast, node);
                }
            }
            return;
        }
        for child in node.children() {
            self.visit(child);
        }
    }

    fn add_matching(&mut self, cast: Node<'a>, name: Node<'a>) {
        let cast_binding = cast.type_binding();
        if self.name.identifier() != name.identifier() || cast_binding.is_none() || cast_binding.map(|b| b.key().to_owned()) != self.right_key {
            return;
        }
        let to_replace = outside_parentheses(cast);
        if self.replacement.is_none() {
            let base: String = cast_binding.expect("binding").name().to_lowercase().chars().take(1).collect();
            if first_ancestor(name, NodeKind::MethodDeclaration).is_some() {
                self.replacement = Some(self.propose_local_name(&base, cast));
            }
        }
        let _ = self.visited;
        self.to_replace.push(to_replace);
    }

    /// `proposeLocalName` (the excluded names are always empty).
    fn propose_local_name(&self, base: &str, node: Node<'a>) -> String {
        let used: Vec<String> = ScopeAnalyzer::new(node.root()).used_variable_names(node.start(), node.length()).into_iter().collect();
        naming::suggest_variable_names(VarKind::Local, base, 0, &used, self.options, true).into_iter().next().unwrap_or_else(|| base.to_owned())
    }
}

/// `PatternMatchingForInstanceofFixCore.createCleanUp(unit)`.
pub fn cleanup(ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<CuRewrite> {
    let mut finder = Finder { options, operations: Vec::new() };
    finder.visit_blocks(ast.root());
    if finder.operations.is_empty() {
        return None;
    }
    let mut cu = CuRewrite::new(ast, options);
    for op in &finder.operations {
        match op {
            Operation::Statement { visited, to_remove, to_convert, to_replace, name } => {
                statement_operation(&mut cu, *visited, to_remove, to_convert, to_replace, *name)
            }
            Operation::Conditional { visited, to_replace, name } => conditional_operation(&mut cu.rewrite, *visited, to_replace, name),
        }
    }
    Some(cu)
}

/// `new PatternInstanceofExpression(left, TypePattern(SingleVariableDeclaration(type, name)))`.
fn new_pattern_instanceof(rw: &mut ASTRewrite, visited: Node<'_>, name: RNode, is_final: bool) -> RNode {
    let new_instanceof = rw.new_node(NodeKind::PatternInstanceofExpression);
    let left = rw.create_move_target(visited.child("leftOperand").expect("left").id);
    rw.put_child(new_instanceof, "leftOperand", left);
    let declaration = rw.new_node(NodeKind::SingleVariableDeclaration);
    rw.put_child(declaration, "name", name);
    let right = rw.create_move_target(visited.child("rightOperand").expect("right").id);
    rw.put_child(declaration, "type", right);
    if is_final {
        let modifiers = rw.new_modifiers(modifier::FINAL);
        rw.put_list(declaration, "modifiers", modifiers);
    }
    let pattern = rw.new_node(NodeKind::TypePattern);
    rw.put_child(pattern, "patternVariable2", declaration);
    rw.put_child(new_instanceof, "pattern", pattern);
    new_instanceof
}

/// `PatternMatchingForConditionalInstanceofFixOperation.rewriteAST`.
fn conditional_operation(rw: &mut ASTRewrite, visited: Node<'_>, to_replace: &[Node<'_>], name: &str) {
    let simple = rw.new_simple_name(name);
    let new_instanceof = new_pattern_instanceof(rw, visited, simple, false);
    rw.replace(RNode::Orig(visited.id), Some(new_instanceof));
    for expression in to_replace {
        let simple = rw.new_simple_name(name);
        rw.replace(RNode::Orig(expression.id), Some(simple));
    }
}

/// `PatternMatchingForInstanceofFixOperation.rewriteAST`.
fn statement_operation(cu: &mut CuRewrite, visited: Node<'_>, to_remove: &[Node<'_>], to_convert: &[Node<'_>], to_replace: &[Node<'_>], name: Node<'_>) {
    let rw = &mut cu.rewrite;
    // The `UNTOUCH_COMMENT` source ranges.
    rw.add_tight_source_node(visited.id);
    for statement in to_remove.iter().chain(to_convert) {
        rw.add_tight_source_node(statement.id);
    }
    let moved_name = rw.create_move_target(name.id);
    let all_final = to_remove.iter().all(|s| s.modifiers() & modifier::FINAL != 0);
    let new_instanceof = new_pattern_instanceof(rw, visited, moved_name, all_final);
    rw.replace(RNode::Orig(visited.id), Some(new_instanceof));

    for statement in to_remove {
        if can_have_siblings(*statement) || statement.location_is("elseStatement") {
            rw.remove(RNode::Orig(statement.id));
        } else {
            let block = rw.new_block(Vec::new());
            rw.replace(RNode::Orig(statement.id), Some(block));
        }
        cu.remover.register_removed_node(statement.id);
    }
    let rw = &mut cu.rewrite;
    for expression in to_replace {
        let copy = rw.create_copy_target(name.id);
        rw.replace(RNode::Orig(expression.id), Some(copy));
    }
    for statement in to_convert {
        let Some(fragment) = unique_fragment(Some(*statement)) else { continue };
        let (Some(fragment_name), Some(initializer)) = (fragment.child("name"), fragment.child("initializer")) else { continue };
        let left = rw.copy_subtree(RNode::Orig(fragment_name.id));
        let right = rw.copy_subtree(RNode::Orig(initializer.id));
        let assignment = rw.new_assignment(left, "=", right);
        let replacement = rw.new_expression_statement(assignment);
        rw.replace(RNode::Orig(statement.id), Some(replacement));
    }
    let _ = unparenthesed_expression;
}
