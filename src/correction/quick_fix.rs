//! Port of jdt.ls `QuickFixProcessor` (the problem id → sub-processor
//! dispatch) and `NonProjectFixProcessor`.

use std::collections::HashSet;

use serde_json::json;
use tower_lsp::lsp_types::{CodeAction, CodeActionOrCommand, Command};

use super::edit::Env;
use super::handler::{Entry, Request};
use super::{kind, messages, ProblemLocation, Proposal};
use super::annotation_fixes as annotations;
use super::null_annotations as null;
use crate::semantic_ast::problem as p;
use crate::semantic_ast::NodeKind;

/// `DiagnosticsHandler.NON_PROJECT_JAVA_FILE` / `NOT_ON_CLASSPATH`.
pub const NON_PROJECT_JAVA_FILE: i32 = 0x10;
pub const NOT_ON_CLASSPATH: i32 = 0x20;

/// `NonProjectFixProcessor.getCorrections`.
pub fn non_project_fixes(env: &Env<'_>, req: &Request<'_>) -> Vec<Entry> {
    let mut out = Vec::new();
    let uri = req.uri.as_str();
    for loc in &req.locations {
        if loc.problem_id == NON_PROJECT_JAVA_FILE || loc.problem_id == NOT_ON_CLASSPATH {
            let syntax_only = !env.lifecycle.is_only_syntax_reported(&req.uri);
            let (file, session) = if syntax_only {
                ("ReportSyntaxErrorsForThisFile", "ReportSyntaxErrorsForAnyNonProjectFile")
            } else {
                ("ReportAllErrorsForThisFile", "ReportAllErrorsForAnyNonProjectFile")
            };
            out.push(diagnostics_fix(messages::ls_action(file), uri, "thisFile", syntax_only));
            out.push(diagnostics_fix(messages::ls_action(session), uri, "anyNonProjectFile", syntax_only));
        }
    }
    out
}

fn diagnostics_fix(message: &str, uri: &str, scope: &str, syntax_only: bool) -> Entry {
    let command = Command {
        title: message.to_owned(),
        command: "java.project.refreshDiagnostics".into(),
        arguments: Some(vec![json!(uri), json!(scope), json!(syntax_only)]),
    };
    if crate::features::client_caps::supported_code_action_kind(kind::QUICK_FIX) {
        let ca = CodeAction {
            title: message.to_owned(),
            kind: Some(kind::QUICK_FIX.into()),
            command: Some(command),
            diagnostics: Some(Vec::new()),
            ..Default::default()
        };
        Entry { action: CodeActionOrCommand::CodeAction(ca), data: None }
    } else {
        Entry::command(command)
    }
}

/// `QuickFixProcessor.handledProblems`: one location per problem id (and
/// `UndefinedName` is skipped when an `UndefinedType` has the same arguments).
fn handled(location: &ProblemLocation, locations: &[ProblemLocation], handled: &mut HashSet<i32>) -> bool {
    let id = location.problem_id;
    if handled.contains(&id) {
        return false;
    }
    if id == p::UndefinedName && locations.iter().any(|l| l.problem_id == p::UndefinedType && l.arguments == location.arguments) {
        handled.insert(id);
        return false;
    }
    handled.insert(id)
}

/// `QuickFixProcessor.getCorrections`.
pub async fn corrections(env: &Env<'_>, req: &Request<'_>) -> Vec<Proposal> {
    let mut proposals = Vec::new();
    let mut seen = HashSet::new();
    for loc in &req.locations {
        if handled(loc, &req.locations, &mut seen) {
            process(env, req, loc, &mut proposals).await;
        }
    }
    proposals
}

/// `QuickFixProcessor.process`.
async fn process(env: &Env<'_>, req: &Request<'_>, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let id = problem.problem_id;
    if id == 0 {
        return;
    }
    let ctx = &req.context;
    match id {
        p::UnusedImport | p::DuplicateImport | p::CannotImportPackage | p::ConflictingImport => super::reorg::remove_import_statement_proposals(ctx, problem, proposals),
        p::ImportNotFound => {
            super::reorg::remove_import_statement_proposals(ctx, problem, proposals);
            super::requires_module::import_not_found(env, ctx, problem, proposals).await;
        }
        p::NotAccessibleType => {
            if !super::requires_module::import_not_found(env, ctx, problem, proposals).await {
                if let Some(name) = problem.covered_node(ctx.ast()).filter(|n| n.is(NodeKind::SimpleName) || n.is(NodeKind::QualifiedName)) {
                    super::requires_module::requires_module(env, ctx, name, super::relevance::IMPORT_NOT_FOUND_ADD_REQUIRES_MODULE, proposals, true).await;
                }
            }
        }
        p::PublicClassMustMatchFileName => super::reorg::wrong_type_name_proposals(env, ctx, problem, proposals).await,
        p::PackageIsNotExpectedPackage => super::reorg::wrong_package_decl_name_proposals(env, ctx, problem, proposals).await,
        p::FeatureNotSupported => super::reorg::need_higher_compliance_proposals(env, ctx, problem, proposals, None).await,
        p::MultiConstantCaseLabelsNotSupported => super::reorg::need_higher_compliance_proposals(env, ctx, problem, proposals, Some("14")).await,
        p::LocalVariableHidingLocalVariable
        | p::LocalVariableHidingField
        | p::FieldHidingLocalVariable
        | p::FieldHidingField
        | p::ArgumentHidingLocalVariable
        | p::ArgumentHidingField
        | p::UseAssertAsAnIdentifier
        | p::UseEnumAsAnIdentifier
        | p::RedefinedLocal
        | p::RedefinedArgument
        | p::DuplicateField
        | p::DuplicateMethod
        | p::DuplicateTypeVariable
        | p::DuplicateNestedType
        | p::LambdaRedeclaresLocal
        | p::LambdaRedeclaresArgument => super::local_corrections::invalid_variable_names(ctx, problem, proposals),
        p::UnusedObjectAllocation => super::local_corrections::unused_allocation(env, ctx, problem, proposals).await,
        p::UnterminatedString => super::local_corrections::add_quote(ctx, problem, proposals),
        p::InvalidOperator => super::local_corrections::invalid_operator(ctx, problem, proposals),
        p::ExpressionShouldBeAVariable => super::local_corrections::expression_variable(env, ctx, problem, proposals).await,
        p::UnnecessaryNLSTag => super::local_corrections::unnecessary_tag(ctx, problem, proposals),
        p::UnusedPrivateMethod | p::UnusedPrivateConstructor | p::UnusedPrivateType | p::UnusedPrivateField
        | p::LocalVariableIsNeverUsed | p::ArgumentIsNeverUsed | p::LambdaParameterIsNeverUsed => super::local_corrections::unused_member(env, ctx, problem, proposals).await,
        p::UnusedTypeParameter => super::local_corrections::unused_type_parameter(env, ctx, problem, proposals).await,
        p::UnclosedCloseable | p::PotentiallyUnclosedCloseable => super::local_corrections::resource_proposals(env, ctx, problem, proposals).await,
        p::UnhandledException | p::UnhandledExceptionOnAutoClose => super::local_corrections::uncaught_exception(env, ctx, problem, proposals).await,
        p::UnreachableCatch | p::InvalidCatchBlockSequence | p::InvalidUnionTypeReferenceSequence => super::local_corrections::unreachable_catch(ctx, problem, proposals),
        p::UnusedMethodDeclaredThrownException | p::UnusedConstructorDeclaredThrownException => super::local_corrections::unnecessary_throws(env, ctx, problem, proposals).await,
        p::RedundantSuperinterface => super::local_corrections::redundant_super_interface(ctx, problem, proposals),
        p::NonStaticAccessToStaticField
        | p::NonStaticAccessToStaticMethod
        | p::NonStaticOrAlienTypeReceiver
        | p::IndirectAccessToStaticField
        | p::IndirectAccessToStaticMethod => super::local_corrections::correct_access_to_static(env, ctx, problem, proposals).await,
        p::StaticMethodRequested | p::NonStaticFieldFromStaticInvocation | p::InstanceMethodDuringConstructorInvocation | p::InstanceFieldDuringConstructorInvocation => {
            if matches!(id, p::StaticMethodRequested | p::NonStaticFieldFromStaticInvocation) {
                super::local_corrections::static_reference::object_reference(env, ctx, problem, proposals).await;
                super::local_corrections::static_reference::variable_reference(env, ctx, problem, proposals).await;
                super::local_corrections::static_reference::new_object(env, ctx, problem, proposals).await;
            }
            super::modifier_corrections::non_accessible_reference(env, ctx, problem, proposals, super::modifier_corrections::TO_STATIC, super::relevance::CHANGE_MODIFIER_TO_STATIC).await
        }
        p::NonBlankFinalLocalAssignment
        | p::DuplicateFinalLocalInitialization
        | p::FinalFieldAssignment
        | p::DuplicateBlankFinalFieldInitialization
        | p::AnonymousClassCannotExtendFinalClass
        | p::ClassExtendFinalClass => {
            super::modifier_corrections::non_accessible_reference(env, ctx, problem, proposals, super::modifier_corrections::TO_NON_FINAL, super::relevance::REMOVE_FINAL_MODIFIER).await
        }
        p::NotVisibleField => {
            super::getter_setter::add_getter_setter_proposal(env, ctx, problem, proposals, super::relevance::GETTER_SETTER_NOT_VISIBLE_FIELD).await;
            super::modifier_corrections::non_accessible_reference(env, ctx, problem, proposals, super::modifier_corrections::TO_VISIBLE, super::relevance::CHANGE_VISIBILITY).await
        }
        p::NotVisibleMethod | p::NotVisibleConstructor | p::NotVisibleType | p::JavadocNotVisibleType => {
            super::modifier_corrections::non_accessible_reference(env, ctx, problem, proposals, super::modifier_corrections::TO_VISIBLE, super::relevance::CHANGE_VISIBILITY).await
        }
        p::NeedToEmulateFieldReadAccess | p::NeedToEmulateFieldWriteAccess | p::NeedToEmulateMethodAccess | p::NeedToEmulateConstructorAccess => {
            super::modifier_corrections::non_accessible_reference(env, ctx, problem, proposals, super::modifier_corrections::TO_NON_PRIVATE, super::relevance::CHANGE_VISIBILITY_TO_NON_PRIVATE).await
        }
        p::SealedMissingClassModifier | p::SealedMissingInterfaceModifier => super::modifier_corrections::sealed_missing_modifier(ctx, problem, proposals),
        p::SealedNotDirectSuperInterface | p::SealedNotDirectSuperClass => super::modifier_corrections::sealed_as_direct_super_type(env, ctx, problem, proposals).await,
        p::SealedSuperClassDoesNotPermit | p::SealedSuperInterfaceDoesNotPermit => super::modifier_corrections::type_as_permitted_sub_type(env, ctx, problem, proposals).await,
        p::InheritedMethodReducesVisibility | p::MethodReducesVisibility | p::OverridingNonVisibleMethod => {
            super::modifier_corrections::change_overridden_modifier(env, ctx, problem, proposals, super::modifier_corrections::TO_VISIBLE).await
        }
        p::FinalMethodCannotBeOverridden => super::modifier_corrections::change_overridden_modifier(env, ctx, problem, proposals, super::modifier_corrections::TO_NON_FINAL).await,
        p::CannotOverrideAStaticMethodWithAnInstanceMethod => {
            super::modifier_corrections::change_overridden_modifier(env, ctx, problem, proposals, super::modifier_corrections::TO_NON_STATIC).await
        }
        p::CannotHideAnInstanceMethodWithAStaticMethod
        | p::IllegalModifierForInterfaceMethod
        | p::IllegalModifierForInterface
        | p::IllegalModifierForClass
        | p::IllegalModifierForInterfaceField
        | p::UnexpectedStaticModifierForField
        | p::IllegalModifierCombinationFinalVolatileForField
        | p::IllegalModifierForMemberInterface
        | p::IllegalModifierForMemberClass
        | p::IllegalModifierForLocalClass
        | p::IllegalModifierForArgument
        | p::IllegalModifierForField
        | p::IllegalModifierForMethod
        | p::IllegalModifierForConstructor
        | p::IllegalModifierForVariable
        | p::IllegalModifierForEnum
        | p::IllegalModifierForEnumConstant
        | p::IllegalModifierForEnumConstructor
        | p::IllegalModifierForMemberEnum
        | p::IllegalVisibilityModifierForInterfaceMemberType
        | p::UnexpectedStaticModifierForMethod
        | p::IllegalModifierForInterfaceMethod18 => super::modifier_corrections::remove_invalid_modifiers(ctx, problem, proposals, super::relevance::REMOVE_INVALID_MODIFIERS),
        p::UninitializedBlankFinalField => super::local_corrections::initialize_final_field_proposals(env, ctx, problem, proposals).await,
        p::MissingValueForAnnotationMember => {
            let options = env.options(&ctx.ast.uri).await;
            super::local_corrections::missing_annotation_attributes_proposals(ctx, &options, problem, proposals)
        }
        p::MissingEnumConstantCase | p::MissingEnumDefaultCase | p::SwitchExpressionsYieldMissingEnumConstantCase => super::local_corrections::missing_enum_constant_case_proposals(ctx, problem, proposals),
        p::MissingDefaultCase => super::local_corrections::missing_default_case_proposal(ctx, problem, proposals),
        p::MissingEnumConstantCaseDespiteDefault => {
            super::local_corrections::missing_enum_constant_case_proposals(ctx, problem, proposals);
            super::local_corrections::cases_omitted_proposals(ctx, problem, proposals);
        }
        p::EnhancedSwitchMissingDefault | p::SwitchExpressionsYieldMissingDefaultCase => super::modifier_corrections::permitted_types(env, ctx, problem, proposals).await,
        p::OverridingDeprecatedMethod
        | p::OverridingDeprecatedSinceVersionMethod
        | p::OverridingTerminallyDeprecatedMethod
        | p::OverridingTerminallyDeprecatedSinceVersionMethod => super::modifier_corrections::overriding_deprecated_method(ctx, problem, proposals),
        p::UsingDeprecatedField => super::deprecated_field::proposals(env, ctx, problem, proposals).await,
        p::UsingDeprecatedMethod => super::deprecated_method::proposals(env, ctx, problem, proposals).await,
        p::MethodMustOverride | p::MethodMustOverrideOrImplement => super::modifier_corrections::remove_override_annotation(env, ctx, problem, proposals).await,
        p::OuterLocalMustBeEffectivelyFinal => super::modifier_corrections::make_final(ctx, problem, proposals, super::relevance::CHANGE_MODIFIER_TO_FINAL),
        p::MissingSynchronizedModifierInInheritedMethod => super::modifier_corrections::add_method_modifier(
            ctx,
            problem,
            proposals,
            crate::semantic_ast::modifier::SYNCHRONIZED,
            "ModifierCorrectionSubProcessor_addsynchronized_description",
        ),
        p::MethodCanBeStatic | p::MethodCanBePotentiallyStatic => super::modifier_corrections::add_method_modifier(
            ctx,
            problem,
            proposals,
            crate::semantic_ast::modifier::STATIC,
            "ModifierCorrectionSubProcessor_addstatic_description",
        ),
        p::SuperfluousSemicolon => super::local_corrections::superfluous_semicolon(ctx, problem, proposals),
        p::UnnecessaryCast => super::local_corrections::unnecessary_cast(ctx, problem, proposals),
        p::UnqualifiedFieldAccess => {
            super::getter_setter::add_getter_setter_proposal(env, ctx, problem, proposals, super::relevance::GETTER_SETTER_UNQUALIFIED_FIELD_ACCESS).await;
            super::local_corrections::statements::unqualified_field_access(env, ctx, problem, proposals).await;
        }
        p::CodeCannotBeReached | p::DeadCode => super::local_corrections::unreachable_code(env, ctx, problem, proposals).await,
        p::MissingSerialVersion => super::serial_version::serial_version_proposals(ctx, problem, proposals),
        p::BodyForAbstractMethod | p::AbstractMethodInAbstractClass | p::AbstractMethodInEnum | p::EnumAbstractMethodMustBeImplemented => super::modifier_corrections::abstract_method(ctx, problem, proposals),
        p::AbstractMethodsInConcreteClass => super::modifier_corrections::abstract_type(ctx, problem, proposals),
        p::BodyForNativeMethod => super::modifier_corrections::native_method(ctx, problem, proposals),
        p::MethodRequiresBody => super::modifier_corrections::requires_body(ctx, problem, proposals),
        p::AbstractMethodMustBeImplemented | p::EnumConstantMustImplementAbstractMethod => super::unimplemented::proposals(ctx, problem, proposals),
        p::UndefinedMethod => super::unresolved_elements::method_proposals(env, ctx, problem, false, proposals).await,
        p::UndefinedConstructor => super::unresolved_elements::constructor_proposals(env, ctx, problem, proposals).await,
        p::UnhandledExceptionInDefaultConstructor | p::UndefinedConstructorInDefaultConstructor | p::NotVisibleConstructorInDefaultConstructor => {
            super::unresolved_elements::constructor_from_superclass_proposals(env, ctx, problem, proposals).await
        }
        p::UndefinedAnnotationMember => super::unresolved_elements::annotation_member_proposals(env, ctx, problem, proposals).await,
        p::ParameterMismatch => super::unresolved_elements::method_proposals(env, ctx, problem, true, proposals).await,
        p::NoMessageSendOnArrayType => super::unresolved_elements::array_access_proposals(ctx, problem, proposals),
        p::UndefinedField | p::UndefinedName | p::UnresolvedVariable => super::unresolved_elements::variable_proposals(env, ctx, problem, proposals).await,
        p::UndefinedType | p::JavadocUndefinedType | p::VarIsNotAllowedHere => super::unresolved_elements::type_proposals(env, ctx, problem, proposals).await,
        p::AmbiguousType | p::JavadocAmbiguousType => super::unresolved_elements::ambiguous_type_proposals(env, ctx, problem, proposals).await,
        p::TypeMismatch | p::ReturnTypeMismatch => super::type_mismatch::type_mismatch(env, ctx, problem, proposals).await,
        p::IncompatibleTypesInForeach => super::type_mismatch::type_mismatch_in_for_each(env, ctx, problem, proposals).await,
        p::IncompatibleReturnType => super::type_mismatch::incompatible_return_type(env, ctx, problem, proposals).await,
        p::IncompatibleExceptionInThrowsClause => super::type_mismatch::incompatible_throws(env, ctx, problem, proposals).await,
        p::MethodButWithConstructorName => super::return_type::method_with_constructor_name(ctx, problem, proposals),
        p::VoidMethodReturnsValue => super::return_type::void_method_returns(env, ctx, problem, proposals).await,
        p::MethodReturnsVoid => super::return_type::method_returns_void(env, ctx, problem, proposals).await,
        p::MissingReturnType => super::return_type::missing_return_type(env, ctx, problem, proposals).await,
        p::ShouldReturnValue | p::ShouldReturnValueHintMissingDefault => super::return_type::missing_return_statement(ctx, problem, proposals),
        p::SwitchExpressionsReturnWithinSwitchExpression => {
            super::return_type::replace_return_with_yield(ctx, problem, proposals);
            // `QuickFixProcessor` falls through to the try-with-resources proposals.
            super::local_corrections::resource_proposals(env, ctx, problem, proposals).await
        }
        p::JavadocMissing => {
            if let Some(node) = problem.covering_node(ctx.ast()) {
                super::javadoc_tags::missing_javadoc_comment_proposals(env, ctx, node, super::kind::QUICK_FIX, proposals).await;
            }
        }
        p::JavadocMissingParamTag | p::JavadocMissingReturnTag | p::JavadocMissingThrowsTag => super::javadoc_tags::missing_javadoc_tag_proposals(ctx, problem, proposals),
        p::JavadocInvalidThrowsClassName
        | p::JavadocDuplicateThrowsClassName
        | p::JavadocDuplicateReturnTag
        | p::JavadocDuplicateParamName
        | p::JavadocInvalidParamName
        | p::JavadocUnexpectedTag
        | p::JavadocInvalidTag => super::javadoc_tags::remove_javadoc_tag_proposals(ctx, problem, proposals),
        p::JavadocInvalidMemberTypeQualification => super::javadoc_tags::invalid_qualification_proposals(ctx, problem, proposals),
        p::UnsafeTypeConversion | p::RawTypeReference | p::UnsafeRawMethodInvocation | p::UnsafeElementTypeConversion => {
            if id != p::UnsafeElementTypeConversion {
                super::local_corrections::statements::deprecated_fields_to_methods(env, ctx, problem, proposals).await;
            }
            super::infer_type_arguments::raw_type_reference_proposals(env, ctx, problem, proposals).await
        }
        p::UninitializedLocalVariable | p::UninitializedLocalVariableHintMissingDefault => super::local_corrections::statements::uninitialized_local_variable(ctx, problem, proposals),
        p::UnnecessaryInstanceof => super::local_corrections::statements::unnecessary_instanceof(ctx, problem, proposals),
        p::UnnecessaryElse => super::local_corrections::statements::unnecessary_else(ctx, problem, proposals),
        p::SuperclassMustBeAClass => super::local_corrections::statements::interface_extends_class(ctx, problem, proposals),
        p::AssignmentHasNoEffect => super::local_corrections::statements::assignment_has_no_effect(ctx, problem, proposals),
        p::UnhandledWarningToken => super::suppress_warnings::unknown_suppress_warning_proposals(ctx, problem, proposals),
        p::ProblemNotAnalysed | p::UnusedWarningToken => super::suppress_warnings::remove_unused_suppress_warning_proposals(ctx, problem, proposals),
        p::RedundantSpecificationOfTypeArguments => super::local_corrections::statements::remove_redundant_type_arguments(ctx, problem, proposals),
        p::FallthroughCase | p::IllegalFallthroughToPattern => super::local_corrections::statements::fall_through(ctx, problem, proposals),
        p::IllegalTotalPatternWithDefault => super::local_corrections::statements::remove_default_case(ctx, problem, proposals),
        p::IllegalQualifiedEnumConstantLabel => super::local_corrections::statements::illegal_qualified_enum_constant_label(ctx, problem, proposals),
        p::DuplicateInheritedDefaultMethods | p::InheritedDefaultMethodConflictsWithOtherInherited => super::local_corrections::statements::override_default_method(ctx, problem, proposals),
        p::IllegalReturnNullityRedefinition | p::IllegalDefinitionToNonNullParameter | p::IllegalRedefinitionToNonNullParameter => {
            let is_arg_problem = id != p::IllegalReturnNullityRedefinition;
            null::null_annotation_in_signature_proposal(env, ctx, problem, proposals, null::ChangeKind::Local, is_arg_problem).await;
            null::null_annotation_in_signature_proposal(env, ctx, problem, proposals, null::ChangeKind::Overridden, is_arg_problem).await;
        }
        p::RequiredNonNullButProvidedSpecdNullable
        | p::RequiredNonNullButProvidedUnknown
        | p::RequiredNonNullButProvidedNull
        | p::RequiredNonNullButProvidedPotentialNull
        | p::NullityUncheckedTypeAnnotation
        | p::ParameterLackingNonNullAnnotation
        | p::ParameterLackingNullableAnnotation => {
            if matches!(id, p::RequiredNonNullButProvidedSpecdNullable | p::RequiredNonNullButProvidedUnknown) {
                null::extract_checked_local_proposal(ctx, problem, proposals);
            }
            null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Local, proposals).await;
            null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Target, proposals).await;
        }
        p::RedundantNullCheckAgainstNonNullType | p::SpecdNonNullLocalVariableComparisonYieldsFalse | p::RedundantNullCheckOnSpecdNonNullLocalVariable => {
            if null::null_analysis_enabled(env, ctx).await {
                null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Local, proposals).await;
            }
        }
        p::RedundantNullAnnotation
        | p::RedundantNullDefaultAnnotationPackage
        | p::RedundantNullDefaultAnnotationType
        | p::RedundantNullDefaultAnnotationMethod
        | p::RedundantNullDefaultAnnotationLocal
        | p::RedundantNullDefaultAnnotationField => null::remove_redundant_annotation_proposal(ctx, problem, proposals),
        p::NullableFieldReference => null::extract_checked_local_proposal(ctx, problem, proposals),
        p::ConflictingNullAnnotations | p::ConflictingInheritedNullAnnotations => {
            null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Local, proposals).await;
            null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Inverse, proposals).await;
            null::return_and_argument_type_proposal(env, ctx, problem, null::ChangeKind::Overridden, proposals).await;
        }
        p::PotentialNullLocalVariableReference => {
            if null::null_analysis_enabled(env, ctx).await {
                null::local_variable_annotation_proposal(env, ctx, problem, proposals).await;
            }
        }
        p::MissingNonNullByDefaultAnnotationOnPackage => null::add_missing_default_nullness_proposal(env, ctx, problem, proposals).await,
        p::ShouldImplementHashcode => super::missing_hash_code::proposals(ctx, problem, proposals),
        p::NonGenericType => annotations::remove_mismatched_arguments(ctx, problem, proposals),
        p::MissingOverrideAnnotation | p::MissingOverrideAnnotationForInterfaceMethodImplementation => annotations::add_override_annotation(ctx, problem, proposals),
        p::FieldMissingDeprecatedAnnotation | p::MethodMissingDeprecatedAnnotation | p::TypeMissingDeprecatedAnnotation | p::MemberOfDeprecatedTypeNotDeprecated => {
            annotations::add_deprecated_annotation(ctx, problem, proposals)
        }
        p::PotentialHeapPollutionFromVararg => annotations::add_safe_varargs(ctx, problem, proposals),
        p::UnsafeGenericArrayForVarargs => annotations::add_safe_varargs_to_declaration(env, ctx, problem, proposals).await,
        p::SafeVarargsOnFixedArityMethod | p::SafeVarargsOnNonFinalInstanceMethod => annotations::remove_safe_varargs(ctx, problem, proposals),
        p::DereferencingNullableExpression | p::NullityMismatchingTypeAnnotation => null::replace_nullable_annotation_proposal(env, ctx, problem, proposals).await,
        p::ContradictoryNullAnnotations => null::remove_contradictory_annotation_proposals(ctx, problem, proposals),
        p::TypeAnnotationAtQualifiedName | p::IllegalTypeAnnotationsInStaticMemberAccess | p::NullAnnotationAtQualifyingType | p::IllegalAnnotationForBaseType => {
            annotations::move_type_annotation(ctx, problem, proposals)
        }
        _ => {}
    }
    super::suppress_warnings::suppress_warnings_proposals(env, ctx, problem, proposals).await;
    super::problem_severity::configure_problem_severity(env, ctx, problem, proposals);
}

/// `QuickFixProcessor.addAddAllMissingImportsProposal`: only when an
/// `AddImportCorrectionProposal` is among the proposals.
pub async fn add_all_missing_imports_proposal(_env: &Env<'_>, req: &Request<'_>, proposals: &mut Vec<Proposal>) {
    let min = proposals.iter().filter(|p| p.proposal_type == super::ProposalType::AddImport).map(|p| p.relevance).min();
    let Some(min) = min else { return };
    // OrganizeImportsHandler.getOrganizeImportsProposal: needs the unit's resource.
    if crate::project::uri_to_path(&req.uri).is_none() {
        return;
    }
    let label = super::messages::ls_correction("UnresolvedElementsSubProcessor_add_allMissing_imports_description");
    let change = super::source_assist::OrganizeImports { uri: req.uri.clone(), restore: true, changes_only: false };
    proposals.push(Proposal::new(label, super::kind::QUICK_FIX, min - 1, super::Change::Lazy(Box::new(change))));
}
