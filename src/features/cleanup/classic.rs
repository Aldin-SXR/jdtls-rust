//! The classic jdt.ui clean ups that jdt.ls registers in `CleanUpRegistry`:
//! `MemberAccessUsesThisCleanUp`, `StaticAccessUsesClassNameCleanUp`,
//! `AddOverrideAnnotationCleanUp`, `AddDeprecatedAnnotationCleanUp`,
//! `VariableDeclarationFixCleanup`, `RedundantModifiersCleanUp` and
//! `RenameUnusedLocalVariableCleanup`. Each produces the fix of its
//! jdt.ui `*FixCore` as an `ASTRewrite` (plus an `ImportRewrite`).

mod code_style;
mod java50;
mod redundant_code;
mod redundant_modifiers;
mod rename_unused;
mod semantic_matcher;

use crate::analysis::dispatcher::RequestContext;
use crate::rewrite::import_rewrite::ImportRewrite;
use crate::rewrite::text_edit::EditTree;
use crate::rewrite::ASTRewrite;
use crate::semantic_ast::Ast;
use std::collections::BTreeMap;
use std::sync::Arc;

const MISSING_OVERRIDE_ANNOTATION: &str = "org.eclipse.jdt.core.compiler.problem.missingOverrideAnnotation";
const MISSING_DEPRECATED_ANNOTATION: &str = "org.eclipse.jdt.core.compiler.problem.missingDeprecatedAnnotation";
const UNUSED_LAMBDA_PARAMETER: &str = "org.eclipse.jdt.core.compiler.problem.unusedLambdaParameter";
const UNUSED_LOCAL: &str = "org.eclipse.jdt.core.compiler.problem.unusedLocal";

/// The `ISimpleCleanUp`s of this module.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    AddOverride,
    AddDeprecated,
    QualifyMembers,
    QualifyStaticMembers,
    AddFinalModifier,
    RedundantModifiers,
    RenameUnusedLocalVariables,
    RedundantSuperCall,
    RedundantIfCondition,
    RedundantFallingThroughBlockEnd,
    RedundantComparisonStatement,
}

/// `ISimpleCleanUp.getIdentifiers()`.
pub(super) fn lookup(id: &str) -> Option<Kind> {
    match id {
        "addOverride" | "cleanup.add_missing_override_annotations" => Some(Kind::AddOverride),
        "addDeprecated" | "cleanup.add_missing_deprecated_annotations" => Some(Kind::AddDeprecated),
        "qualifyMembers" => Some(Kind::QualifyMembers),
        "qualifyStaticMembers" => Some(Kind::QualifyStaticMembers),
        "addFinalModifier" | "cleanup.make_variable_declarations_final" => Some(Kind::AddFinalModifier),
        "redundantModifiers" | "cleanup.remove_redundant_modifiers" => Some(Kind::RedundantModifiers),
        "renameUnusedLocalVariables" | "cleanup.remove_unused_local_variables" | "cleanup.remove_unused_code_local_variables" => Some(Kind::RenameUnusedLocalVariables),
        "redundantSuperCall" | "cleanup.no_super" => Some(Kind::RedundantSuperCall),
        "redundantIfCondition" | "cleanup.if_condition" => Some(Kind::RedundantIfCondition),
        "redundantFallingThroughBlockEnd" | "cleanup.redundant_falling_through_block_end" => Some(Kind::RedundantFallingThroughBlockEnd),
        "redundantComparisonStatement" | "cleanup.comparison_statement" => Some(Kind::RedundantComparisonStatement),
        _ => None,
    }
}

/// `ISimpleCleanUp.getRequiredCompilerMarkers()`.
pub(super) fn required_compiler_markers(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::AddOverride => &[MISSING_OVERRIDE_ANNOTATION],
        Kind::AddDeprecated => &[MISSING_DEPRECATED_ANNOTATION],
        Kind::RenameUnusedLocalVariables => &[UNUSED_LAMBDA_PARAMETER, UNUSED_LOCAL],
        _ => &[],
    }
}

/// The fix of a clean up: `CompilationUnitRewrite.createChange`.
pub(super) struct Fix {
    rewrite: ASTRewrite,
    imports: Option<ImportRewrite>,
}

impl Fix {
    fn new(rewrite: ASTRewrite) -> Self {
        Fix { rewrite, imports: None }
    }
}

/// `ISimpleCleanUp.createFix(context)`; `None` when the clean up has nothing to do.
pub(super) fn create_fix(kind: Kind, ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<Fix> {
    match kind {
        Kind::AddOverride => java50::create_clean_up(ast, true, true, false),
        Kind::AddDeprecated => java50::create_clean_up(ast, false, false, true),
        Kind::QualifyMembers => code_style::create_clean_up(ast, options, code_style::Flags { add_this: true, qualify_method: true, ..Default::default() }),
        Kind::QualifyStaticMembers => {
            code_style::create_clean_up(ast, options, code_style::Flags { qualify_static_field: true, qualify_static_method: true, ..Default::default() })
        }
        Kind::AddFinalModifier => crate::correction::final_modifiers::create_clean_up(ast, true, true, true).map(Fix::new),
        Kind::RedundantModifiers => redundant_modifiers::create_clean_up(ast),
        Kind::RenameUnusedLocalVariables => rename_unused::create_clean_up(ast, options),
        Kind::RedundantSuperCall => redundant_code::redundant_super_call(ast),
        Kind::RedundantIfCondition => redundant_code::redundant_if_condition(ast),
        Kind::RedundantFallingThroughBlockEnd => redundant_code::redundant_falling_through_block_end(ast),
        Kind::RedundantComparisonStatement => redundant_code::redundant_comparison_statement(ast),
    }
}

/// `fix.createChange(monitor).getEdit()` applied to the unit's text.
pub(super) async fn apply(
    fix: Fix,
    dispatcher: &crate::analysis::dispatcher::Dispatcher,
    uri: &tower_lsp::lsp_types::Url,
    context: &RequestContext,
    options: &BTreeMap<String, String>,
) -> anyhow::Result<String> {
    let ast = fix.rewrite.ast.clone();
    let mut root = EditTree::new();
    let tree = crate::rewrite::formatter::rewrite_with_bridge(&fix.rewrite, options, dispatcher)
        .await
        .map_err(|error| anyhow::anyhow!("rewrite failed: {error}"))?;
    root.add_tree(&tree).map_err(|error| anyhow::anyhow!("{}", error.0))?;
    if let Some(mut imports) = fix.imports {
        // `ImportRewrite.rewriteImports` searches the project for types that would
        // conflict when an import is reduced to an on-demand one.
        let types = crate::features::organize_imports::operation::search_types(dispatcher, uri, context).await;
        let tree = imports.rewrite_imports(&types).map_err(|error| anyhow::anyhow!("{}", error.0))?;
        root.add_tree(&tree).map_err(|error| anyhow::anyhow!("{}", error.0))?;
    }
    Ok(String::from_utf16_lossy(&root.apply(&ast.source)))
}

/// `JavaModelUtil.is22OrHigher(project)`: the project's compiler compliance.
pub(super) fn is_22_or_higher(options: &BTreeMap<String, String>) -> bool {
    let compliance = options.get("org.eclipse.jdt.core.compiler.compliance").map(String::as_str).unwrap_or("1.8");
    let version = compliance.strip_prefix("1.").unwrap_or(compliance);
    version.split('.').next().and_then(|major| major.parse::<u32>().ok()).is_some_and(|major| major >= 22)
}
