//! The modern-Java clean ups of jdt.ls' `CleanUpRegistry`: `switchExpression`,
//! `instanceofPatternMatch`, `lambdaExpressionFromAnonymousClass`,
//! `tryWithResource`, `useSwitchForInstanceofPattern` and `stringConcatToTextBlock`.
//! Each one is the `createCleanUp` of its jdt.ui `*FixCore`: all the
//! operations of the unit are rewritten into one change.

pub(crate) mod dom;
mod pattern_matching;
mod try_with_resource;

use crate::analysis::dispatcher::{Dispatcher, RequestContext};
use crate::correction::quick_assist::{pattern_switch, switch_expression, text_block};
use crate::correction::CuChange;
use crate::refactoring::extract_temp::CuRewrite;
use crate::rewrite::text_edit::EditTree;
use crate::semantic_ast::{Ast, Node, NodeKind};
use std::collections::BTreeMap;
use std::sync::Arc;
use tower_lsp::lsp_types::Url;

/// The `ISimpleCleanUp`s of this module.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    SwitchExpression,
    InstanceofPatternMatch,
    LambdaExpression,
    TryWithResource,
    PatternInstanceofToSwitch,
    StringConcatToTextBlock,
    /// `LambdaExpressionAndMethodRefCleanUp`.
    SimplifyLambda,
}

/// `ISimpleCleanUp.getIdentifiers()`.
pub(super) fn lookup(id: &str) -> Option<Kind> {
    match id {
        "switchExpression" | "cleanup.convert_to_switch_expressions" => Some(Kind::SwitchExpression),
        "instanceofPatternMatch" | "cleanup.instanceof" => Some(Kind::InstanceofPatternMatch),
        "lambdaExpressionFromAnonymousClass" | "cleanup.use_lambda" => Some(Kind::LambdaExpression),
        "tryWithResource" | "cleanup.try_with_resource" => Some(Kind::TryWithResource),
        "useSwitchForInstanceofPattern" | "cleanup.switch_for_instanceof_pattern" => Some(Kind::PatternInstanceofToSwitch),
        "stringConcatToTextBlock" | "cleanup.stringconcat_to_textblock" => Some(Kind::StringConcatToTextBlock),
        "lambdaExpression" | "cleanup.simplify_lambda_expression_and_method_ref" => Some(Kind::SimplifyLambda),
        _ => None,
    }
}

/// `ICleanUpFix.createChange`: `None` when the clean up has nothing to do.
pub(super) fn create_fix(kind: Kind, ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<CuChange> {
    match kind {
        Kind::SwitchExpression => {
            let (rewrite, imports) = switch_expression::cleanup_rewrite(ast, options)?;
            Some(CuChange::rewrite(rewrite).with_imports(imports))
        }
        Kind::PatternInstanceofToSwitch => {
            let (rewrite, imports) = pattern_switch::cleanup_rewrite(ast, options)?;
            Some(CuChange::rewrite(rewrite).with_imports(imports))
        }
        Kind::StringConcatToTextBlock => {
            let rewrite = text_block::cleanup_rewrite(ast, options)?;
            Some(CuChange::rewrite(rewrite))
        }
        Kind::InstanceofPatternMatch => pattern_matching::cleanup(ast, options).map(CuRewrite::into_change),
        Kind::TryWithResource => try_with_resource::cleanup(ast, options).map(CuRewrite::into_change),
        Kind::LambdaExpression => lambda_expressions(ast, options).map(CuRewrite::into_change),
        Kind::SimplifyLambda => {
            let (rewrite, imports) = crate::correction::quick_assist::method_ref::create_clean_up(ast, options)?;
            Some(CuChange::rewrite(rewrite).with_imports(imports))
        }
    }
}

/// `LambdaExpressionsFixCore.createCleanUp(unit, true, false, false)`.
fn lambda_expressions(ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<CuRewrite> {
    fn collect<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
        // FunctionalAnonymousClassesFinder.visit(ClassInstanceCreation)
        if node.is(NodeKind::ClassInstanceCreation) && crate::refactoring::lambda_fix::functional_anonymous(node) == Some(false) {
            out.push(node);
        }
        for child in node.children() {
            collect(child, out);
        }
    }
    let mut convertible = Vec::new();
    collect(ast.root(), &mut convertible);
    if convertible.is_empty() {
        return None;
    }
    // Process nested anonymous classes first.
    convertible.reverse();
    let mut cu = CuRewrite::new(ast, options);
    crate::refactoring::lambda_fix::create_lambdas(&mut cu, ast, options, convertible, false);
    Some(cu)
}

/// The text of the working copy after `change`.
pub(super) async fn apply(
    mut change: CuChange,
    dispatcher: &Dispatcher,
    uri: &Url,
    context: &RequestContext,
    options: &BTreeMap<String, String>,
) -> anyhow::Result<String> {
    let mut root = EditTree::new();
    if let Some(rewrite) = &change.rewrite {
        let tree = crate::rewrite::formatter::rewrite_with_bridge(rewrite, options, dispatcher)
            .await
            .map_err(|error| anyhow::anyhow!("rewrite failed: {error}"))?;
        root.add_tree(&tree).map_err(|error| anyhow::anyhow!("{}", error.0))?;
    }
    if let Some(imports) = change.imports.as_mut() {
        let types = super::organize_imports::operation::search_types(dispatcher, uri, context).await;
        let tree = imports.rewrite_imports(&types).map_err(|error| anyhow::anyhow!("{}", error.0))?;
        root.add_tree(&tree).map_err(|error| anyhow::anyhow!("{}", error.0))?;
    }
    Ok(String::from_utf16_lossy(&root.apply(&change.ast.source)))
}
