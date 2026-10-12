//! Port of jdt.core.manipulation's `ConvertAnonymousToNestedRefactoring`
//! (behind the "Convert anonymous to nested class" quick assist,
//! `RefactorProcessor.getConvertAnonymousToNestedProposal`).
//!
//! The linked proposal model of the upstream refactoring (linked editing
//! groups) has no edit effect and is not ported.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use super::extract_temp::{import_context, CuRewrite};
use super::naming::{self, VarKind};
use super::{msg, Status};
use crate::rewrite::import_rewrite::TypeLocation;
use crate::rewrite::RNode;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// `ConvertAnonymousToNestedRefactoring`.
pub struct ConvertAnonymousToNested {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    anonymous: NodeId,
    /// `StubUtility.useThisForFieldAccess(project)`.
    use_this: bool,
    visibility: i32,
    declare_final: bool,
    declare_static: bool,
    class_name: String,
    class_names_used: HashSet<String>,
    /// The type name in the new class instance creation (`KEY_TYPE_NAME`'s first position).
    type_name_node: std::cell::Cell<Option<RNode>>,
}

/// `ASTNodes.getParent(node, AbstractTypeDeclaration.class)`.
fn enclosing_type_declaration(node: Node<'_>) -> Option<Node<'_>> {
    node.ancestors().find(|a| a.kind().is_abstract_type_declaration())
}

/// `TypeVariableFinder`: the type variables referenced below `root` that are
/// not declared inside it, in first-occurrence order.
fn type_variables<'a>(root: Node<'a>) -> Vec<BindingRef<'a>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut found = Vec::new();
    super::walk(root, &mut |n| {
        if n.is(NodeKind::TypeParameter) {
            // Don't collect type parameters declared inside the anonymous.
            if let Some(b) = n.binding() {
                seen.insert(b.key().to_owned());
            }
            return false;
        }
        if n.is(NodeKind::SimpleName) {
            if let Some(b) = n.type_binding().filter(|b| b.is_type_variable()) {
                if seen.insert(b.key().to_owned()) {
                    found.push(b);
                }
            }
        }
        true
    });
    found
}

/// The key identifying a variable binding (`Bindings.equals` on declarations).
fn variable_key(b: BindingRef<'_>) -> String {
    b.variable_declaration().unwrap_or(b).key().to_owned()
}

impl ConvertAnonymousToNested {
    /// `new ConvertAnonymousToNestedRefactoring(AnonymousClassDeclaration)`.
    pub fn new(ast: Arc<Ast>, options: BTreeMap<String, String>, anonymous: Node<'_>, use_this: bool) -> Self {
        ConvertAnonymousToNested {
            ast,
            options,
            anonymous: anonymous.id,
            use_this,
            visibility: 0,
            declare_final: true,
            declare_static: false,
            class_name: String::new(),
            class_names_used: HashSet::new(),
            type_name_node: std::cell::Cell::new(None),
        }
    }

    /// The tracked type name of `modifyConstructorCall` (after `create_change`).
    pub fn type_name_node(&self) -> Option<RNode> {
        self.type_name_node.get()
    }

    pub fn set_class_name(&mut self, name: &str) {
        self.class_name = name.to_owned();
    }

    fn anonymous(&self) -> Node<'_> {
        self.ast.node(self.anonymous)
    }

    fn creation(&self) -> Node<'_> {
        self.anonymous().parent().expect("ClassInstanceCreation")
    }

    /// `isLocalInnerType()`.
    pub fn is_local_inner_type(&self) -> bool {
        enclosing_type_declaration(self.anonymous()).is_some_and(|t| t.ancestors().any(|a| a.is(NodeKind::AnonymousClassDeclaration)))
    }

    /// `getSuperConstructorBinding()`.
    fn super_constructor_binding(&self) -> Option<BindingRef<'_>> {
        let anonymous_constructor = self.creation().method_binding()?;
        let super_class = anonymous_constructor.declaring_class()?.superclass()?;
        let parameters = anonymous_constructor.parameter_types();
        super_class.declared_methods()?.into_iter().find(|m| {
            m.is_constructor() && {
                let other = m.parameter_types();
                other.len() == parameters.len() && other.iter().zip(&parameters).all(|(a, b)| a == b)
            }
        })
    }

    /// `getSuperTypeBinding()`.
    fn super_type_binding(&self) -> Option<BindingRef<'_>> {
        let types = self.anonymous().binding()?;
        types.interfaces().first().copied().or_else(|| types.superclass())
    }

    /// `mustInnerClassBeStatic()`.
    pub fn must_inner_class_be_static(&self) -> bool {
        let Some(type_binding) = enclosing_type_declaration(self.anonymous()).and_then(|t| t.binding()) else { return false };
        let mut ans = false;
        let mut current = self.anonymous().parent();
        while let Some(node) = current {
            match node.kind() {
                NodeKind::SuperConstructorInvocation | NodeKind::ConstructorInvocation => return true,
                NodeKind::AnonymousClassDeclaration => {
                    if let Some(superclass) = node.binding().and_then(|b| b.superclass()) {
                        if crate::correction::type_mismatch::bindings::is_super_type(type_binding, superclass, false) {
                            return false;
                        }
                    }
                }
                NodeKind::FieldDeclaration => {
                    if node.modifiers() & modifier::STATIC != 0 {
                        ans = true;
                    }
                }
                NodeKind::MethodDeclaration => {
                    if node.modifiers() & modifier::STATIC != 0 {
                        ans = true;
                    }
                }
                NodeKind::TypeDeclaration => return ans,
                NodeKind::ClassInstanceCreation => {
                    if node.child("expression").is_some() {
                        // The class creation is part of an expression: not static.
                        return false;
                    }
                }
                _ => {}
            }
            current = node.parent();
        }
        ans
    }

    /// `checkInitialConditions`.
    pub fn check_initial_conditions(&mut self) -> Status {
        // `initAST`: the nested type names of the enclosing type.
        self.class_names_used = match enclosing_type_declaration(self.anonymous()) {
            Some(t) if t.is(NodeKind::TypeDeclaration) => t
                .list("bodyDeclarations")
                .into_iter()
                .filter(|b| b.kind().is_abstract_type_declaration())
                .filter_map(|b| b.child("name").map(|n| n.identifier()))
                .collect(),
            _ => HashSet::new(),
        };
        self.visibility = if self.is_local_inner_type() { 0 } else { modifier::PRIVATE };
        self.declare_static = self.must_inner_class_be_static();
        if self.super_constructor_binding().is_none() {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_compile_errors"));
        }
        if self.super_type_binding().is_none_or(|b| b.is_local()) {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_extends_local_class"));
        }
        Status::ok()
    }

    /// `validateInput()`.
    pub fn validate_input(&self) -> Status {
        if !is_valid_type_name(&self.class_name) {
            return Status::fatal(msg("Checks_Choose_name"));
        }
        if self.class_names_used.contains(&self.class_name) {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_type_exists"));
        }
        let Some(super_constructor) = self.super_constructor_binding() else {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_compile_errors"));
        };
        if super_constructor.declaring_class().is_some_and(|c| c.name() == self.class_name) {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_another_name"));
        }
        if self.class_name_hides_enclosing_type() {
            return Status::fatal(msg("ConvertAnonymousToNestedRefactoring_name_hides"));
        }
        Status::ok()
    }

    /// `classNameHidesEnclosingType()`.
    fn class_name_hides_enclosing_type(&self) -> bool {
        let mut t = enclosing_type_declaration(self.anonymous()).and_then(|t| t.binding());
        while let Some(b) = t {
            if b.name() == self.class_name {
                return true;
            }
            t = b.declaring_class();
        }
        false
    }

    /// `checkFinalConditions`.
    pub fn check_final_conditions(&self) -> Status {
        let mut status = self.validate_input();
        if self.accesses_anonymous_fields() {
            status.merge(Status::error(msg("ConvertAnonymousToNestedRefactoring_anonymous_field_access")));
        }
        status
    }

    /// `accessesAnonymousFields()`.
    fn accesses_anonymous_fields(&self) -> bool {
        let anonymous = self.anonymous();
        let declaration = enclosing_type_declaration(anonymous);
        let mut enclosing_fields: Vec<String> = Vec::new();
        let mut current = anonymous.ancestors().find(|a| a.is(NodeKind::AnonymousClassDeclaration));
        while let Some(a) = current {
            if declaration.is_some_and(|d| d.is_ancestor_or_self_of(a) && d.id != a.id) {
                if let Some(fields) = a.binding().and_then(|b| b.declared_fields()) {
                    enclosing_fields.extend(fields.into_iter().map(variable_key));
                }
            } else {
                break;
            }
            current = a.ancestors().find(|x| x.is(NodeKind::AnonymousClassDeclaration));
        }
        if enclosing_fields.is_empty() {
            return false;
        }
        let mut accessed = Vec::new();
        for n in anonymous.descendants() {
            let binding = match n.kind() {
                NodeKind::FieldAccess | NodeKind::SuperFieldAccess => n.binding().or_else(|| n.child("name").and_then(|c| c.binding())),
                NodeKind::QualifiedName | NodeKind::SimpleName => n.binding(),
                _ => None,
            };
            if let Some(b) = binding.filter(|b| b.is_variable() && b.is_field() && !b.is_enum_constant()) {
                accessed.push(variable_key(b));
            }
        }
        enclosing_fields.iter().any(|f| accessed.contains(f))
    }

    // ── createChange ─────────────────────────────────────────────────────────

    /// `createCompilationUnitChange`.
    pub fn create_change(&self) -> CuRewrite {
        let mut cu = CuRewrite::new(&self.ast, &self.options);
        let type_parameters = self.type_parameters();
        let implied = self.implied_class_creation_type_parameters();
        self.add_nested_class(&mut cu, &type_parameters, &implied);
        self.modify_constructor_call(&mut cu, &type_parameters);
        cu
    }

    /// `getImpliedClassCreationTypeParameters()`.
    fn implied_class_creation_type_parameters(&self) -> Vec<BindingRef<'_>> {
        let creation = self.creation();
        let of_interest = creation.ancestors().find(|a| matches!(a.kind(), NodeKind::Assignment | NodeKind::FieldDeclaration | NodeKind::VariableDeclarationStatement));
        let Some(node) = of_interest else { return Vec::new() };
        match node.kind() {
            NodeKind::Assignment => {
                if let Some(t) = node.type_binding().filter(|t| t.is_parameterized_type()) {
                    return t.type_arguments();
                }
            }
            NodeKind::FieldDeclaration | NodeKind::VariableDeclarationStatement => {
                if let Some(t) = node.child("type").filter(|t| t.is(NodeKind::ParameterizedType)) {
                    if let Some(b) = t.type_binding().or_else(|| t.binding()) {
                        return b.type_arguments();
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// `getTypeParameters()`.
    fn type_parameters(&self) -> Vec<BindingRef<'_>> {
        let creation = self.creation();
        if self.declare_static {
            return type_variables(creation);
        }
        let mut parameters: Vec<BindingRef<'_>> = Vec::new();
        // `getEnclosingMethodDeclaration(creation)`.
        let mut parent = creation.parent();
        let mut method = None;
        while let Some(p) = parent {
            if p.kind().is_abstract_type_declaration() {
                break;
            }
            if p.is(NodeKind::MethodDeclaration) {
                method = Some(p);
                break;
            }
            parent = p.parent();
        }
        if let Some(m) = method {
            for p in m.list("typeParameters") {
                if let Some(b) = p.binding() {
                    parameters.push(b);
                }
            }
        }
        let variables = type_variables(creation);
        parameters.retain(|p| variables.iter().any(|v| v == p));
        parameters
    }

    /// `addNestedClass`.
    fn add_nested_class(&self, cu: &mut CuRewrite, type_parameters: &[BindingRef<'_>], implied: &[BindingRef<'_>]) {
        let declaration = enclosing_type_declaration(self.anonymous()).expect("enclosing type");
        let body = declaration.list("bodyDeclarations");
        let index = body
            .iter()
            .position(|b| b.kind().is_abstract_type_declaration() && b.parent().is_some_and(|p| p.kind().is_abstract_type_declaration()))
            .unwrap_or(0);
        let nested = self.create_new_nested_class(cu, type_parameters, implied);
        cu.rewrite.list_insert_at(RNode::Orig(declaration.id), "bodyDeclarations", nested, index as i32);
    }

    /// `modifyConstructorCall`.
    fn modify_constructor_call(&self, cu: &mut CuRewrite, parameters: &[BindingRef<'_>]) {
        let creation = self.creation();
        let replacement = self.create_new_class_instance_creation(cu, parameters);
        cu.rewrite.replace(RNode::Orig(creation.id), Some(replacement));
    }

    /// `createNewClassInstanceCreation`.
    fn create_new_class_instance_creation(&self, cu: &mut CuRewrite, parameters: &[BindingRef<'_>]) -> RNode {
        let rw = &mut cu.rewrite;
        let creation_node = rw.new_node(NodeKind::ClassInstanceCreation);
        let name_node = rw.new_simple_name(&self.class_name);
        self.type_name_node.set(Some(name_node));
        let typ = if !parameters.is_empty() {
            let base = rw.new_simple_type(name_node);
            let mut arguments = Vec::new();
            for p in parameters {
                let n = rw.new_simple_name(p.name());
                arguments.push(rw.new_simple_type(n));
            }
            let parameterized = rw.new_node(NodeKind::ParameterizedType);
            rw.put_child(parameterized, "type", base);
            rw.put_list(parameterized, "typeArguments", arguments);
            parameterized
        } else {
            rw.new_simple_type(name_node)
        };
        rw.put_child(creation_node, "type", typ);
        let mut arguments = self.copy_arguments(cu);
        for binding in self.used_local_variables() {
            let rw = &mut cu.rewrite;
            let name = if binding.is_enum_constant() {
                let q = rw.new_simple_name(binding.declaring_class().map(|c| c.name()).unwrap_or(""));
                let n = rw.new_simple_name(binding.name());
                let qn = rw.new_node(NodeKind::QualifiedName);
                rw.put_child(qn, "qualifier", q);
                rw.put_child(qn, "name", n);
                qn
            } else {
                rw.new_simple_name(binding.name())
            };
            arguments.push(name);
        }
        let rw = &mut cu.rewrite;
        rw.put_list(creation_node, "arguments", arguments);
        if let Some(expression) = self.creation().child("expression").filter(|e| e.is(NodeKind::SimpleName)) {
            let name = expression.identifier();
            if !name.is_empty() {
                let n = rw.new_simple_name(&name);
                rw.put_child(creation_node, "expression", n);
            }
        }
        creation_node
    }

    /// `copyArguments`.
    fn copy_arguments(&self, cu: &mut CuRewrite) -> Vec<RNode> {
        let arguments_nodes = self.creation().list("arguments");
        if arguments_nodes.is_empty() {
            return Vec::new();
        }
        let Some(super_constructor) = self.super_constructor_binding() else { return Vec::new() };
        let parameter_types = super_constructor.parameter_types();
        let mut arguments = Vec::new();
        let last = parameter_types.len() as i64 - 1;
        let mut iter = arguments_nodes.iter();
        for _ in 0..last.max(0) {
            if let Some(a) = iter.next() {
                arguments.push(cu.rewrite.create_copy_target(a.id));
            }
        }
        let mut target: Vec<RNode> = Vec::new();
        let mut varargs_creation = None;
        if super_constructor.is_varargs() {
            let context = import_context(&self.ast, self.anonymous(), &self.options);
            let array_type = parameter_types[last as usize];
            let typ = cu.imports.add_import_type(array_type, &mut cu.rewrite, &context, TypeLocation::Unknown);
            let rw = &mut cu.rewrite;
            let creation = rw.new_node(NodeKind::ArrayCreation);
            rw.put_child(creation, "type", typ);
            let initializer = rw.new_node(NodeKind::ArrayInitializer);
            varargs_creation = Some((creation, initializer));
        }
        for a in iter {
            target.push(cu.rewrite.create_copy_target(a.id));
        }
        match varargs_creation {
            Some((creation, initializer)) => {
                cu.rewrite.put_list(initializer, "expressions", target);
                cu.rewrite.put_child(creation, "initializer", initializer);
                arguments.push(creation);
            }
            None => arguments.extend(target),
        }
        arguments
    }

    /// `createNewNestedClass`.
    fn create_new_nested_class(&self, cu: &mut CuRewrite, type_parameters: &[BindingRef<'_>], implied: &[BindingRef<'_>]) -> RNode {
        let declaration = cu.rewrite.new_node(NodeKind::TypeDeclaration);
        cu.rewrite.put_simple(declaration, "interface", "false");
        let flags = self.modifiers_for_nested_class();
        let modifiers = cu.rewrite.new_modifiers(flags);
        cu.rewrite.put_list(declaration, "modifiers", modifiers);
        let name = cu.rewrite.new_simple_name(&self.class_name);
        cu.rewrite.put_child(declaration, "name", name);
        let mut parameters = Vec::new();
        for p in type_parameters {
            let parameter = cu.rewrite.new_node(NodeKind::TypeParameter);
            let n = cu.rewrite.new_simple_name(p.name());
            cu.rewrite.put_child(parameter, "name", n);
            parameters.push(parameter);
        }
        cu.rewrite.put_list(declaration, "typeParameters", parameters);
        self.set_super_type(cu, declaration, implied);

        let bindings = self.used_local_variables();
        let mut field_names: Vec<String> = Vec::new();
        for binding in &bindings {
            let base = naming::variable_binding_base_name(*binding, &self.options);
            let proposals = naming::suggest_variable_names(VarKind::InstanceField, &base, 0, &field_names, &self.options, true);
            field_names.push(proposals.into_iter().next().unwrap_or(base));
        }

        let mut body: Vec<RNode> = Vec::new();
        self.create_fields_for_accessed_locals(cu, &bindings, &field_names, &mut body);
        let constructor = self.create_new_constructor(cu, &bindings, &field_names);
        if let Some(c) = constructor {
            body.push(c);
        }
        self.update_and_move_body_declarations(cu, &bindings, &field_names, &mut body, constructor);
        cu.rewrite.put_list(declaration, "bodyDeclarations", body);
        declaration
    }

    /// `createModifiersForNestedClass()`.
    fn modifiers_for_nested_class(&self) -> i32 {
        let mut flags = self.visibility;
        if self.declare_final {
            flags |= modifier::FINAL;
        }
        if self.must_inner_class_be_static() || self.declare_static {
            flags |= modifier::STATIC;
        }
        flags
    }

    /// `setSuperType`.
    fn set_super_type(&self, cu: &mut CuRewrite, declaration: RNode, implied: &[BindingRef<'_>]) {
        let creation = self.creation();
        let Some(binding) = creation.type_binding() else { return };
        let Some(old_type) = creation.child("type") else { return };
        let new_type = if implied.is_empty() || !old_type.is(NodeKind::ParameterizedType) {
            cu.rewrite.copy_subtree(RNode::Orig(old_type.id))
        } else {
            let context = import_context(&self.ast, self.anonymous(), &self.options);
            let base = old_type.child("type").expect("base type");
            let new_base = cu.rewrite.copy_subtree(RNode::Orig(base.id));
            let mut arguments = Vec::new();
            for b in implied {
                arguments.push(cu.imports.add_import_type(*b, &mut cu.rewrite, &context, TypeLocation::Unknown));
            }
            let parameterized = cu.rewrite.new_node(NodeKind::ParameterizedType);
            cu.rewrite.put_child(parameterized, "type", new_base);
            cu.rewrite.put_list(parameterized, "typeArguments", arguments);
            parameterized
        };
        let superclass_is_object = binding.superclass().is_some_and(|s| s.qualified_name() == "java.lang.Object");
        if superclass_is_object {
            if binding.interfaces().is_empty() {
                return;
            }
            cu.rewrite.put_list(declaration, "superInterfaceTypes", vec![new_type]);
        } else {
            cu.rewrite.put_child(declaration, "superclassType", new_type);
        }
    }

    /// `getUsedLocalVariables()`: in first-occurrence order.
    fn used_local_variables(&self) -> Vec<BindingRef<'_>> {
        let mut result: Vec<BindingRef<'_>> = Vec::new();
        let mut keys: HashSet<String> = HashSet::new();
        for n in self.anonymous().descendants().filter(|n| n.is(NodeKind::SimpleName)) {
            if let Some(b) = n.binding().filter(|b| b.is_variable()) {
                if keys.insert(b.key().to_owned()) && self.is_binding_to_temp(b) {
                    result.push(b);
                }
            }
        }
        result
    }

    /// `isBindingToTemp`.
    fn is_binding_to_temp(&self, variable: BindingRef<'_>) -> bool {
        if variable.is_field() {
            return false;
        }
        let Some(declaring) = variable.declaring_node() else { return false };
        !self.anonymous().is_ancestor_or_self_of(declaring)
    }

    /// `createFieldsForAccessedLocals`.
    fn create_fields_for_accessed_locals(&self, cu: &mut CuRewrite, bindings: &[BindingRef<'_>], field_names: &[String], body: &mut Vec<RNode>) {
        let context = import_context(&self.ast, self.anonymous(), &self.options);
        for (i, binding) in bindings.iter().enumerate() {
            let fragment = cu.rewrite.new_variable_declaration_fragment(&field_names[i], None);
            let var_type = binding.var_type().expect("variable type");
            let typ = cu.imports.add_import_type(var_type, &mut cu.rewrite, &context, TypeLocation::Unknown);
            let modifiers = cu.rewrite.new_modifiers(modifier::PRIVATE | modifier::FINAL);
            let field = cu.rewrite.new_field_declaration(fragment, modifiers, typ);
            body.push(field);
        }
    }

    /// `createNewConstructor`.
    fn create_new_constructor(&self, cu: &mut CuRewrite, bindings: &[BindingRef<'_>], field_names: &[String]) -> Option<RNode> {
        let creation = self.creation();
        if creation.list("arguments").is_empty() && bindings.is_empty() {
            return None;
        }
        let context = import_context(&self.ast, self.anonymous(), &self.options);
        let constructor = cu.rewrite.new_node(NodeKind::MethodDeclaration);
        cu.rewrite.put_simple(constructor, "constructor", "true");
        let modifiers = cu.rewrite.new_modifiers(self.visibility);
        cu.rewrite.put_list(constructor, "modifiers", modifiers);
        let name = cu.rewrite.new_simple_name(&self.class_name);
        cu.rewrite.put_child(constructor, "name", name);

        let mut statements: Vec<RNode> = Vec::new();
        let mut parameters: Vec<RNode> = Vec::new();
        let mut parameter_names: Vec<String> = Vec::new();

        // Parameters for the elements passed with the instance creation.
        if !creation.list("arguments").is_empty() {
            if let Some(super_constructor) = self.super_constructor_binding() {
                let parameter_types = super_constructor.parameter_types();
                let names = self.suggest_argument_names_with_proposals(super_constructor);
                let super_invocation = cu.rewrite.new_node(NodeKind::SuperConstructorInvocation);
                let mut invocation_arguments = Vec::new();
                for (i, proposals) in names.iter().enumerate() {
                    let parameter_name = proposals[0].clone();
                    let parameter = self.new_parameter_declaration(cu, &context, &parameter_name, parameter_types[i]);
                    parameters.push(parameter);
                    parameter_names.push(parameter_name.clone());
                    invocation_arguments.push(cu.rewrite.new_simple_name(&parameter_name));
                }
                cu.rewrite.put_list(super_invocation, "arguments", invocation_arguments);
                statements.push(super_invocation);
            }
        }
        // Parameters for all outer variables used.
        for (i, binding) in bindings.iter().enumerate() {
            let base = naming::variable_binding_base_name(*binding, &self.options);
            let proposals = naming::suggest_variable_names(VarKind::Parameter, &base, 0, &parameter_names, &self.options, true);
            let parameter_name = proposals.into_iter().next().unwrap_or(base);
            let parameter = self.new_parameter_declaration(cu, &context, &parameter_name, binding.var_type().expect("variable type"));
            parameters.push(parameter);
            parameter_names.push(parameter_name.clone());

            let field_name = &field_names[i];
            let parameter_node = cu.rewrite.new_simple_name(&parameter_name);
            let use_this = self.use_this || parameter_names.contains(field_name);
            let assignment = new_field_assignment(&mut cu.rewrite, field_name, parameter_node, use_this);
            statements.push(assignment);
        }
        cu.rewrite.put_list(constructor, "parameters", parameters);

        // `addExceptionsToNewConstructor`.
        if let Some(super_constructor) = self.super_constructor_binding() {
            let mut thrown = Vec::new();
            for e in super_constructor.exception_types() {
                thrown.push(cu.imports.add_import_type(e, &mut cu.rewrite, &context, TypeLocation::Unknown));
            }
            cu.rewrite.put_list(constructor, "thrownExceptionTypes", thrown);
        }
        let block = cu.rewrite.new_block(statements);
        cu.rewrite.put_child(constructor, "body", block);
        Some(constructor)
    }

    /// `StubUtility.suggestArgumentNamesWithProposals(project, binding)`.
    fn suggest_argument_names_with_proposals(&self, binding: BindingRef<'_>) -> Vec<Vec<String>> {
        let n_params = binding.parameter_types().len();
        if n_params > 0 {
            let declared = &binding.method_declaration().unwrap_or(binding).data().parameter_names;
            if declared.len() == n_params {
                let mut result = Vec::new();
                let mut taken: Vec<String> = Vec::new();
                for current in declared {
                    let base = naming::base_name(VarKind::Parameter, current, &self.options);
                    let mut proposed = naming::suggest_variable_names(VarKind::Parameter, current, 0, &taken, &self.options, true);
                    if *current != base {
                        // Make the existing name the favorite.
                        proposed.retain(|p| p != current);
                        proposed.insert(0, current.clone());
                    }
                    taken.push(proposed[0].clone());
                    result.push(proposed);
                }
                return result;
            }
        }
        (0..n_params).map(|i| vec![format!("arg{i}")]).collect()
    }

    /// `newParameterDeclaration`.
    fn new_parameter_declaration(&self, cu: &mut CuRewrite, context: &dyn crate::rewrite::import_rewrite::ImportRewriteContext, name: &str, typ: BindingRef<'_>) -> RNode {
        let parameter = cu.rewrite.new_node(NodeKind::SingleVariableDeclaration);
        let t = cu.imports.add_import_type(typ, &mut cu.rewrite, context, TypeLocation::Unknown);
        cu.rewrite.put_child(parameter, "type", t);
        let n = cu.rewrite.new_simple_name(name);
        cu.rewrite.put_child(parameter, "name", n);
        parameter
    }

    /// `updateAndMoveBodyDeclarations`.
    fn update_and_move_body_declarations(&self, cu: &mut CuRewrite, bindings: &[BindingRef<'_>], field_names: &[String], body: &mut Vec<RNode>, constructor: Option<RNode>) {
        let mut field_insert_index = match constructor {
            Some(c) => body.iter().rposition(|n| *n == c).unwrap_or(body.len()),
            None => body.len(),
        };
        let keys: Vec<String> = bindings.iter().map(|b| variable_key(*b)).collect();
        for declaration in self.anonymous().list("bodyDeclarations") {
            for n in declaration.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
                let Some(b) = n.binding().filter(|b| b.is_variable()) else { continue };
                let key = variable_key(b);
                let Some(i) = keys.iter().position(|k| *k == key) else { continue };
                let new_name = cu.rewrite.new_simple_name(&field_names[i]);
                let replacement = if self.use_this {
                    let this = cu.rewrite.new_this_expression();
                    cu.rewrite.new_field_access(this, new_name)
                } else {
                    new_name
                };
                cu.rewrite.replace(RNode::Orig(n.id), Some(replacement));
            }
            let target = cu.rewrite.create_move_target(declaration.id);
            if matches!(declaration.kind(), NodeKind::Initializer | NodeKind::FieldDeclaration) {
                body.insert(field_insert_index, target);
                field_insert_index += 1;
            } else {
                body.push(target);
            }
        }

        if let Some(constructor) = constructor {
            // Move the initialization of existing fields to the constructor if an outer is referenced.
            let mut assignments = Vec::new();
            for fragment in self.fields_to_initialize_in_constructor() {
                let Some(initializer) = fragment.child("initializer") else { continue };
                let rewritten = cu.rewrite.new_value(RNode::Orig(fragment.id), "initializer").node();
                let replacement = match rewritten {
                    Some(RNode::Orig(id)) if id == initializer.id => cu.rewrite.create_move_target(initializer.id),
                    Some(r) => r,
                    None => cu.rewrite.create_move_target(initializer.id),
                };
                cu.rewrite.remove(RNode::Orig(initializer.id));
                let name = fragment.child("name").map(|n| n.identifier()).unwrap_or_default();
                assignments.push(new_field_assignment(&mut cu.rewrite, &name, replacement, self.use_this));
            }
            if !assignments.is_empty() {
                let block = cu.rewrite.new_value(constructor, "body").node().expect("constructor body");
                let mut statements = cu.rewrite.new_value(block, "statements").list();
                statements.extend(assignments);
                cu.rewrite.put_list(block, "statements", statements);
            }
        }
    }

    /// `getFieldsToInitializeInConstructor()`.
    fn fields_to_initialize_in_constructor(&self) -> Vec<Node<'_>> {
        let mut result: Vec<Node<'_>> = Vec::new();
        for element in self.anonymous().list("bodyDeclarations") {
            if !element.is(NodeKind::FieldDeclaration) {
                continue;
            }
            for fragment in element.list("fragments") {
                if let Some(initializer) = fragment.child("initializer") {
                    if self.are_locals_used_in(initializer, &result) {
                        result.push(fragment);
                    }
                }
            }
        }
        result
    }

    /// `areLocalsUsedIn`.
    fn are_locals_used_in(&self, initializer: Node<'_>, fields_to_initialize: &[Node<'_>]) -> bool {
        let anonymous_type = self.anonymous().binding();
        let mut seen: HashSet<String> = HashSet::new();
        for n in initializer.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
            let Some(b) = n.binding().filter(|b| b.is_variable()) else { continue };
            if !seen.insert(b.key().to_owned()) {
                continue;
            }
            if self.is_binding_to_temp(b) {
                return true;
            }
            if b.is_field() && b.declaring_class() == anonymous_type && b.declaring_node().is_some_and(|d| fields_to_initialize.iter().any(|f| f.id == d.id)) {
                return true;
            }
        }
        false
    }
}

/// `newFieldAssignment`.
fn new_field_assignment(rw: &mut crate::rewrite::ASTRewrite, field_name: &str, initializer: RNode, use_this: bool) -> RNode {
    let name = rw.new_simple_name(field_name);
    let lhs = if use_this {
        let this = rw.new_this_expression();
        rw.new_field_access(this, name)
    } else {
        name
    };
    let assignment = rw.new_assignment(lhs, "=", initializer);
    rw.new_expression_statement(assignment)
}

/// `Checks.checkTypeName(name, cu)` is fatal for a name that is not a
/// valid type identifier.
fn is_valid_type_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if naming::is_java_identifier_start(c) => chars.all(naming::is_java_identifier_part) && !crate::features::scanner::is_keyword(name),
        _ => false,
    }
}

// ─── The code action ──────────────────────────────────────────────────────────

use crate::correction::edit::Env;
use crate::correction::{kind, relevance, Change, Context, CuChange, LazyChange, Proposal};

/// `ASTNodes.getTypeName(type)`.
fn type_name_of(typ: Node<'_>) -> String {
    match typ.kind() {
        NodeKind::PrimitiveType => typ.simple("primitiveTypeCode").unwrap_or("").to_owned(),
        NodeKind::SimpleType => typ.child("name").map(|n| n.identifier().rsplit('.').next().unwrap_or("").to_owned()).unwrap_or_default(),
        NodeKind::QualifiedType | NodeKind::NameQualifiedType => typ.child("name").map(|n| n.identifier()).unwrap_or_default(),
        NodeKind::ParameterizedType => typ.child("type").map(type_name_of).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Whether a type with this simple name is visible from the anonymous class
/// (`IType.resolveType(name) != null`): declared in the unit or imported.
fn type_name_exists(ast: &Ast, name: &str) -> bool {
    ast.all_nodes().any(|n| n.kind().is_abstract_type_declaration() && n.child("name").is_some_and(|c| c.identifier() == name))
        || ast.root().list("imports").into_iter().any(|i| !i.flag("static") && !i.flag("onDemand") && i.child("name").is_some_and(|n| n.identifier().rsplit('.').next() == Some(name)))
}

/// The refactoring behind the proposal (`RefactoringCorrectionProposalCore`).
struct ConvertToNestedChange {
    ast: Arc<Ast>,
    anonymous: NodeId,
    class_name: String,
}

impl ConvertToNestedChange {
    async fn create(&self, env: &Env<'_>) -> Option<(CuRewrite, Option<RNode>)> {
        let options = env.options(&self.ast.uri).await;
        let use_this = use_this_for_field_access(env, &self.ast).await;
        let mut refactoring = ConvertAnonymousToNested::new(self.ast.clone(), options, self.ast.node(self.anonymous), use_this);
        if !refactoring.check_initial_conditions().is_ok() {
            return None;
        }
        refactoring.set_class_name(&self.class_name);
        if refactoring.check_final_conditions().has_fatal_error() {
            return None;
        }
        let cu = refactoring.create_change();
        Some((cu, refactoring.type_name_node()))
    }
}

/// `StubUtility.useThisForFieldAccess(project)`.
async fn use_this_for_field_access(env: &Env<'_>, ast: &Ast) -> bool {
    match tower_lsp::lsp_types::Url::parse(&ast.uri) {
        Ok(uri) => crate::features::accessors::profile(env.dispatcher, &uri).await.use_this,
        Err(_) => false,
    }
}

#[tower_lsp::async_trait]
impl LazyChange for ConvertToNestedChange {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        Ok(self.create(env).await.map(|(cu, _)| vec![cu.into_change()]).unwrap_or_default())
    }
}

/// `RefactorProcessor.getConvertAnonymousToNestedProposals`.
pub async fn convert_anonymous_to_nested_proposal(
    env: &Env<'_>,
    ctx: &Context,
    node: Node<'_>,
    params: Option<&tower_lsp::lsp_types::CodeActionParams>,
    out: &mut Vec<Proposal>,
) -> bool {
    let Some(proposal) = convert_anonymous_to_nested_proposal_for(env, ctx, node, params, crate::features::preferences::extended_capability("advancedExtractRefactoringSupport")).await else {
        return false;
    };
    out.push(proposal);
    true
}

/// The refactoring configured as `getConvertAnonymousToNestedProposal` does
/// (`checkInitialConditions` is OK, the class name is chosen).
async fn prepare(env: &Env<'_>, ctx: &Context, node: Node<'_>) -> Option<ConvertToNestedChange> {
    let cic = crate::correction::convert_proposals::class_instance_creation(node)?;
    let anonymous = cic.child("anonymousClassDeclaration")?;
    let anonymous_binding = anonymous.binding()?;
    let options = env.options(&ctx.ast.uri).await;
    let use_this = use_this_for_field_access(env, &ctx.ast).await;
    let mut refactoring = ConvertAnonymousToNested::new(ctx.ast.clone(), options, anonymous, use_this);
    if !refactoring.check_initial_conditions().is_ok() {
        return None;
    }
    let ext_type_name = cic.child("type").map(type_name_of).unwrap_or_default();
    let messages = crate::correction::messages::ls_correction;
    let class_name = if anonymous_binding.interfaces().is_empty() {
        crate::correction::messages::format(messages("QuickAssistProcessor_name_extension_from_interface"), &[&ext_type_name])
    } else {
        crate::correction::messages::format(messages("QuickAssistProcessor_name_extension_from_class"), &[&ext_type_name])
    };
    let mut i = 1;
    let mut candidate = class_name.clone();
    while type_name_exists(&ctx.ast, &candidate) {
        i += 1;
        candidate = format!("{class_name}{i}");
    }
    Some(ConvertToNestedChange { ast: ctx.ast.clone(), anonymous: anonymous.id, class_name: candidate })
}

/// `RefactorProcessor.getConvertAnonymousToNestedProposal(params, context, node, returnAsCommand)`.
pub async fn convert_anonymous_to_nested_proposal_for(
    env: &Env<'_>,
    ctx: &Context,
    node: Node<'_>,
    params: Option<&tower_lsp::lsp_types::CodeActionParams>,
    return_as_command: bool,
) -> Option<Proposal> {
    let label = crate::correction::messages::ls_correction("QuickAssistProcessor_convert_anonym_to_nested");
    let change = prepare(env, ctx, node).await?;
    if return_as_command {
        let params_json = serde_json::to_value(params).expect("serializable code action parameters");
        return Some(Proposal::command(label, kind::REFACTOR, relevance::CONVERT_ANONYMOUS_TO_NESTED, "java.action.applyRefactoringCommand", vec![serde_json::json!("convertAnonymousClassToNestedCommand"), params_json]));
    }
    Some(Proposal::new(label, kind::REFACTOR, relevance::CONVERT_ANONYMOUS_TO_NESTED, Change::Lazy(Box::new(change))))
}

/// `GetRefactorEditHandler` for `convertAnonymousClassToNestedCommand`: the
/// change and the tracked type name (`positionKey = "type_name"`).
pub async fn refactor_edit_change(env: &Env<'_>, ctx: &Context) -> Option<(Vec<CuChange>, Option<RNode>)> {
    let covering = ctx.covering_node()?;
    let change = prepare(env, ctx, covering).await?;
    let (cu, tracked) = change.create(env).await?;
    Some((vec![cu.into_change()], tracked))
}
