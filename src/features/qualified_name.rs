//! `java.getFullyQualifiedName` (`FullyQualifiedNameCommand`).

use tower_lsp::lsp_types::{Position, Url};

use crate::analysis::dispatcher::Dispatcher;
use crate::semantic_ast::{finder::NodeFinder, BindingRef, Node, NodeKind};

/// The qualified name of the element at a position: a type, method, field, package or local
/// variable.
pub async fn at(dispatcher: &Dispatcher, uri: &Url, position: Position) -> Option<String> {
    let ast = crate::semantic_ast::fetch(dispatcher, uri).await.ok()?;
    let node = NodeFinder::perform(ast.root(), ast.offset_of(position)?, 0)?;
    // `codeSelect` selects names only.
    let name = node.kind().is_name().then_some(node)?;
    if name.parent().is_some_and(|p| p.is(NodeKind::PackageDeclaration)) || in_package_name(name) {
        // (`package a.b;` is one element, whichever segment is selected.)
        let declaration = name.ancestors().find(|a| a.is(NodeKind::PackageDeclaration))?;
        return declaration.child("name").map(|n| n.source_text());
    }
    name_of(name.binding()?)
}

fn in_package_name(name: Node<'_>) -> bool {
    name.ancestors().any(|a| a.is(NodeKind::PackageDeclaration)) && !name.ancestors().any(|a| a.kind().is_annotation())
}

fn name_of(binding: BindingRef<'_>) -> Option<String> {
    let type_name = |t: BindingRef<'_>| {
        let t = t.type_declaration().unwrap_or(t);
        t.binary_name().unwrap_or(t.qualified_name()).to_owned()
    };
    if binding.is_type() {
        return (!binding.is_primitive() && !binding.is_type_variable()).then(|| type_name(binding));
    }
    let member = |b: BindingRef<'_>| match b.declaring_class() {
        Some(declaring) if b.is_constructor() => format!("{}.{}", type_name(declaring), declaring.name()),
        Some(declaring) => format!("{}.{}", type_name(declaring), b.name()),
        None => b.name().to_owned(),
    };
    if binding.is_method() || binding.is_field() {
        return Some(member(binding));
    }
    if binding.is_variable() {
        let parent = binding.declaring_method().map(member);
        return Some(parent.map_or_else(|| binding.name().to_owned(), |p| format!("{p}.{}", binding.name())));
    }
    Some(binding.qualified_name().to_owned())
}
