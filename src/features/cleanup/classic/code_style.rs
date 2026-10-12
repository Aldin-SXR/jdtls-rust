//! `CodeStyleFixCore.createCleanUp(..)` restricted to the `CodeStyleVisitor`
//! (add `this.` to unqualified instance members, add the declaring class to
//! unqualified static members).

use super::Fix;
use crate::correction::type_mismatch::bindings::is_super_type;
use crate::refactoring::scope::binding_of_parent_type;
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The flags of `CodeStyleFixCore.createCleanUp` the visitor looks at.
#[derive(Default, Clone, Copy)]
pub(super) struct Flags {
    /// `addThisQualifier` (`fFindUnqualifiedAccesses`)
    pub add_this: bool,
    /// `qualifyStaticFieldAccess` (`fFindUnqualifiedStaticAccesses`)
    pub qualify_static_field: bool,
    /// `qualifyMethodAccess` (`fFindUnqualifiedMethodAccesses`)
    pub qualify_method: bool,
    /// `qualifyStaticMethodAccess` (`fFindUnqualifiedStaticMethodAccesses`)
    pub qualify_static_method: bool,
}

/// `AddThisQualifierOperation` / `AddStaticQualifierOperation`.
enum Operation {
    /// `this.name` / `Qualifier.this.name`
    AddThis { qualifier: Option<String>, name: NodeId },
    /// `DeclaringClass.name`
    AddStatic { declaring_class: String, name: NodeId },
}

impl Operation {
    fn name(&self) -> NodeId {
        match self {
            Operation::AddThis { name, .. } | Operation::AddStatic { name, .. } => *name,
        }
    }
}

struct Visitor<'a> {
    ast: &'a Arc<Ast>,
    options: &'a BTreeMap<String, String>,
    flags: Flags,
    /// `fImportRewrite` of the visitor (`StubUtility.createImportRewrite(unit, true)`).
    imports: Option<ImportRewrite>,
    result: Vec<Operation>,
}

pub(super) fn create_clean_up(ast: &Arc<Ast>, options: &BTreeMap<String, String>, flags: Flags) -> Option<Fix> {
    let mut visitor = Visitor { ast, options, flags, imports: None, result: Vec::new() };
    visitor.visit(ast.root());
    // Adding an operation twice for the same name is a no-op in the rewrite
    // (the second replacement wins), so keep the first.
    let mut seen: Vec<NodeId> = Vec::new();
    visitor.result.retain(|operation| {
        let name = operation.name();
        if seen.contains(&name) {
            false
        } else {
            seen.push(name);
            true
        }
    });
    if visitor.result.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    let mut imports = ImportRewrite::create_for_corrections(ast.clone(), options);
    for operation in &visitor.result {
        match operation {
            Operation::AddThis { qualifier, name } => {
                let this = rewrite.new_this_expression();
                if let Some(qualifier) = qualifier {
                    let qualifier = rewrite.new_name(qualifier);
                    rewrite.put_child(this, "qualifier", qualifier);
                }
                let moved = rewrite.create_move_target(*name);
                let access = rewrite.new_field_access(this, moved);
                rewrite.replace(RNode::Orig(*name), Some(access));
            }
            Operation::AddStatic { declaring_class, name } => {
                let name_node = ast.node(*name);
                let Some(declaring) = ast.binding_by_key(declaring_class) else { continue };
                // `importType(fDeclaringClass, fName, imports, cu, TypeLocation.OTHER)`
                let context = crate::refactoring::extract_temp::import_context(ast, name_node, options);
                let imported_type = imports.add_import_type_string(declaring, &context, TypeLocation::Other);
                let imported = !imported_type.split('<').next().unwrap_or("").contains('.');
                let qualifier = rewrite.new_name(&if imported { declaring.name().to_owned() } else { fully_qualified_name(declaring) });
                let moved = rewrite.create_move_target(*name);
                let qualified = rewrite.new_node(NodeKind::QualifiedName);
                rewrite.put_child(qualified, "qualifier", qualifier);
                rewrite.put_child(qualified, "name", moved);
                rewrite.replace(RNode::Orig(*name), Some(qualified));
            }
        }
    }
    Some(Fix { rewrite, imports: Some(imports) })
}

/// `IType.getFullyQualifiedName()`: `$` separates enclosing types.
fn fully_qualified_name(binding: BindingRef<'_>) -> String {
    let declaration = binding.type_declaration().unwrap_or(binding);
    match declaration.declaring_class().filter(|_| declaration.is_member()) {
        Some(outer) => format!("{}${}", fully_qualified_name(outer), declaration.name()),
        None => declaration.qualified_name().to_owned(),
    }
}

impl Visitor<'_> {
    fn visit(&mut self, node: Node<'_>) {
        let flags = self.flags;
        match node.kind() {
            NodeKind::Javadoc => {}
            NodeKind::QualifiedName => {
                if flags.add_this || flags.qualify_static_field {
                    let mut simple = node;
                    while simple.is(NodeKind::QualifiedName) {
                        match simple.child("qualifier") {
                            Some(qualifier) => simple = qualifier,
                            None => return,
                        }
                    }
                    if simple.is(NodeKind::SimpleName) {
                        self.handle_simple_name(simple);
                    }
                }
            }
            NodeKind::SimpleName => {
                if flags.add_this || flags.qualify_static_field {
                    self.handle_simple_name(node);
                }
            }
            NodeKind::MethodInvocation => {
                if (flags.qualify_method || flags.qualify_static_method) && node.child("expression").is_none() {
                    if let Some(name) = node.child("name") {
                        if let Some(binding) = name.binding().filter(|b| b.is_method()) {
                            self.handle_method(name, binding);
                        }
                    }
                }
                self.visit_children(node);
            }
            _ => self.visit_children(node),
        }
    }

    fn visit_children(&mut self, node: Node<'_>) {
        for child in node.children() {
            self.visit(child);
        }
    }

    fn handle_simple_name(&mut self, mut node: Node<'_>) {
        let Some(parent) = node.parent() else { return };
        if parent.is(NodeKind::FieldAccess) {
            let mut first = parent;
            while first.is(NodeKind::FieldAccess) {
                match first.child("expression") {
                    Some(expression) => first = expression,
                    None => return,
                }
            }
            if !first.is(NodeKind::SimpleName) {
                return;
            }
            node = first;
        } else if parent.is(NodeKind::SuperFieldAccess) {
            return;
        }
        if let Some(parent) = node.parent() {
            let location = node.location();
            if parent.is(NodeKind::VariableDeclarationFragment) && location == Some("name") {
                return;
            }
            if parent.is(NodeKind::SwitchCase) && matches!(location, Some("expression" | "expressions")) {
                return;
            }
        }
        let Some(binding) = node.binding().filter(|b| b.is_variable()) else { return };
        self.handle_variable(node, binding);
    }

    fn handle_variable(&mut self, node: Node<'_>, binding: BindingRef<'_>) {
        if !binding.is_field() || binding.is_enum_constant() {
            return;
        }
        let Some(declaring_class) = binding.declaring_class() else { return };
        if binding.modifiers() & modifier::STATIC != 0 {
            if self.flags.qualify_static_field {
                // Do not qualify assignments to static final fields in static initializers.
                let initializer = node.ancestors().find(|a| a.is(NodeKind::Initializer));
                if initializer.is_some_and(|i| i.modifiers() & modifier::STATIC != 0)
                    && binding.modifiers() & modifier::FINAL != 0
                    && node.location() == Some("leftHandSide")
                    && node.parent().is_some_and(|p| p.is(NodeKind::Assignment))
                {
                    return;
                }
                // Do not qualify static fields if defined inside an anonymous class.
                if declaring_class.is_anonymous() {
                    return;
                }
                self.result.push(Operation::AddStatic { declaring_class: declaring_class.key().to_owned(), name: node.id });
            }
        } else if self.flags.add_this {
            let Some(qualifier) = self.this_expression_qualifier(declaring_class, node) else { return };
            self.result.push(Operation::AddThis { qualifier: (!qualifier.is_empty()).then_some(qualifier), name: node.id });
        }
    }

    fn handle_method(&mut self, node: Node<'_>, binding: BindingRef<'_>) {
        let Some(declaring_class) = binding.declaring_class() else { return };
        if binding.modifiers() & modifier::STATIC != 0 {
            if self.flags.qualify_static_method {
                // Do not qualify static methods if defined inside an anonymous class.
                if declaring_class.is_anonymous() {
                    return;
                }
                self.result.push(Operation::AddStatic { declaring_class: declaring_class.key().to_owned(), name: node.id });
            }
        } else if self.flags.qualify_method {
            let Some(qualifier) = self.this_expression_qualifier(declaring_class, node) else { return };
            self.result.push(Operation::AddThis { qualifier: (!qualifier.is_empty()).then_some(qualifier), name: node.id });
        }
    }

    /// `CodeStyleFixCore.getThisExpressionQualifier`: `None` when no
    /// qualification is possible, the empty string for a plain `this`.
    fn this_expression_qualifier(&mut self, declaring_class: BindingRef<'_>, name: Node<'_>) -> Option<String> {
        let parent_type = binding_of_parent_type(name);
        let find = |declaring: BindingRef<'_>| {
            let mut current = parent_type;
            while let Some(candidate) = current {
                if is_super_type(declaring, candidate, true) {
                    break;
                }
                current = candidate.declaring_class();
            }
            current
        };
        let mut current = find(declaring_class);
        if current.is_none() {
            let declaration = declaring_class.type_declaration().unwrap_or(declaring_class);
            current = find(declaration);
        }
        if current != parent_type {
            let current = current?;
            if current.is_anonymous() {
                // If we access a field of a super class of an anonymous class then we can
                // only qualify with `this` but not with `outer.this`.
                return None;
            }
            let options = self.options;
            let ast = self.ast;
            let imports = self.imports.get_or_insert_with(|| ImportRewrite::create_for_corrections(ast.clone(), options));
            Some(imports.add_import_binding(current, &DefaultContext))
        } else {
            Some(String::new())
        }
    }
}
