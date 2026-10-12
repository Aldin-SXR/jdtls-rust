//! Port of jdt.core.manipulation `PromoteTempToFieldRefactoring` ("Convert Local Variable to
//! Field", offered as "Extract to field" on a local variable).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::rewrite::import_rewrite::{ImportRewrite, TypeLocation};
use crate::rewrite::RNode;
use crate::semantic_ast::{modifier, Ast, Node, NodeId, NodeKind};

use super::extract_temp::{import_context, is_declaration, CuRewrite};
use super::naming::{self, VarKind};
use super::{msg, Status};

pub const INITIALIZE_IN_FIELD: i32 = 0;
pub const INITIALIZE_IN_METHOD: i32 = 1;
pub const INITIALIZE_IN_CONSTRUCTOR: i32 = 2;

/// `PromoteTempToFieldRefactoring`.
pub struct PromoteTempToField {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    /// The `VariableDeclarationFragment` of the local variable.
    temp: NodeId,
    field_name: String,
    visibility: i32,
    declare_static: bool,
    declare_final: bool,
    initialize_in: i32,
    initializer_uses_local_types: bool,
    temp_type_uses_class_type_variables: bool,
    /// The `"name"` linked position group: tracked nodes with their sequence rank
    /// (`addPosition(position, isFirst)`).
    pub name_positions: Vec<(RNode, i32)>,
}

impl PromoteTempToField {
    /// `PromoteTempToFieldRefactoring(VariableDeclaration)`.
    pub fn new(ast: Arc<Ast>, options: BTreeMap<String, String>, temp: NodeId) -> Self {
        PromoteTempToField {
            ast,
            options,
            temp,
            field_name: String::new(),
            visibility: modifier::PRIVATE,
            declare_static: false,
            declare_final: false,
            initialize_in: INITIALIZE_IN_METHOD,
            initializer_uses_local_types: false,
            temp_type_uses_class_type_variables: false,
            name_positions: Vec::new(),
        }
    }

    /// The local variable declaration fragment a selection stands for
    /// (`RefactorProposalUtility.getConvertVariableToFieldProposal`): the selected simple name
    /// (or the one covering an empty selection) bound to a local variable declared by a
    /// `VariableDeclarationStatement`.
    pub fn declaration_for_selection(ast: &Ast, covered: Option<Node<'_>>, covering: Option<Node<'_>>, selection_length: usize) -> Option<NodeId> {
        let mut node = covered;
        if !node.is_some_and(|n| n.is(NodeKind::SimpleName)) {
            if selection_length != 0 {
                return None;
            }
            node = covering;
            if !node.is_some_and(|n| n.is(NodeKind::SimpleName)) {
                return None;
            }
        }
        let binding = node?.binding()?;
        if !binding.is_variable() || binding.is_field() || binding.is_parameter() {
            return None;
        }
        let _ = ast;
        let declaration = binding.declaring_node()?;
        if !(declaration.is(NodeKind::VariableDeclarationFragment) && declaration.location_is("fragments") && declaration.parent().is_some_and(|p| p.is(NodeKind::VariableDeclarationStatement))) {
            return None;
        }
        Some(declaration.id)
    }

    pub fn initialize_in(&self) -> i32 {
        self.initialize_in
    }

    /// `setInitializeIn(initializeIn)`.
    pub fn set_initialize_in(&mut self, initialize_in: i32) {
        assert!(matches!(initialize_in, INITIALIZE_IN_CONSTRUCTOR | INITIALIZE_IN_FIELD | INITIALIZE_IN_METHOD));
        self.initialize_in = initialize_in;
    }

    pub fn set_field_name(&mut self, name: &str) {
        self.field_name = name.to_owned();
    }

    fn temp(&self) -> Node<'_> {
        self.ast.node(self.temp)
    }

    /// `getTempDeclarationStatement()`.
    fn statement(&self) -> Option<Node<'_>> {
        self.temp().ancestors().find(|a| a.is(NodeKind::VariableDeclarationStatement))
    }

    /// `getMethodDeclaration()`.
    fn method_declaration(&self) -> Option<Node<'_>> {
        self.temp().ancestors().find(|a| a.is(NodeKind::MethodDeclaration))
    }

    /// `getEnclosingType()`.
    fn enclosing_type(&self) -> Option<Node<'_>> {
        self.statement()?.ancestors().find(|a| a.kind().is_abstract_type_declaration())
    }

    fn temp_initializer(&self) -> Option<Node<'_>> {
        self.temp().child("initializer")
    }

    fn temp_has_initializer(&self) -> bool {
        self.temp_initializer().is_some()
    }

    fn is_temp_declared_in_static_method(&self) -> bool {
        self.method_declaration().is_some_and(|m| m.modifiers() & modifier::STATIC != 0)
    }

    fn is_declared_in_anonymous_class(&self) -> bool {
        self.temp().ancestors().any(|a| a.is(NodeKind::AnonymousClassDeclaration))
    }

    // ── Settings ────────────────────────────────────────────────────────────

    /// `canEnableSettingDeclareInConstructors()`.
    pub fn can_enable_setting_declare_in_constructors(&self) -> bool {
        !self.declare_static
            && !self.initializer_uses_local_types
            && !self.method_declaration().is_some_and(|m| m.flag("constructor"))
            && !self.is_declared_in_anonymous_class()
            && !self.is_temp_declared_in_static_method()
            && self.temp_has_initializer()
    }

    /// `canEnableSettingDeclareInMethod()`.
    pub fn can_enable_setting_declare_in_method(&self) -> bool {
        !self.declare_final && self.temp_has_initializer()
    }

    /// `canEnableSettingDeclareInFieldDeclaration()`.
    pub fn can_enable_setting_declare_in_field_declaration(&self) -> bool {
        !self.initializer_uses_local_types && self.temp_has_initializer()
    }

    // ── Initial conditions ──────────────────────────────────────────────────

    /// `checkInitialConditions(pm)`.
    pub fn check_initial_conditions(&mut self) -> Status {
        // `Checks.isDeclaredIn(fTempDeclarationNode, MethodDeclaration.class)`.
        if !self.is_declared_in_method() {
            return Status::fatal(msg("PromoteTempToFieldRefactoring_only_declared_in_methods"));
        }
        // The fragment of a `VariableDeclarationStatement` is neither a parameter nor a catch
        // clause variable.
        if let Some(declaring_type) = crate::semantic_ast::resolve::find_parent_type(self.temp()) {
            if declaring_type.is(NodeKind::TypeDeclaration) && declaring_type.flag("interface") {
                return Status::fatal(msg("PromoteTempToFieldRefactoring_interface_methods"));
            }
        }
        let result = self.check_temp_type_for_local_type_usage();
        if let Some(result) = result.filter(|r| r.has_fatal_error()) {
            return result;
        }
        self.check_temp_initializer_for_local_type_usage();
        self.initialize_defaults();
        Status::ok()
    }

    /// `Checks.isDeclaredIn(declaration, MethodDeclaration.class)`.
    fn is_declared_in_method(&self) -> bool {
        let Some(initializer) = self.method_declaration() else { return false };
        let Some(anonymous) = self.temp().ancestors().find(|a| a.is(NodeKind::AnonymousClassDeclaration)) else { return true };
        // The variable of an initializer of an anonymous class is not a local variable of the
        // method around it.
        !initializer.is_ancestor_or_self_of(anonymous)
    }

    /// `checkTempTypeForLocalTypeUsage()`.
    fn check_temp_type_for_local_type_usage(&mut self) -> Option<Status> {
        let ast = self.ast.clone();
        let cannot_promote = || Some(Status::fatal(msg("PromoteTempToFieldRefactoring_cannot_promote")));
        let Some(statement) = ast.node(self.temp).ancestors().find(|a| a.is(NodeKind::VariableDeclarationStatement)) else { return cannot_promote() };
        let Some(typ) = statement.child("type") else { return cannot_promote() };
        // `type.resolveBinding() == null`: the type of the variable is unresolved.
        if ast.node(self.temp).child("name").and_then(|n| n.binding()).and_then(|b| b.var_type()).is_none() {
            return cannot_promote();
        }
        let mut analyzer = LocalTypeAndVariableUsageAnalyzer::new(self.method_type_parameters());
        analyzer.analyze(typ);
        let uses_local_types = !analyzer.references_to_enclosing.is_empty();
        self.temp_type_uses_class_type_variables = analyzer.class_type_variables_used;
        if uses_local_types {
            return Some(Status::fatal(msg("PromoteTempToFieldRefactoring_uses_type_declared_locally")));
        }
        None
    }

    /// `checkTempInitializerForLocalTypeUsage()`.
    fn check_temp_initializer_for_local_type_usage(&mut self) {
        let Some(initializer) = self.temp_initializer() else { return };
        let mut analyzer = LocalTypeAndVariableUsageAnalyzer::new(self.method_type_parameters());
        analyzer.analyze(initializer);
        self.initializer_uses_local_types = !analyzer.references_to_enclosing.is_empty();
    }

    /// The keys of `getMethodDeclaration().resolveBinding().getTypeParameters()`.
    fn method_type_parameters(&self) -> Vec<String> {
        self.method_declaration().and_then(|m| m.binding()).map(|b| b.type_parameters().iter().map(|t| t.key().to_owned()).collect()).unwrap_or_default()
    }

    /// `initializeDefaults()`.
    fn initialize_defaults(&mut self) {
        self.visibility = modifier::PRIVATE;
        self.declare_static = self.method_declaration().is_some_and(|m| m.modifiers() & modifier::STATIC != 0);
        self.declare_final = false;
        if self.can_enable_setting_declare_in_method() {
            self.initialize_in = INITIALIZE_IN_METHOD;
        } else if self.can_enable_setting_declare_in_field_declaration() {
            self.initialize_in = INITIALIZE_IN_FIELD;
        } else if self.can_enable_setting_declare_in_constructors() {
            self.initialize_in = INITIALIZE_IN_CONSTRUCTOR;
        }
    }

    // ── Names ───────────────────────────────────────────────────────────────

    /// `guessFieldNames()`.
    pub fn guess_field_names(&self) -> Vec<String> {
        let temp = self.temp();
        let Some(name) = temp.child("name") else { return Vec::new() };
        let Some(binding) = name.binding() else { return Vec::new() };
        let raw = naming::variable_binding_base_name(binding, &self.options);
        let excluded = self.names_of_fields_in_declaring_type();
        let modifiers = self.modifiers();
        let kind = if modifiers & modifier::FINAL != 0 && modifiers & modifier::STATIC != 0 {
            VarKind::StaticFinalField
        } else if modifiers & modifier::STATIC != 0 {
            VarKind::StaticField
        } else {
            VarKind::InstanceField
        };
        naming::suggest_variable_names(kind, &raw, dimensions(temp), &excluded, &self.options, true)
    }

    /// `getInitialFieldName()`.
    fn initial_field_name(&self) -> String {
        self.guess_field_names().into_iter().next().unwrap_or_else(|| self.temp().child("name").map(|n| n.identifier()).unwrap_or_default())
    }

    /// `getNamesOfFieldsInDeclaringType()`.
    fn names_of_fields_in_declaring_type(&self) -> Vec<String> {
        let Some(t) = self.enclosing_type().filter(|t| t.is(NodeKind::TypeDeclaration)) else { return Vec::new() };
        let mut names = Vec::new();
        for field in t.list("bodyDeclarations").into_iter().filter(|d| d.is(NodeKind::FieldDeclaration)) {
            for fragment in field.list("fragments") {
                names.push(fragment.child("name").map(|n| n.identifier()).unwrap_or_default());
            }
        }
        names
    }

    // ── Final conditions ────────────────────────────────────────────────────

    /// `checkFinalConditions(pm)`.
    pub fn check_final_conditions(&self) -> Status {
        let mut result = Status::ok();
        result.merge(self.check_clashes_with_existing_fields());
        if self.initialize_in == INITIALIZE_IN_CONSTRUCTOR {
            result.merge(self.check_clashes_in_constructors());
        }
        result
    }

    /// `checkClashesWithExistingFields()`.
    fn check_clashes_with_existing_fields(&self) -> Status {
        for declaration in self.field_declarations() {
            for fragment in declaration.list("fragments") {
                if fragment.child("name").is_some_and(|n| n.identifier() == self.field_name) {
                    return Status::fatal(msg("PromoteTempToFieldRefactoring_Name_conflict_with_field"));
                }
            }
        }
        Status::ok()
    }

    /// `checkClashesInConstructors()`.
    fn check_clashes_in_constructors(&self) -> Status {
        let Some(declaration) = self.method_declaration().and_then(|m| m.parent()).filter(|d| d.is(NodeKind::TypeDeclaration)) else { return Status::ok() };
        for method in declaration.list("bodyDeclarations").into_iter().filter(|d| d.is(NodeKind::MethodDeclaration) && d.flag("constructor")) {
            let mut names: Vec<String> = Vec::new();
            for n in method.descendants() {
                if n.is(NodeKind::SimpleName) {
                    names.push(n.identifier());
                }
            }
            if names.contains(&self.field_name) {
                let label = method.binding().map(|b| b.key().to_owned()).unwrap_or_default();
                let message = crate::correction::messages::format(msg("PromoteTempToFieldRefactoring_Name_conflict"), &[self.field_name.as_str(), label.as_str()]);
                return Status::fatal(message);
            }
        }
        Status::ok()
    }

    /// `getFieldDeclarations()`.
    fn field_declarations(&self) -> Vec<Node<'_>> {
        let Some(parent) = self.method_declaration().and_then(|m| m.parent()) else { return Vec::new() };
        parent.list("bodyDeclarations").into_iter().filter(|d| d.is(NodeKind::FieldDeclaration)).collect()
    }

    // ── Change ──────────────────────────────────────────────────────────────

    /// `createChange(pm)`.
    pub fn create_change(&mut self) -> CuRewrite {
        if self.field_name.is_empty() {
            self.field_name = self.initial_field_name();
        }
        let mut cu = CuRewrite::new(&self.ast, &self.options);
        self.name_positions.clear();
        if self.initialize_in == INITIALIZE_IN_METHOD && self.temp_has_initializer() {
            self.add_local_declaration_split(&mut cu);
        } else {
            self.add_local_declaration_removal(&mut cu);
        }
        if self.initialize_in == INITIALIZE_IN_CONSTRUCTOR {
            self.add_initializers_to_constructors(&mut cu);
        }
        self.add_temp_renames(&mut cu);
        self.add_field_declaration(&mut cu);
        cu
    }

    /// `addTempRenames(rewrite)`: the linked "name" group tracks every reference; a changed
    /// name replaces them.
    fn add_temp_renames(&mut self, cu: &mut CuRewrite) {
        let ast = self.ast.clone();
        let temp = ast.node(self.temp);
        let no_name_change = temp.child("name").is_some_and(|n| n.identifier() == self.field_name);
        let Some(binding) = temp.child("name").and_then(|n| n.binding()) else { return };
        // `TempOccurrenceAnalyzer(declaration, false).getReferenceNodes()`: no declaration, no
        // javadoc. (Upstream iterates a `HashSet`, so the order is unspecified.)
        let references: Vec<Node<'_>> = ast
            .root()
            .descendants()
            .filter(|n| n.is(NodeKind::SimpleName) && !super::checks::is_inside_javadoc(*n) && !is_declaration_name_of_variable(*n) && n.binding().is_some_and(|b| b == binding))
            .collect();
        for occurrence in references {
            if no_name_change {
                cu.rewrite.track(occurrence.id);
                self.name_positions.push((RNode::Orig(occurrence.id), 1));
            } else {
                let name = cu.rewrite.new_simple_name(&self.field_name);
                self.name_positions.push((name, 1));
                cu.rewrite.replace(RNode::Orig(occurrence.id), Some(name));
            }
        }
    }

    /// `addLocalDeclarationRemoval(rewrite)`.
    fn add_local_declaration_removal(&self, cu: &mut CuRewrite) {
        let Some(statement) = self.statement() else { return };
        let fragments = statement.list("fragments");
        cu.rewrite.remove(RNode::Orig(self.temp));
        if fragments.len() == 1 {
            cu.rewrite.remove(RNode::Orig(statement.id));
        }
    }

    /// `addLocalDeclarationSplit(rewrite)`.
    fn add_local_declaration_split(&mut self, cu: &mut CuRewrite) {
        let ast = self.ast.clone();
        let Some(statement) = self.statement().map(|s| s.id).map(|id| ast.node(id)) else { return };
        let Some(parent) = statement.parent() else { return };
        // A switch statement or a block; a declaration is not a control statement body.
        let statements = parent.list("statements");
        let Some(statement_index) = statements.iter().position(|s| s.id == statement.id) else { return };
        let new_statement = self.create_new_assignment_statement(cu);
        let fragments = statement.list("fragments");
        let Some(fragment_index) = fragments.iter().position(|f| f.id == self.temp) else { return };
        if fragments.len() == 1 {
            cu.rewrite.replace(RNode::Orig(statement.id), Some(new_statement));
            return;
        }
        for fragment in &fragments[fragment_index..] {
            cu.rewrite.remove(RNode::Orig(fragment.id));
        }
        if fragment_index == 0 {
            cu.rewrite.remove(RNode::Orig(statement.id));
        }
        // `ListRewrite.insertAt`: statements and fields are bound to the previous element.
        cu.rewrite.set_insert_bound_to_previous(new_statement);
        cu.rewrite.list_insert_at(RNode::Orig(parent.id), "statements", new_statement, statement_index as i32 + 1);
        if fragment_index + 1 < fragments.len() {
            let first_after = fragments[fragment_index + 1];
            let copy_first = cu.rewrite.create_copy_target(first_after.id);
            let rest = cu.rewrite.new_node(NodeKind::VariableDeclarationStatement);
            let mut copied = vec![copy_first];
            let typ = cu.rewrite.create_copy_target(statement.child("type").expect("declared type").id);
            cu.rewrite.put_child(rest, "type", typ);
            let modifiers = statement.list("modifiers");
            if let (Some(first), Some(last)) = (modifiers.first(), modifiers.last()) {
                let copy = cu.rewrite.list_create_range_target(RNode::Orig(statement.id), "modifiers", first.id, last.id, None, false);
                cu.rewrite.put_list(rest, "modifiers", vec![copy]);
            }
            for fragment in &fragments[fragment_index + 2..] {
                copied.push(cu.rewrite.create_copy_target(fragment.id));
            }
            cu.rewrite.put_list(rest, "fragments", copied);
            cu.rewrite.set_insert_bound_to_previous(rest);
            cu.rewrite.list_insert_at(RNode::Orig(parent.id), "statements", rest, statement_index as i32 + 2);
        }
    }

    /// `createNewAssignmentStatement(rewrite)`.
    fn create_new_assignment_statement(&mut self, cu: &mut CuRewrite) -> RNode {
        let name = cu.rewrite.new_simple_name(&self.field_name);
        self.name_positions.push((name, 0));
        let initializer = self.temp_initializer_copy(cu);
        let assignment = cu.rewrite.new_assignment(name, "=", initializer);
        cu.rewrite.new_expression_statement(assignment)
    }

    /// `getTempInitializerCopy(rewrite)`.
    fn temp_initializer_copy(&self, cu: &mut CuRewrite) -> RNode {
        let ast = self.ast.clone();
        let temp = ast.node(self.temp);
        let initializer = temp.child("initializer").expect("initializer");
        let copy = cu.rewrite.create_copy_target(initializer.id);
        if initializer.is(NodeKind::ArrayInitializer) && dimensions(temp) > 0 {
            let context = import_context(&ast, temp, &self.options);
            let typ = super::extract_method::new_type(cu, &self.options, temp, &context, false);
            let creation = cu.rewrite.new_node(NodeKind::ArrayCreation);
            cu.rewrite.put_child(creation, "type", typ);
            cu.rewrite.put_child(creation, "initializer", copy);
            return creation;
        }
        copy
    }

    /// `addInitializersToConstructors(rewrite)`.
    fn add_initializers_to_constructors(&mut self, cu: &mut CuRewrite) {
        let ast = self.ast.clone();
        let Some(declaration) = self.method_declaration().and_then(|m| m.parent()).map(|d| ast.node(d.id)).filter(|d| d.kind().is_abstract_type_declaration()) else { return };
        let constructors: Vec<Node<'_>> = if declaration.is(NodeKind::TypeDeclaration) {
            declaration.list("bodyDeclarations").into_iter().filter(|d| d.is(NodeKind::MethodDeclaration) && d.flag("constructor")).collect()
        } else {
            Vec::new()
        };
        if constructors.is_empty() {
            let constructor = cu.rewrite.new_node(NodeKind::MethodDeclaration);
            cu.rewrite.put_simple(constructor, "constructor", "true");
            let modifiers = cu.rewrite.new_modifiers(declaration.modifiers() & (modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE));
            cu.rewrite.put_list(constructor, "modifiers", modifiers);
            let name = cu.rewrite.new_simple_name(&declaration.child("name").map(|n| n.identifier()).unwrap_or_default());
            cu.rewrite.put_child(constructor, "name", name);
            cu.rewrite.put_list(constructor, "parameters", Vec::new());
            let statement = self.create_new_assignment_statement(cu);
            let body = cu.rewrite.new_block(vec![statement]);
            cu.rewrite.put_child(constructor, "body", body);
            let index = compute_insert_index_for_new_constructor(declaration);
            cu.rewrite.list_insert_at(RNode::Orig(declaration.id), "bodyDeclarations", constructor, index);
        } else {
            for constructor in constructors {
                if should_insert_temp_initialization(constructor) {
                    let Some(body) = constructor.child("body") else { continue };
                    let statement = self.create_new_assignment_statement(cu);
                    // `ListRewrite.insertLast` binds the node to the previous element.
                    cu.rewrite.set_insert_bound_to_previous(statement);
                    cu.rewrite.list_insert_last(RNode::Orig(body.id), "statements", statement);
                }
            }
        }
    }

    /// `addFieldDeclaration(rewrite)`.
    fn add_field_declaration(&mut self, cu: &mut CuRewrite) {
        let ast = self.ast.clone();
        let Some(parent) = self.method_declaration().and_then(|m| m.parent()).map(|p| ast.node(p.id)) else { return };
        let declarations = parent.list("bodyDeclarations");
        let insert_index = match declarations.iter().rposition(|d| d.is(NodeKind::FieldDeclaration)) {
            None => 0,
            Some(last) => last as i32 + 1,
        };
        let declaration = self.create_new_field_declaration(cu);
        cu.rewrite.set_insert_bound_to_previous(declaration);
        cu.rewrite.list_insert_at(RNode::Orig(parent.id), "bodyDeclarations", declaration, insert_index);
    }

    /// `createNewFieldDeclaration(rewrite)`.
    fn create_new_field_declaration(&mut self, cu: &mut CuRewrite) -> RNode {
        let ast = self.ast.clone();
        let temp = ast.node(self.temp);
        let fragment = cu.rewrite.new_node(NodeKind::VariableDeclarationFragment);
        let name = cu.rewrite.new_simple_name(&self.field_name);
        cu.rewrite.put_child(fragment, "name", name);
        self.name_positions.push((name, 1));
        let dimensions: Vec<RNode> = temp.list("extraDimensions2").iter().map(|d| cu.rewrite.create_copy_target(d.id)).collect();
        cu.rewrite.put_list(fragment, "extraDimensions2", dimensions);
        if self.initialize_in == INITIALIZE_IN_FIELD {
            if let Some(initializer) = temp.child("initializer") {
                let copy = cu.rewrite.create_copy_target(initializer.id);
                cu.rewrite.put_child(fragment, "initializer", copy);
            }
        }
        let statement = self.statement().map(|s| ast.node(s.id)).expect("declaration statement");
        let declared = statement.child("type").expect("declared type");
        let inferred = temp.child("name").and_then(|n| n.binding()).and_then(|b| b.var_type());
        let typ = match inferred.filter(|_| is_var_type(declared)) {
            // "var" can't declare a field: the inferred type is used. The import rewrite is
            // not applied (upstream creates a fresh one), so no import is added.
            Some(binding) => {
                let mut imports = ImportRewrite::create_for_corrections(ast.clone(), &self.options);
                let context = import_context(&ast, temp, &self.options);
                imports.add_import_type(binding, &mut cu.rewrite, &context, TypeLocation::Field)
            }
            None => cu.rewrite.create_copy_target(declared.id),
        };
        let modifiers = cu.rewrite.new_modifiers(self.modifiers());
        cu.rewrite.new_field_declaration(fragment, modifiers, typ)
    }

    /// `getModifiers()`.
    fn modifiers(&self) -> i32 {
        let mut flags = self.visibility;
        if self.declare_final {
            flags |= modifier::FINAL;
        }
        if self.declare_static {
            flags |= modifier::STATIC;
        }
        flags
    }
}

/// `ASTNodes.isVarType(node, astRoot)` for a declared type.
fn is_var_type(typ: Node<'_>) -> bool {
    typ.is(NodeKind::SimpleType) && typ.child("name").is_some_and(|n| n.is(NodeKind::SimpleName) && n.identifier() == "var")
}

/// `ASTNodes.getDimensions(declaration)`.
fn dimensions(declaration: Node<'_>) -> usize {
    let mut dim = declaration.list("extraDimensions2").len();
    let typ = if declaration.is(NodeKind::SingleVariableDeclaration) { declaration.child("type") } else { declaration.parent().and_then(|p| p.child("type")) };
    if let Some(t) = typ.filter(|t| t.is(NodeKind::ArrayType)) {
        dim += t.list("dimensions").len();
    }
    dim
}

/// `node.getParent() instanceof VariableDeclaration && parent.getName() == node`.
fn is_declaration_name_of_variable(node: Node<'_>) -> bool {
    node.location_is("name") && node.parent().is_some_and(|p| matches!(p.kind(), NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration))
}

/// `computeInsertIndexForNewConstructor(declaration)`.
fn compute_insert_index_for_new_constructor(declaration: Node<'_>) -> i32 {
    let declarations = declaration.list("bodyDeclarations");
    if declarations.is_empty() {
        return 0;
    }
    match declarations.iter().position(|d| d.is(NodeKind::MethodDeclaration)) {
        Some(i) => i as i32,
        None => declarations.len() as i32,
    }
}

/// `shouldInsertTempInitialization(constructor)`.
fn should_insert_temp_initialization(constructor: Node<'_>) -> bool {
    let Some(body) = constructor.child("body") else { return false };
    !body.list("statements").first().is_some_and(|s| s.is(NodeKind::ConstructorInvocation))
}

/// `PromoteTempToFieldRefactoring.LocalTypeAndVariableUsageAnalyzer`.
struct LocalTypeAndVariableUsageAnalyzer {
    local_definitions: Vec<String>,
    references_to_enclosing: Vec<NodeId>,
    method_type_variables: Vec<String>,
    class_type_variables_used: bool,
}

impl LocalTypeAndVariableUsageAnalyzer {
    fn new(method_type_variables: Vec<String>) -> Self {
        LocalTypeAndVariableUsageAnalyzer { local_definitions: Vec::new(), references_to_enclosing: Vec::new(), method_type_variables, class_type_variables_used: false }
    }

    fn analyze(&mut self, node: Node<'_>) {
        super::walk(node, &mut |n| {
            if n.is(NodeKind::SimpleName) {
                self.visit_simple_name(n);
            }
            !super::is_doc(n)
        });
    }

    fn visit_simple_name(&mut self, node: Node<'_>) {
        let declaration = is_declaration(node);
        if let Some(t) = node.type_binding() {
            if t.is_local() {
                if declaration {
                    self.local_definitions.push(t.key().to_owned());
                } else if !self.local_definitions.iter().any(|k| k == t.key()) {
                    self.references_to_enclosing.push(node.id);
                }
            }
            if t.is_type_variable() {
                if declaration {
                    self.local_definitions.push(t.key().to_owned());
                } else if !self.local_definitions.iter().any(|k| k == t.key()) {
                    if self.method_type_variables.iter().any(|k| k == t.key()) {
                        self.references_to_enclosing.push(node.id);
                    } else {
                        self.class_type_variables_used = true;
                    }
                }
            }
        }
        if let Some(b) = node.binding() {
            if b.is_variable() && !b.is_field() {
                if declaration {
                    self.local_definitions.push(b.key().to_owned());
                } else if !self.local_definitions.iter().any(|k| k == b.key()) {
                    self.references_to_enclosing.push(node.id);
                }
            }
        }
    }
}
