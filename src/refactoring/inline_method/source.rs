//! Port of `SourceProvider` and `SourceAnalyzer`: the method declaration to
//! inline and what is needed to turn its body into code blocks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::refactoring::flow::{self, ComputeMode, FlowAnalyzer, FlowContext};
use crate::refactoring::{accept, msg, Status, Visitor};
use crate::rewrite::indent;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

use super::{CallContext, Edit};

/// `SourceProvider.EXPRESSION_MODE` / `STATEMENT_MODE` / `RETURN_STATEMENT_MODE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerMode {
    None,
    Expression,
    Statement,
    ReturnStatement,
}

/// `ParameterData`.
#[derive(Clone, Debug)]
pub struct ParameterData {
    pub name: String,
    pub var_key: String,
    pub is_final: bool,
    pub access_mode: i32,
    pub references: Vec<NodeId>,
}

impl ParameterData {
    pub fn is_read_only(&self) -> bool {
        self.access_mode & (flow::READ | flow::READ_POTENTIAL) != 0
    }

    pub fn is_write(&self) -> bool {
        self.access_mode & (flow::WRITE | flow::WRITE_POTENTIAL | flow::UNKNOWN) != 0
    }

    /// `getSimplifiedAccessMode()`.
    pub fn simplified_access_mode(&self) -> i32 {
        if self.is_write() {
            flow::WRITE
        } else if self.is_read_only() {
            flow::READ
        } else {
            flow::UNUSED
        }
    }

    pub fn number_of_accesses(&self) -> usize {
        self.references.len()
    }
}

/// `SourceAnalyzer.NameData`.
#[derive(Clone, Debug)]
pub struct NameData {
    pub name: String,
    pub references: Vec<NodeId>,
}

/// `SourceProvider` over a method declaration of `ast`.
pub struct SourceProvider {
    pub ast: Arc<Ast>,
    pub options: BTreeMap<String, String>,
    pub decl: NodeId,
    pub parameters: Vec<ParameterData>,
    pub names: Vec<(String, NameData)>,
    pub implicit_receivers: Vec<NodeId>,
    pub types_to_import: Vec<NodeId>,
    pub statics_to_import: Vec<NodeId>,
    pub type_parameter_references: Vec<(String, NameData)>,
    pub method_type_parameter_references: Vec<(String, NameData)>,
    pub array_access: bool,
    pub has_super_method_invocation: bool,
    pub has_super_field_access: bool,
    pub interrupted_execution_flow: bool,
    accesses_private: bool,
    accesses_protected: bool,
    accesses_package_private: bool,
    pub must_eval_returned_expression: bool,
    pub return_value_needs_local_variable: bool,
    pub return_expressions: Vec<NodeId>,
    pub marker_mode: MarkerMode,
}

/// `Strings.convertIntoLines`.
fn convert_into_lines(content: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = content.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut current));
            }
            '\n' => lines.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    lines.push(current);
    lines
}

fn contains_only_whitespaces(line: &str) -> bool {
    line.chars().all(|c| c == ' ' || c == '\t')
}

fn trim_leading_tabs_and_spaces(line: &str) -> String {
    line.trim_start_matches([' ', '\t']).to_owned()
}

/// `Strings.trimIndentation(lines, tabWidth, indentWidth, considerFirstLine=false)`.
fn trim_indentation(lines: &mut [String], tab_width: i32, indent_width: i32) {
    let mut to_do: Vec<bool> = vec![false; lines.len()];
    let mut min_indent = i32::MAX;
    for i in 1..lines.len() {
        if contains_only_whitespaces(&lines[i]) {
            continue;
        }
        to_do[i] = true;
        let units = indent::measure_indent_units(&indent::to_u16(&lines[i]), tab_width, indent_width);
        if units < min_indent {
            min_indent = units;
        }
    }
    if min_indent > 0 && min_indent != i32::MAX {
        for i in 1..lines.len() {
            if to_do[i] {
                lines[i] = indent::trim_indent(&lines[i], min_indent, tab_width, indent_width);
            } else {
                let units = indent::measure_indent_units(&indent::to_u16(&lines[i]), tab_width, indent_width);
                if units > min_indent {
                    lines[i] = indent::trim_indent(&lines[i], min_indent, tab_width, indent_width);
                } else {
                    lines[i] = trim_leading_tabs_and_spaces(&lines[i]);
                }
            }
        }
    }
}

impl SourceProvider {
    pub fn new(ast: Arc<Ast>, options: BTreeMap<String, String>, decl: Node<'_>) -> SourceProvider {
        let parameters = decl
            .list("parameters")
            .iter()
            .map(|p| ParameterData {
                name: p.child("name").map(|n| n.identifier()).unwrap_or_default(),
                var_key: p.child("name").and_then(|n| n.binding()).map(|b| b.key().to_owned()).unwrap_or_default(),
                is_final: p.modifiers() & modifier::FINAL != 0,
                access_mode: flow::UNUSED,
                references: Vec::new(),
            })
            .collect();
        SourceProvider {
            ast,
            options,
            decl: decl.id,
            parameters,
            names: Vec::new(),
            implicit_receivers: Vec::new(),
            types_to_import: Vec::new(),
            statics_to_import: Vec::new(),
            type_parameter_references: Vec::new(),
            method_type_parameter_references: Vec::new(),
            array_access: false,
            has_super_method_invocation: false,
            has_super_field_access: false,
            interrupted_execution_flow: false,
            accesses_private: false,
            accesses_protected: false,
            accesses_package_private: false,
            must_eval_returned_expression: false,
            return_value_needs_local_variable: true,
            return_expressions: Vec::new(),
            marker_mode: MarkerMode::None,
        }
    }

    pub fn declaration(&self) -> Node<'_> {
        self.ast.node(self.decl)
    }

    fn body(&self) -> Option<Node<'_>> {
        self.declaration().child("body")
    }

    pub fn statements(&self) -> Vec<Node<'_>> {
        self.body().map(|b| b.list("statements")).unwrap_or_default()
    }

    pub fn method_name(&self) -> String {
        self.declaration().child("name").map(|n| n.identifier()).unwrap_or_default()
    }

    pub fn is_static(&self) -> bool {
        self.declaration().modifiers() & modifier::STATIC != 0
    }

    pub fn is_synchronized(&self) -> bool {
        self.declaration().modifiers() & modifier::SYNCHRONIZED != 0
    }

    pub fn is_varargs(&self) -> bool {
        self.declaration().list("parameters").last().is_some_and(|p| p.flag("varargs"))
    }

    pub fn vararg_index(&self) -> usize {
        self.declaration().list("parameters").len().saturating_sub(1)
    }

    pub fn number_of_statements(&self) -> usize {
        self.statements().len()
    }

    pub fn has_return_value(&self) -> bool {
        self.declaration().binding().and_then(|b| b.return_type()).is_some_and(|r| r.name() != "void")
    }

    pub fn return_type(&self) -> Option<BindingRef<'_>> {
        self.declaration().binding().and_then(|b| b.return_type())
    }

    /// `isSimpleFunction()`.
    pub fn is_simple_function(&self) -> bool {
        let statements = self.statements();
        match statements.len() {
            0 => true,
            1 => statements[0].is(NodeKind::ReturnStatement),
            _ => false,
        }
    }

    /// `isDangligIf()`.
    pub fn is_dangling_if(&self) -> bool {
        let statements = self.statements();
        if statements.len() != 1 {
            return false;
        }
        let mut p = statements[0];
        loop {
            match p.kind() {
                NodeKind::IfStatement => return p.child("elseStatement").is_none(),
                NodeKind::WhileStatement | NodeKind::ForStatement | NodeKind::EnhancedForStatement | NodeKind::DoStatement | NodeKind::LabeledStatement => {
                    match p.child("body") {
                        Some(body) if !body.is(NodeKind::Block) => p = body,
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
    }

    pub fn receivers_to_be_updated(&self) -> usize {
        self.implicit_receivers.len()
    }

    pub fn last_statement(&self) -> Option<Node<'_>> {
        self.statements().last().copied()
    }

    /// `needsReturnedExpressionParenthesis(parent, locationInParent)`.
    pub fn needs_returned_expression_parenthesis(&self, parent: Node<'_>, location: &str) -> bool {
        match self.last_statement() {
            Some(last) if last.is(NodeKind::ReturnStatement) => match last.child("expression") {
                Some(e) => crate::correction::parentheses::needs_parentheses(e, parent, location),
                None => false,
            },
            _ => false,
        }
    }

    /// `returnTypeMatchesReturnExpressions()`.
    pub fn return_type_matches_return_expressions(&self) -> bool {
        let Some(return_type) = self.return_type() else { return true };
        self.return_expressions.iter().all(|id| self.ast.node(*id).type_binding().is_some_and(|t| t == return_type))
    }

    pub fn is_variable_referenced(&self, key: &str) -> bool {
        self.declaration().descendants().any(|n| n.is(NodeKind::SimpleName) && n.binding().is_some_and(|b| b.key() == key))
    }

    // ── SourceAnalyzer.checkActivation ──────────────────────────────────────

    /// `SourceProvider.checkActivation()`.
    pub fn check_activation(&mut self) -> Status {
        let mut result = Status::ok();
        let ast = self.ast.clone();
        let decl = ast.node(self.decl);
        // The unit has syntax errors.
        let has_problem_in = |from: usize, to: usize| ast.problems.iter().any(|p| p.is_error && p.source_start >= from as i32 && (p.source_start as usize) < to);
        if has_problem_in(decl.start(), decl.end()) {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_declaration_has_errors"));
            return result;
        }
        let Some(binding) = decl.binding() else {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_has_errors"));
            return result;
        };
        let modifiers = binding.modifiers();
        if modifiers & modifier::ABSTRACT != 0 || decl.child("body").is_none() && modifiers & modifier::NATIVE == 0 {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_abstract_methods"));
            return result;
        }
        if modifiers & modifier::NATIVE != 0 {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_native_methods"));
            return result;
        }
        let Some(body) = decl.child("body") else { return result };
        // AccessAnalyzer
        let mut access = AccessAnalyzer::default();
        accept(decl, &mut access);
        self.accesses_private = access.accesses_private;
        self.accesses_protected = access.accesses_protected;
        self.accesses_package_private = access.accesses_package_private;
        // ActivationAnalyzer
        let mut activation = ActivationAnalyzer {
            status: Status::ok(),
            last_node: body.list("statements").last().map(|n| n.id),
            binding: binding.method_declaration().or(Some(binding)).map(|b| b.key().to_owned()),
            interrupted: false,
        };
        accept(decl, &mut activation);
        self.interrupted_execution_flow = activation.interrupted;
        result.merge(activation.status);
        if !result.has_fatal_error() {
            for p in decl.list("parameters") {
                if p.child("name").and_then(|n| n.binding()).is_none() {
                    result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_declaration_has_errors"));
                    return result;
                }
            }
            let Some(declaring) = binding.declaring_class() else {
                result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_typedeclaration_has_errors"));
                return result;
            };
            self.type_parameter_references = declaring.type_parameters().iter().map(|t| (t.key().to_owned(), NameData { name: t.name().to_owned(), references: Vec::new() })).collect();
            self.method_type_parameter_references = binding.type_parameters().iter().map(|t| (t.key().to_owned(), NameData { name: t.name().to_owned(), references: Vec::new() })).collect();
        }
        if self.is_varargs() {
            if let Some(last) = decl.list("parameters").last().and_then(|p| p.child("name")).and_then(|n| n.binding()) {
                let key = last.key().to_owned();
                self.array_access = body.descendants().any(|n| {
                    n.is(NodeKind::ArrayAccess) && n.child("array").is_some_and(|a| a.is(NodeKind::SimpleName) && a.binding().is_some_and(|b| b.key() == key))
                });
            }
        }
        result
    }

    // ── SourceAnalyzer.initialize / SourceProvider.initialize ───────────────

    /// `SourceProvider.initialize()`.
    pub fn initialize(&mut self) {
        let ast = self.ast.clone();
        let decl = ast.node(self.decl);
        let Some(body) = decl.child("body") else { return };
        // first collect the static imports.
        let (types, statics) = crate::features::organize_imports::operation::import_references(body);
        self.types_to_import = types.iter().map(|n| n.id).collect();
        self.statics_to_import = statics.iter().map(|n| n.id).collect();
        let statics_set: HashSet<NodeId> = self.statics_to_import.iter().copied().collect();

        // Now collect implicit references and name references.
        let parameter_keys: HashMap<String, usize> = self.parameters.iter().enumerate().map(|(i, p)| (p.var_key.clone(), i)).collect();
        let mut collector = UpdateCollector {
            type_counter: 0,
            statics: &statics_set,
            parameter_keys: &parameter_keys,
            parameters: &mut self.parameters,
            names: Vec::new(),
            name_index: HashMap::new(),
            implicit_receivers: Vec::new(),
            has_super_method_invocation: false,
            has_super_field_access: false,
            type_parameters: &mut self.type_parameter_references,
            method_type_parameters: &mut self.method_type_parameter_references,
        };
        accept(body, &mut collector);
        self.names = collector.names;
        self.implicit_receivers = collector.implicit_receivers;
        self.has_super_method_invocation = collector.has_super_method_invocation;
        self.has_super_field_access = collector.has_super_field_access;

        // flow of the parameters
        let number_of_locals = flow::local_variable_index(decl);
        let mut context = FlowContext::new(0, number_of_locals + 1);
        context.set_consider_access_mode(true);
        context.set_compute_mode(ComputeMode::Merge);
        let statements = body.list("statements");
        let info = FlowAnalyzer::in_out(&context, &statements);
        for (i, p) in decl.list("parameters").iter().enumerate() {
            if let Some(binding) = p.child("name").and_then(|n| n.binding()) {
                let mode = flow_access_mode(&info, &context, binding.id);
                self.parameters[i].access_mode = mode;
            }
        }

        // return analysis
        self.must_eval_returned_expression = false;
        self.return_value_needs_local_variable = true;
        self.return_expressions.clear();
        if self.has_return_value() {
            if let Some(last) = self.last_statement() {
                let mut analyzer = ReturnAnalyzer { must_eval: false, needs_local: true, expressions: Vec::new() };
                accept(last, &mut analyzer);
                self.must_eval_returned_expression = analyzer.must_eval;
                self.return_value_needs_local_variable = analyzer.needs_local;
                self.return_expressions = analyzer.expressions;
            }
        }
    }

    // ── Access checks ───────────────────────────────────────────────────────

    fn only_accesses_public(&self) -> bool {
        !self.accesses_private && !self.accesses_protected && !self.accesses_package_private
    }

    /// `checkAccessCompatible(targetNode)`.
    pub fn check_access_compatible(&self, target: Node<'_>) -> Status {
        let mut result = Status::ok();
        if self.only_accesses_public() {
            return result;
        }
        let decl = self.declaration();
        let Some(decl_binding) = decl.binding() else {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_has_errors"));
            return result;
        };
        fn top_level(n: Node<'_>) -> Option<Node<'_>> {
            n.ancestors().filter(|a| a.kind().is_abstract_type_declaration()).last().or(n.kind().is_abstract_type_declaration().then_some(n))
        }
        let (type_node, decl_type_node) = (top_level(target), top_level(decl));
        if let (Some(a), Some(b)) = (type_node, decl_type_node) {
            if let (Some(x), Some(y)) = (a.binding(), b.binding()) {
                if x == y {
                    return result;
                }
            }
        }
        if self.accesses_private {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_accesses_private"));
            return result;
        }
        let target_package = target.ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
        let source_package = self.ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
        if target_package == source_package {
            return result;
        }
        if self.accesses_package_private {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_accesses_package_private"));
            return result;
        }
        let Some(type_binding) = decl_binding.declaring_class() else {
            result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_has_errors"));
            return result;
        };
        if let Some(type_node) = type_node {
            if let Some(target_type) = type_node.binding() {
                let implements = find_implemented_type(target_type, type_binding.qualified_name());
                let has_foreign_receiver = target.is(NodeKind::MethodInvocation) && target.child("expression").is_some_and(|e| !e.is(NodeKind::ThisExpression));
                if !implements || has_foreign_receiver {
                    result.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_methoddeclaration_accesses_protected"));
                }
            }
        }
        result
    }

    // ── Code blocks ─────────────────────────────────────────────────────────

    /// `getStatementRanges()` etc.: the ranges of the code blocks.
    fn ranges(&mut self, call_mode: NodeKind) -> Vec<(usize, usize)> {
        let ast = self.ast.clone();
        let statements = ast.node(self.decl).child("body").map(|b| b.list("statements")).unwrap_or_default();
        let create_range = |first: Node<'_>, last: Node<'_>| -> (usize, usize) {
            let start = first.extended_start();
            (start, last.extended_start() + last.extended_length())
        };
        if self.has_return_value() {
            if matches!(call_mode, NodeKind::ReturnStatement | NodeKind::YieldStatement) {
                self.marker_mode = MarkerMode::Statement;
                return statements.last().map(|last| vec![create_range(statements[0], *last)]).unwrap_or_default();
            }
            self.marker_mode = MarkerMode::Expression;
            let mut result = Vec::new();
            let size = statements.len();
            let mut return_statement: Option<Node<'_>> = None;
            match size {
                0 => return result,
                1 => {
                    let node = statements[0];
                    if node.is(NodeKind::ReturnStatement) {
                        return_statement = Some(node);
                    } else {
                        result.push(create_range(node, node));
                    }
                }
                _ => {
                    let node = statements[size - 1];
                    if node.is(NodeKind::ReturnStatement) {
                        result.push(create_range(statements[0], statements[size - 2]));
                        return_statement = Some(node);
                    } else {
                        result.push(create_range(statements[0], statements[size - 1]));
                    }
                }
            }
            if let Some(rs) = return_statement {
                if let Some(exp) = rs.child("expression") {
                    if !exp.is(NodeKind::LambdaExpression) && has_nls(rs) {
                        result.push(create_range(exp, rs));
                    } else {
                        result.push(create_range(exp, exp));
                    }
                }
            }
            result
        } else {
            match statements.last() {
                Some(last) if last.is(NodeKind::ReturnStatement) => {
                    self.marker_mode = MarkerMode::ReturnStatement;
                    if statements.len() <= 1 {
                        Vec::new()
                    } else {
                        vec![create_range(statements[0], statements[statements.len() - 2])]
                    }
                }
                _ => {
                    self.marker_mode = MarkerMode::Statement;
                    match statements.last() {
                        Some(last) => vec![create_range(statements[0], *last)],
                        None => Vec::new(),
                    }
                }
            }
        }
    }

    /// `isSingleControlStatementWithoutBlock()`.
    fn is_single_control_statement_without_block(&self) -> bool {
        let statements = self.statements();
        if statements.len() != 1 {
            return false;
        }
        let s = statements[0];
        match s.kind() {
            NodeKind::IfStatement => !s.child("thenStatement").is_some_and(|t| t.is(NodeKind::Block)) && !s.child("elseStatement").is_some_and(|t| t.is(NodeKind::Block)),
            NodeKind::ForStatement | NodeKind::WhileStatement => !s.child("body").is_some_and(|t| t.is(NodeKind::Block)),
            _ => false,
        }
    }

    /// `getCodeBlocks(context, importRewrite)`: the texts of the code blocks
    /// of the body with the call context applied.
    pub fn get_code_blocks(&mut self, context: &mut CallContext<'_>) -> Vec<String> {
        let ast = self.ast.clone();
        let mut edits: Vec<Edit> = Vec::new();
        self.replace_parameter_with_expression(context, &mut edits);
        self.update_implicit_receivers(context, &mut edits);
        self.make_names_unique(context, &mut edits);
        self.update_type_references(context, &mut edits);
        self.update_static_references(context, &mut edits);
        self.update_type_variables(context, &mut edits);
        self.update_method_type_variable(context, &mut edits);
        self.update_return_statements(context, &mut edits);
        let ranges = self.ranges(context.call_mode);
        let tab_width = indent::tab_width(&self.options);
        let indent_width = indent::indent_width(&self.options);
        let delimiter = crate::rewrite::analyzer::default_line_delimiter(&ast.source);
        edits.sort_by_key(|e| e.start);
        let mut result = Vec::new();
        for (start, end) in ranges {
            let mut text = String::new();
            let mut position = start;
            for edit in edits.iter().filter(|e| e.start >= start && e.end <= end) {
                if edit.start < position {
                    continue;
                }
                text.push_str(&ast.substring(position, edit.start));
                text.push_str(&edit.text);
                position = edit.end;
            }
            text.push_str(&ast.substring(position, end));
            let mut lines = convert_into_lines(&text);
            trim_indentation(&mut lines, tab_width, indent_width);
            if self.marker_mode == MarkerMode::Statement && lines.len() == 2 && self.is_single_control_statement_without_block() {
                lines[1] = format!("{}{}", indent::create_indentation_string(&self.options, 1), lines[1]);
            }
            result.push(lines.join(&delimiter));
        }
        result
    }

    fn replace_parameter_with_expression(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        for (i, argument) in context.arguments.iter().enumerate() {
            let Some(parameter) = self.parameters.get(i) else { continue };
            let expression_string = argument.text();
            for reference in &parameter.references {
                let element = self.ast.node(*reference);
                let mut new_text = expression_string.clone();
                let mut kind = argument.node_kind();
                if let Some(expression) = argument.node() {
                    if let Some(cast) = crate::correction::local_corrections::conversion::explicit_cast(expression, element) {
                        {
                            let ctx = crate::rewrite::import_rewrite::DefaultContext;
                            let type_name = context.type_name(cast, &ctx);
                            let operand = if crate::correction::parentheses::needs_parentheses_for_cast(expression, false) { format!("({new_text})") } else { new_text.clone() };
                            new_text = format!("({type_name}){operand}");
                            kind = Some(NodeKind::CastExpression);
                        }
                    }
                }
                if let (Some(kind), Some(parent), Some(location)) = (kind, element.parent(), element.location()) {
                    let needs = match argument.node() {
                        Some(expression) if kind == expression.kind() => crate::correction::parentheses::needs_parentheses(expression, parent, location),
                        _ => crate::correction::parentheses::needs_parentheses_placeholder(kind, parent, location),
                    };
                    if needs {
                        new_text = format!("({new_text})");
                    }
                }
                edits.push(Edit { start: element.start(), end: element.end(), text: new_text });
            }
        }
    }

    fn make_names_unique(&mut self, context: &mut CallContext<'_>, edits: &mut Vec<Edit>) {
        let add_name = !matches!(
            context.call_mode,
            NodeKind::ExpressionMethodReference | NodeKind::SuperMethodReference | NodeKind::CreationReference | NodeKind::TypeMethodReference
        );
        for (_, name_data) in &self.names {
            let mut current = Some(context.scope);
            while let Some(c) = current {
                if context.scopes.is_in_use(c, &name_data.name) {
                    break;
                }
                current = context.scopes.parent(c);
            }
            if current.is_some() {
                let new_name = context.scopes.create_name(context.scope, &name_data.name, add_name);
                for reference in &name_data.references {
                    let element = self.ast.node(*reference);
                    edits.push(Edit { start: element.start(), end: element.end(), text: new_name.clone() });
                }
            } else {
                context.scopes.create_name(context.scope, &name_data.name, true);
            }
        }
    }

    fn update_implicit_receivers(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        let Some(receiver) = context.receiver.clone() else { return };
        let source_type = self.declaration().binding().and_then(|b| b.declaring_class());
        let invocation_type = context.invocation().and_then(|i| {
            std::iter::once(i).chain(i.ancestors()).find(|a| a.kind().is_abstract_type_declaration() || a.is(NodeKind::AnonymousClassDeclaration)).and_then(|a| a.binding())
        });
        let get_receiver = |modifiers: i32, ctx: &CallContext<'_>| -> Option<String> {
            let mut receiver = receiver.clone();
            if invocation_type.is_some_and(|t| t.name() == receiver) {
                return None;
            }
            if !ctx.receiver_is_static && modifiers & modifier::STATIC != 0 {
                if receiver == "this" && invocation_type.zip(source_type).is_some_and(|(a, b)| a == b) {
                    return None;
                }
                let st = source_type?;
                receiver = ctx.type_name(st, &crate::rewrite::import_rewrite::DefaultContext);
            }
            Some(receiver)
        };
        for id in &self.implicit_receivers {
            let node = self.ast.node(*id);
            match node.kind() {
                NodeKind::MethodInvocation => {
                    let modifiers = node.child("name").and_then(|n| n.binding()).map(|b| b.modifiers()).unwrap_or(0);
                    if let Some(r) = get_receiver(modifiers, context) {
                        edits.push(Edit { start: node.start(), end: node.start(), text: format!("{r}.") });
                    }
                }
                NodeKind::ClassInstanceCreation => {
                    let modifiers = node.method_binding().map(|b| b.modifiers()).unwrap_or(0);
                    if let Some(r) = get_receiver(modifiers, context) {
                        edits.push(Edit { start: node.start(), end: node.start(), text: format!("{r}.") });
                    }
                }
                NodeKind::ThisExpression => edits.push(Edit { start: node.start(), end: node.end(), text: receiver.clone() }),
                NodeKind::SimpleName => {
                    if let Some(vb) = node.binding().filter(|b| b.is_variable() && b.is_field()) {
                        if let Some(r) = get_receiver(vb.modifiers(), context) {
                            let enum_label = vb.is_enum_constant() && node.location_is("expressions");
                            if !enum_label {
                                edits.push(Edit { start: node.start(), end: node.end(), text: format!("{r}.{}", node.identifier()) });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn update_type_references(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        for id in &self.types_to_import {
            let element = self.ast.node(*id);
            let Some(binding) = element.binding().filter(|b| b.is_type()) else { continue };
            if binding.is_local() {
                continue;
            }
            let mut binding = binding;
            if binding.is_parameterized_type() {
                binding = binding.type_declaration().unwrap_or(binding);
            }
            // A type of the target unit itself needs no import.
            let components: Vec<&str> = binding.qualified_name().split('.').collect();
            let own_type = context.target_type_names().iter().any(|t| t.split(['.', '$']).collect::<Vec<_>>() == components);
            if own_type {
                return;
            }
            let s = context.imports.borrow_mut().add_import_binding(binding, &crate::rewrite::import_rewrite::DefaultContext);
            if element.source_text() != s {
                edits.push(Edit { start: element.start(), end: element.end(), text: s });
            }
        }
    }

    fn update_static_references(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        for id in &self.statics_to_import {
            let element = self.ast.node(*id);
            let Some(binding) = element.binding() else { continue };
            let Some(declaring) = binding.declaring_class() else { continue };
            let s = context.imports.borrow_mut().add_static_import(declaring.qualified_name(), binding.name(), binding.is_variable(), &crate::rewrite::import_rewrite::DefaultContext);
            if element.source_text() != s {
                edits.push(Edit { start: element.start(), end: element.end(), text: s });
            }
        }
    }

    fn update_type_variables(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        let Some(type_binding) = context.receiver_type() else { return };
        self.rewrite_references(&type_binding.type_arguments(), &self.type_parameter_references, edits);
    }

    fn update_method_type_variable(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        let Some(method) = context.invocation().and_then(|i| i.method_binding()) else { return };
        self.rewrite_references(&method.type_arguments(), &self.method_type_parameter_references, edits);
    }

    fn rewrite_references(&self, type_arguments: &[BindingRef<'_>], references: &[(String, NameData)], edits: &mut Vec<Edit>) {
        if type_arguments.is_empty() || type_arguments.len() != references.len() {
            return;
        }
        for (argument, (_, data)) in type_arguments.iter().zip(references) {
            let new_name = argument.name().to_owned();
            for reference in &data.references {
                let name = self.ast.node(*reference);
                edits.push(Edit { start: name.start(), end: name.end(), text: new_name.clone() });
            }
        }
    }

    /// `updateReturnStatements`: `return x;` becomes `yield x;` in a switch expression.
    fn update_return_statements(&self, context: &CallContext<'_>, edits: &mut Vec<Edit>) {
        if context.call_mode != NodeKind::YieldStatement {
            return;
        }
        let Some(body) = self.body() else { return };
        for n in body.descendants() {
            if n.is(NodeKind::ReturnStatement) {
                if let Some(exp) = n.child("expression") {
                    edits.push(Edit { start: n.start(), end: n.end(), text: format!("yield {};", exp.source_text()) });
                }
            }
        }
    }
}

/// `FlowInfo.getAccessMode(context, binding)`.
fn flow_access_mode(info: &flow::FlowRef, context: &FlowContext, local: crate::semantic_ast::BindingId) -> i32 {
    [flow::UNUSED, flow::READ, flow::READ_POTENTIAL, flow::WRITE, flow::WRITE_POTENTIAL, flow::UNKNOWN]
        .into_iter()
        .find(|mode| info.borrow().has_access_mode(context, local, *mode))
        .unwrap_or(flow::UNUSED)
}

/// `ASTNodes.findImplementedType(type, qualifiedName)`.
fn find_implemented_type(binding: BindingRef<'_>, qualified_name: &str) -> bool {
    let mut seen = HashSet::new();
    fn walk(b: BindingRef<'_>, name: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(b.key().to_owned()) {
            return false;
        }
        if b.qualified_name() == name {
            return true;
        }
        if let Some(s) = b.superclass() {
            if walk(s, name, seen) {
                return true;
            }
        }
        b.interfaces().into_iter().any(|i| walk(i, name, seen))
    }
    walk(binding, qualified_name, &mut seen)
}

/// `hasNLS(statement)`.
fn has_nls(statement: Node<'_>) -> bool {
    let text = statement.ast.substring(statement.extended_start(), statement.extended_start() + statement.extended_length());
    let mut rest = text.as_str();
    while let Some(i) = rest.find("//") {
        let tail = rest[i + 2..].trim_start_matches([' ', '\t', '\u{c}']);
        let tail = if rest[i + 2..].len() - tail.len() > 1 { None } else { Some(tail) };
        if let Some(tail) = tail {
            if let Some(after) = tail.strip_prefix("$NON-NLS-") {
                let digits = after.chars().take_while(char::is_ascii_digit).count();
                if digits > 0 && after[digits..].starts_with('$') {
                    return true;
                }
            }
        }
        rest = &rest[i + 2..];
    }
    false
}

// ─── Analyzers ────────────────────────────────────────────────────────────────

struct ReturnAnalyzer {
    must_eval: bool,
    needs_local: bool,
    expressions: Vec<NodeId>,
}

impl<'a> Visitor<'a> for ReturnAnalyzer {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        !n.is(NodeKind::Javadoc)
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        if n.is(NodeKind::ReturnStatement) {
            if let Some(expression) = n.child("expression") {
                if !is_literal(expression) && !expression.kind().is_name() {
                    self.must_eval = true;
                }
                if matches!(expression.kind(), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation | NodeKind::ConstructorInvocation | NodeKind::ClassInstanceCreation) {
                    self.needs_local = false;
                }
                self.expressions.push(expression.id);
            }
            return false;
        }
        true
    }
}

/// `ASTNodes.isLiteral(expression)`.
pub fn is_literal(e: Node<'_>) -> bool {
    matches!(
        e.kind(),
        NodeKind::BooleanLiteral | NodeKind::CharacterLiteral | NodeKind::NullLiteral | NodeKind::NumberLiteral | NodeKind::StringLiteral | NodeKind::TypeLiteral | NodeKind::TextBlock
    )
}

struct ActivationAnalyzer {
    status: Status,
    last_node: Option<NodeId>,
    binding: Option<String>,
    interrupted: bool,
}

impl<'a> Visitor<'a> for ActivationAnalyzer {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        !n.is(NodeKind::Javadoc)
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        match n.kind() {
            NodeKind::ReturnStatement => {
                if Some(n.id) != self.last_node {
                    self.interrupted = true;
                }
                true
            }
            NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::TypeDeclaration | NodeKind::AnonymousClassDeclaration | NodeKind::LambdaExpression => {
                // The method declaration itself is the root of the traversal.
                false
            }
            NodeKind::MethodInvocation => {
                let called = n.method_binding().map(|b| b.method_declaration().unwrap_or(b).key().to_owned());
                if self.binding.is_some() && called == self.binding && !self.status.has_fatal_error() {
                    self.status.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_recursive_call"));
                    return false;
                }
                true
            }
            NodeKind::SimpleName => {
                if n.binding().is_none() && !self.status.has_fatal_error() && !is_label(n) {
                    self.status.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_declaration_has_errors"));
                    return false;
                }
                true
            }
            NodeKind::ThisExpression => {
                if n.child("qualifier").is_some() {
                    self.status.add_fatal(msg("InlineMethodRefactoring_SourceAnalyzer_qualified_this_expressions"));
                    return false;
                }
                true
            }
            _ => true,
        }
    }
}

/// `ASTNodes.isLabel(name)` (as upstream has it).
fn is_label(name: Node<'_>) -> bool {
    match name.parent() {
        Some(p) => p.is(NodeKind::LabeledStatement) || (p.is(NodeKind::BreakStatement) && name.location_is("label")) || !p.is(NodeKind::ContinueStatement),
        None => false,
    }
}

#[derive(Default)]
struct AccessAnalyzer {
    accesses_private: bool,
    accesses_protected: bool,
    accesses_package_private: bool,
}

impl AccessAnalyzer {
    fn check_binding_access(&mut self, binding: Option<BindingRef<'_>>) {
        let Some(binding) = binding else { return };
        let modifiers = binding.modifiers();
        let is_public = modifiers & modifier::PUBLIC != 0;
        let is_private = modifiers & modifier::PRIVATE != 0;
        let is_protected = modifiers & modifier::PROTECTED != 0;
        if !is_public {
            if binding.is_variable() {
                let declaring = binding.declaring_class();
                if !binding.is_field() || declaring.is_none_or(|c| c.is_local()) {
                    return;
                }
            } else if binding.is_method() {
                if binding.declaring_class().is_none_or(|c| c.is_local()) {
                    return;
                }
            } else {
                return;
            }
        }
        self.accesses_private |= is_private;
        self.accesses_protected |= is_protected;
        self.accesses_package_private |= !is_public && !is_private && !is_protected;
    }
}

impl<'a> Visitor<'a> for AccessAnalyzer {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        !n.is(NodeKind::Javadoc)
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        match n.kind() {
            NodeKind::SimpleName => self.check_binding_access(n.binding()),
            _ => {}
        }
        true
    }
}

struct UpdateCollector<'s> {
    type_counter: i32,
    statics: &'s HashSet<NodeId>,
    parameter_keys: &'s HashMap<String, usize>,
    parameters: &'s mut Vec<ParameterData>,
    names: Vec<(String, NameData)>,
    name_index: HashMap<String, usize>,
    implicit_receivers: Vec<NodeId>,
    has_super_method_invocation: bool,
    has_super_field_access: bool,
    type_parameters: &'s mut Vec<(String, NameData)>,
    method_type_parameters: &'s mut Vec<(String, NameData)>,
}

impl UpdateCollector<'_> {
    fn add_name_reference(&mut self, name: Node<'_>) {
        if let Some(b) = name.binding() {
            let key = b.key().to_owned();
            let data = NameData { name: name.identifier(), references: Vec::new() };
            match self.name_index.get(&key) {
                Some(i) => self.names[*i].1 = data,
                None => {
                    self.name_index.insert(key.clone(), self.names.len());
                    self.names.push((key, data));
                }
            }
        }
    }

    fn add_references_to_name(&mut self, node: Node<'_>) {
        let Some(binding) = node.binding() else { return };
        if let Some(i) = self.parameter_keys.get(binding.key()) {
            self.parameters[*i].references.push(node.id);
        }
        if let Some(i) = self.name_index.get(binding.key()) {
            self.names[*i].1.references.push(node.id);
        }
    }

    fn is_statically_imported(&self, name: Node<'_>) -> bool {
        self.statics.contains(&name.id)
    }

}

/// `ASTNodes.getTopMostName(name)`.
fn top_most_name(name: Node<'_>) -> Node<'_> {
    let mut result = name;
    while let Some(p) = result.parent().filter(|p| p.kind().is_name()) {
        result = p;
    }
    result
}

/// `ASTNodes.getLeftMostSimpleName(name)`.
fn left_most_simple_name(name: Node<'_>) -> Option<Node<'_>> {
    let mut n = name;
    while n.is(NodeKind::QualifiedName) {
        n = n.child("qualifier")?;
    }
    n.is(NodeKind::SimpleName).then_some(n)
}

impl<'a> Visitor<'a> for UpdateCollector<'_> {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        if n.is(NodeKind::Javadoc) {
            return false;
        }
        // visit(FieldAccess): only the expression and not the simple name
        if n.is(NodeKind::FieldAccess) {
            if let Some(e) = n.child("expression") {
                accept(e, self);
            }
            if let Some(name) = n.child("name") {
                self.add_references_to_name(name);
            }
            return false;
        }
        true
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        match n.kind() {
            NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration => {
                if self.type_counter == 0 {
                    if let Some(name) = n.child("name") {
                        self.add_name_reference(name);
                    }
                }
                self.type_counter += 1;
                true
            }
            NodeKind::AnonymousClassDeclaration => {
                self.type_counter += 1;
                true
            }
            NodeKind::MethodDeclaration => {
                if n.flag("constructor") {
                    if let Some(decl) = n.ancestors().find(|a| a.kind().is_abstract_type_declaration()) {
                        if let (Some(tn), Some(name)) = (decl.child("name").and_then(|x| x.binding()), n.child("name")) {
                            if let Some(i) = self.name_index.get(tn.key()) {
                                self.names[*i].1.references.push(name.id);
                            }
                        }
                    }
                }
                true
            }
            NodeKind::MethodInvocation => {
                if self.type_counter == 0 && n.child("expression").is_none() && n.child("name").is_some_and(|name| !self.is_statically_imported(name)) {
                    self.implicit_receivers.push(n.id);
                }
                true
            }
            NodeKind::SuperMethodInvocation | NodeKind::SuperConstructorInvocation => {
                if self.type_counter == 0 {
                    self.has_super_method_invocation = true;
                }
                true
            }
            NodeKind::SuperFieldAccess => {
                if self.type_counter == 0 {
                    self.has_super_field_access = true;
                }
                true
            }
            NodeKind::ClassInstanceCreation => {
                if self.type_counter == 0 && n.child("expression").is_none() && n.type_binding().is_some_and(|t| t.is_local() && !t.is_anonymous()) {
                    self.implicit_receivers.push(n.id);
                }
                true
            }
            NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationFragment => {
                if self.type_counter == 0 {
                    if let Some(name) = n.child("name") {
                        self.add_name_reference(name);
                    }
                }
                true
            }
            NodeKind::SimpleName => {
                self.add_references_to_name(n);
                if let Some(binding) = n.binding() {
                    if binding.is_type() {
                        if binding.is_type_variable() {
                            let key = binding.key().to_owned();
                            if let Some((_, data)) = self.type_parameters.iter_mut().find(|(k, _)| *k == key) {
                                data.references.push(n.id);
                            } else if let Some((_, data)) = self.method_type_parameters.iter_mut().find(|(k, _)| *k == key) {
                                data.references.push(n.id);
                            }
                        }
                    } else if binding.is_variable() && binding.is_field() && !self.is_statically_imported(n) {
                        let top = top_most_name(n);
                        if n.id == top.id || left_most_simple_name(top).is_some_and(|l| l.id == n.id) {
                            let declaration_name = matches!(n.location(), Some("name")) && n.parent().is_some_and(|p| matches!(p.kind(), NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationFragment));
                            if !declaration_name {
                                self.implicit_receivers.push(n.id);
                            }
                        }
                    }
                }
                true
            }
            NodeKind::ThisExpression => {
                if self.type_counter == 0 {
                    self.implicit_receivers.push(n.id);
                }
                if let Some(q) = n.child("qualifier") {
                    if q.binding().is_some_and(|b| b.is_type()) {
                        self.implicit_receivers.push(n.id);
                    }
                }
                true
            }
            _ => true,
        }
    }

    fn end_visit(&mut self, n: Node<'a>) {
        match n.kind() {
            NodeKind::TypeDeclaration | NodeKind::EnumDeclaration | NodeKind::AnnotationTypeDeclaration | NodeKind::AnonymousClassDeclaration => {
                self.type_counter -= 1;
            }
            _ => {}
        }
    }
}
