//! Port of the switch fixes of `LocalCorrectionsBaseSubProcessor`:
//! `getMissingEnumConstantCaseProposals`, `getMissingDefaultCaseProposal` and
//! `getCasesOmittedProposals`.

use crate::correction::{kind, messages, relevance, Change, Context, CuChange, ProblemLocation, Proposal};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::problem as p;
use crate::semantic_ast::{Node, NodeKind};

/// The case labels of a `SwitchCase` (`expressions()`).
const CASE_EXPRESSIONS: &str = "expression";

fn is_default(case: Node<'_>) -> bool {
    case.list(CASE_EXPRESSIONS).is_empty()
}

fn is_arrow(case: Node<'_>) -> bool {
    case.flag("switchLabeledRule")
}

/// A `switch` statement or expression with its selector at the problem.
fn switch_of<'a>(ctx: &'a Context, problem: &ProblemLocation) -> Option<Node<'a>> {
    let selected = problem.covering_node(ctx.ast())?;
    if !selected.kind().is_expression() || !selected.location_is("expression") {
        return None;
    }
    selected.parent().filter(|parent| matches!(parent.kind(), NodeKind::SwitchStatement | NodeKind::SwitchExpression))
}

fn new_case(rw: &mut ASTRewrite, arrow: bool) -> RNode {
    let case = rw.new_node(NodeKind::SwitchCase);
    rw.put_simple(case, "switchLabeledRule", if arrow { "true" } else { "false" })
}

/// `getThrowForUnexpectedDefault` / `getThrowForUnsupportedCase`.
fn new_throw(rw: &mut ASTRewrite, switch_expression: Node<'_>, exception: &str, text: &str) -> RNode {
    let creation = rw.new_node(NodeKind::ClassInstanceCreation);
    let name = rw.new_simple_name(exception);
    let typ = rw.new_simple_type(name);
    rw.put_child(creation, "type", typ);
    let literal = rw.new_node(NodeKind::StringLiteral);
    rw.put_simple(literal, "escapedValue", &format!("\"{text}\""));
    let selector = rw.create_copy_target(switch_expression.id);
    let sum = rw.new_infix_expression(literal, "+", selector);
    rw.put_list(creation, "arguments", vec![sum]);
    let throw = rw.new_node(NodeKind::ThrowStatement);
    rw.put_child(throw, "expression", creation);
    throw
}

/// `ListRewrite.insertAt(node, index)`: a statement is bound to the previous sibling by default.
fn insert_at(rw: &mut ASTRewrite, parent: RNode, node: RNode, index: i32) {
    rw.list_insert_at(parent, "statements", node, index);
    rw.set_insert_bound_to_previous(node);
}

/// `ListRewrite.insertLast(node)`.
fn insert_last(rw: &mut ASTRewrite, parent: RNode, node: RNode) {
    rw.list_insert_last(parent, "statements", node);
    rw.set_insert_bound_to_previous(node);
}

/// `ListRewrite.insertBefore(node, element)`: never bound to the previous sibling.
fn insert_before(rw: &mut ASTRewrite, parent: RNode, node: RNode, element: RNode) {
    rw.list_insert_before(parent, "statements", node, element);
}

fn proposal(label: &str, relevance: i32, rw: ASTRewrite) -> Proposal {
    Proposal::new(label, kind::QUICK_FIX, relevance, Change::Cu(vec![CuChange::rewrite(rw)]))
}

/// `getMissingEnumConstantCaseProposals(context, problem, proposals)`.
pub fn missing_enum_constant_case_proposals(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let label = messages::correction("LocalCorrectionsSubProcessor_add_missing_cases_description");
    if proposals.iter().any(|existing| existing.name == label) {
        return;
    }
    let Some(parent) = switch_of(ctx, problem) else { return };
    let Some(binding) = parent.child("expression").and_then(|e| e.type_binding()) else { return };
    if !binding.is_enum() {
        return;
    }
    // evaluateMissingSwitchCases
    let mut missing: Vec<String> = binding.declared_fields().unwrap_or_default().into_iter().filter(|f| f.is_enum_constant()).map(|f| f.name().to_owned()).collect();
    let mut has_default = false;
    for statement in parent.list("statements") {
        if !statement.is(NodeKind::SwitchCase) {
            continue;
        }
        let labels = statement.list(CASE_EXPRESSIONS);
        if labels.is_empty() {
            has_default = true;
        }
        for label in labels {
            if label.is(NodeKind::SimpleName) {
                let name = label.identifier();
                missing.retain(|m| *m != name);
            }
        }
    }
    if missing.is_empty() && has_default {
        return;
    }
    create_missing_case_proposals(ctx, parent, Some(problem), missing, proposals);
}

/// `createMissingCaseProposals(context, parent, problem, enumConstNames, proposals)`.
fn create_missing_case_proposals(ctx: &Context, parent: Node<'_>, problem: Option<&ProblemLocation>, enum_names: Vec<String>, proposals: &mut Vec<Proposal>) {
    let statements = parent.list("statements");
    let Some(expression) = parent.child("expression") else { return };
    let mut default_index = statements.len() as i32;
    let mut new_case_format = false;
    let mut has_default = false;
    for (i, statement) in statements.iter().enumerate() {
        if statement.is(NodeKind::SwitchCase) {
            new_case_format = is_arrow(*statement);
            if is_default(*statement) {
                has_default = true;
                default_index = i as i32;
                break;
            }
        }
    }
    let original_default_index = default_index;
    let despite_default = problem.is_some_and(|p| p.problem_id == p::SwitchExpressionMissingEnumConstantCaseDespiteDefault);

    if !enum_names.is_empty() {
        let mut rw = ASTRewrite::new(ctx.ast.clone());
        let parent_node = RNode::Orig(parent.id);
        let is_expression = parent.is(NodeKind::SwitchExpression);
        if new_case_format {
            let case = new_case(&mut rw, true);
            let labels: Vec<RNode> = enum_names.iter().map(|n| rw.new_name(n)).collect();
            rw.put_list(case, CASE_EXPRESSIONS, labels);
            insert_at(&mut rw, parent_node, case, default_index);
            default_index += 1;
            if despite_default {
                let throw = new_throw(&mut rw, expression, "UnsupportedOperationException", "Unimplemented case: ");
                insert_at(&mut rw, parent_node, throw, default_index);
                default_index += 1;
            } else if has_default && (original_default_index as usize) + 1 < statements.len() {
                // copy the default's statements (the list rewrite does not format added blocks properly)
                let first = statements[original_default_index as usize + 1];
                let last = statements[statements.len() - 1];
                let text = ctx.ast.substring(first.start(), last.end());
                let block = rw.create_string_placeholder(&text, NodeKind::Block);
                insert_at(&mut rw, parent_node, block, default_index);
                default_index += 1;
            } else {
                let throw = new_throw(&mut rw, expression, "UnsupportedOperationException", "Unimplemented case: ");
                insert_at(&mut rw, parent_node, throw, default_index);
                default_index += 1;
            }
        } else {
            for name in &enum_names {
                let case = new_case(&mut rw, false);
                let label = rw.new_name(name);
                rw.put_list(case, CASE_EXPRESSIONS, vec![label]);
                insert_at(&mut rw, parent_node, case, default_index);
                default_index += 1;
                if despite_default {
                    rw.put_simple(case, "switchLabeledRule", "true");
                    let throw = new_throw(&mut rw, expression, "UnsupportedOperationException", "Unimplemented case: ");
                    insert_at(&mut rw, parent_node, throw, default_index);
                    default_index += 1;
                }
                if !has_default {
                    match statements.first() {
                        Some(first) => {
                            let arrow = is_arrow(*first);
                            rw.put_simple(case, "switchLabeledRule", if arrow { "true" } else { "false" });
                            if arrow || is_expression {
                                let throw = new_throw(&mut rw, expression, "UnsupportedOperationException", "Unimplemented case: ");
                                insert_last(&mut rw, parent_node, throw);
                            } else {
                                let brk = rw.new_node(NodeKind::BreakStatement);
                                insert_at(&mut rw, parent_node, brk, default_index);
                            }
                        }
                        None => {
                            let brk = rw.new_node(NodeKind::BreakStatement);
                            insert_at(&mut rw, parent_node, brk, default_index);
                        }
                    }
                    default_index += 1;
                }
            }
        }
        if !has_default {
            let case = new_case(&mut rw, new_case_format);
            insert_at(&mut rw, parent_node, case, default_index);
            default_index += 1;
            match statements.first() {
                Some(first) => {
                    let arrow = is_arrow(*first);
                    rw.put_simple(case, "switchLabeledRule", if arrow { "true" } else { "false" });
                    if arrow || is_expression {
                        let throw = new_throw(&mut rw, expression, "IllegalArgumentException", "Unexpected value: ");
                        insert_last(&mut rw, parent_node, throw);
                    } else {
                        let brk = rw.new_node(NodeKind::BreakStatement);
                        insert_at(&mut rw, parent_node, brk, default_index);
                    }
                }
                None => {
                    let brk = rw.new_node(NodeKind::BreakStatement);
                    insert_at(&mut rw, parent_node, brk, default_index);
                }
            }
        }
        proposals.push(proposal(messages::correction("LocalCorrectionsSubProcessor_add_missing_cases_description"), relevance::ADD_MISSING_CASE_STATEMENTS, rw));
    }
    if !has_default {
        create_missing_default_proposal(ctx, parent, proposals);
    }
}

/// `getMissingDefaultCaseProposal(context, problem, proposals)`.
pub fn missing_default_case_proposal(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(parent) = switch_of(ctx, problem) else { return };
    if parent.list("statements").iter().any(|s| s.is(NodeKind::SwitchCase) && is_default(*s)) {
        return;
    }
    create_missing_default_proposal(ctx, parent, proposals);
}

/// `createMissingDefaultProposal(context, parent, proposals)`.
fn create_missing_default_proposal(ctx: &Context, parent: Node<'_>, proposals: &mut Vec<Proposal>) {
    let statements = parent.list("statements");
    let Some(expression) = parent.child("expression") else { return };
    let parent_node = RNode::Orig(parent.id);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let case = new_case(&mut rw, false);
    insert_last(&mut rw, parent_node, case);
    let mut offer_switch_label = false;
    let arrow = statements.first().is_some_and(|first| is_arrow(*first));
    rw.put_simple(case, "switchLabeledRule", if arrow { "true" } else { "false" });
    if arrow || parent.is(NodeKind::SwitchExpression) {
        let throw = new_throw(&mut rw, expression, "IllegalArgumentException", "Unexpected value: ");
        insert_last(&mut rw, parent_node, throw);
    } else {
        let brk = rw.new_node(NodeKind::BreakStatement);
        insert_last(&mut rw, parent_node, brk);
        offer_switch_label = statements.is_empty();
    }
    proposals.push(proposal(messages::correction("LocalCorrectionsSubProcessor_add_default_case_description"), relevance::ADD_MISSING_DEFAULT_CASE, rw));

    if offer_switch_label {
        let mut rw = ASTRewrite::new(ctx.ast.clone());
        let case = new_case(&mut rw, true);
        insert_last(&mut rw, parent_node, case);
        let block = rw.create_string_placeholder("{}", NodeKind::Block);
        insert_last(&mut rw, parent_node, block);
        proposals.push(proposal(messages::correction("LocalCorrectionsSubProcessor_add_default_case_label_description"), relevance::ADD_MISSING_DEFAULT_CASE, rw));
    }
}

/// `getCasesOmittedProposals(context, problem, proposals)`.
pub fn cases_omitted_proposals(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(parent) = switch_of(ctx, problem).filter(|p| p.is(NodeKind::SwitchStatement)) else { return };
    for statement in parent.list("statements") {
        if statement.is(NodeKind::SwitchCase) && is_default(statement) {
            let mut rw = ASTRewrite::new(ctx.ast.clone());
            let comment = rw.create_string_placeholder("//$CASES-OMITTED$", NodeKind::EmptyStatement);
            insert_before(&mut rw, RNode::Orig(parent.id), comment, RNode::Orig(statement.id));
            proposals.push(proposal(messages::correction("LocalCorrectionsSubProcessor_insert_cases_omitted"), relevance::INSERT_CASES_OMITTED, rw));
            break;
        }
    }
}
