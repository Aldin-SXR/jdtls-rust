//! Port of `MoveCuUpdateCreator`: the import and reference updates of moving compilation units
//! to another package (`JavaMoveProcessor` of `moveResource`). The package declarations of the
//! moved units are updated by the caller.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use tower_lsp::lsp_types::Url;

use crate::correction::edit::Env;
use crate::correction::CuChange;
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite};
use crate::rewrite::text_edit::{EditKind, EditTree};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::{Ast, Node, NodeKind};

fn package_of(ast: &Ast) -> String {
    ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default()
}

/// The accumulated updates of one referencing unit.
struct UnitUpdate {
    ast: Arc<Ast>,
    imports: ImportRewrite,
    edits: Vec<(usize, usize, String)>,
}

/// The top-level type declarations of a unit.
fn top_level_types(ast: &Ast) -> Vec<Node<'_>> {
    ast.root().list("types")
}

/// `createStringForNewImport(movedUnit, importDecl)`.
fn new_import_name(old: &str, old_package: &str, destination: &str) -> String {
    let mut result = String::from(destination);
    if old_package.is_empty() {
        result.push('.');
        result.push_str(old);
    } else if result.is_empty() {
        result.push_str(old.get(old_package.len() + 1..).unwrap_or(old));
    } else {
        result.push_str(old.get(old_package.len()..).unwrap_or(""));
    }
    result
}

/// The updates (`MoveCuUpdateCreator.createChangeManager`) as unit changes, ordered by unit, and
/// whether class files refer to the moved types.
pub async fn reference_updates(env: &Env<'_>, moved: &[Arc<Ast>], destination: &str, destination_dir: &Path) -> (Vec<CuChange>, bool) {
    let mut binary = false;
    let mut updates: BTreeMap<String, UnitUpdate> = BTreeMap::new();
    let options_of = |uri: String| async move { env.options(&uri).await };
    let new_package = if destination.is_empty() { String::new() } else { format!("{destination}.") };
    // The top-level types of the moved units.
    let moved_types: HashSet<String> = moved.iter().flat_map(|a| top_level_types(a).into_iter().filter_map(|t| t.binding().map(|b| b.qualified_name().to_owned()))).collect();
    // The top-level types of the destination package.
    let mut destination_types: Vec<String> = Vec::new();
    if let Some(first) = moved.first() {
        if let Ok(url) = Url::parse(&first.uri) {
            let ctx = env.dispatcher.context_for(Some(&url)).await;
            for uri in ctx.files.keys() {
                let Some(path) = Url::parse(uri).ok().and_then(|u| crate::project::uri_to_path(&u)) else { continue };
                if path.parent() != Some(destination_dir) {
                    continue;
                }
                let Ok(url) = Url::parse(uri) else { continue };
                if let Ok(ast) = crate::semantic_ast::fetch(env.dispatcher, &url).await {
                    destination_types.extend(top_level_types(&ast).into_iter().filter_map(|t| t.binding().map(|b| b.qualified_name().to_owned())));
                }
            }
        }
    }

    for m in moved {
        let old_package = package_of(m);
        if old_package == destination {
            continue;
        }
        // addImportToSourcePackageTypes / removeImportsToDestinationPackageTypes
        {
            let options = options_of(m.uri.clone()).await;
            let update = updates.entry(m.uri.clone()).or_insert_with(|| UnitUpdate { ast: m.clone(), imports: ImportRewrite::create_for_corrections(m.clone(), &options), edits: Vec::new() });
            update.imports.filter_implicit_imports = false;
            let mut seen: HashSet<String> = HashSet::new();
            for n in m.all_nodes() {
                if !n.is(NodeKind::SimpleName) {
                    continue;
                }
                let Some(b) = n.binding().filter(|b| b.is_type() && !b.is_type_variable() && !b.is_array() && !b.is_primitive() && !b.is_local() && !b.is_anonymous()) else { continue };
                let b = b.type_declaration().unwrap_or(b);
                if b.package_name().unwrap_or("") != old_package {
                    continue;
                }
                let qualified = b.qualified_name().to_owned();
                let mut outer = b;
                while let Some(o) = outer.declaring_class() {
                    outer = o;
                }
                if moved_types.contains(outer.qualified_name()) {
                    continue;
                }
                if seen.insert(qualified.clone()) {
                    update.imports.add_import(&qualified, &DefaultContext);
                }
            }
            for t in &destination_types {
                update.imports.remove_import(t);
            }
            update.imports.remove_import(&format!("{destination}.*"));
        }
        // addReferenceUpdates
        for t in top_level_types(m) {
            let Some(name) = t.child("name") else { continue };
            let Ok(url) = Url::parse(&m.uri) else { continue };
            let Some(locations) = crate::features::navigation::references(env.dispatcher, &url, m.position(name.start()), false).await else { continue };
            if let Some(declared) = t.binding().filter(|_| !binary) {
                binary = super::move_handler::has_binary_references(env, &url, declared).await;
            }
            let type_name = name.identifier();
            let mut handled_imports: HashSet<(String, usize)> = HashSet::new();
            for location in locations {
                let uri = location.uri.to_string();
                let ast = if uri == m.uri {
                    m.clone()
                } else if let Some(u) = updates.get(&uri) {
                    u.ast.clone()
                } else if let Some(other) = moved.iter().find(|a| a.uri == uri) {
                    other.clone()
                } else {
                    match crate::semantic_ast::fetch(env.dispatcher, &location.uri).await {
                        Ok(a) => a,
                        Err(_) => continue,
                    }
                };
                let (Some(start), Some(end)) = (ast.offset_of(location.range.start), ast.offset_of(location.range.end)) else { continue };
                let Some(mut node) = NodeFinder::new(ast.root(), start, end.saturating_sub(start)).covering else { continue };
                // the search match may cover the qualified name: use its simple name
                while node.is(NodeKind::QualifiedName) && node.parent().is_none_or(|p| !p.is(NodeKind::ImportDeclaration)) {
                    match node.child("name") {
                        Some(n) => node = n,
                        None => break,
                    }
                }
                if !updates.contains_key(&uri) {
                    let options = options_of(uri.clone()).await;
                    updates.insert(uri.clone(), UnitUpdate { ast: ast.clone(), imports: ImportRewrite::create_for_corrections(ast.clone(), &options), edits: Vec::new() });
                }
                let simple_references_need_import = {
                    let is_moved = moved.iter().any(|a| a.uri == uri);
                    if is_moved {
                        false
                    } else {
                        ast.root().list("imports").iter().any(|i| i.flag("onDemand") && !i.flag("static") && i.child("name").is_some_and(|n| n.identifier() == old_package))
                            || package_of(&ast) == old_package
                    }
                };
                let update = updates.get_mut(&uri).expect("inserted");
                if let Some(import) = node.ancestors().chain(std::iter::once(node)).find(|a| a.is(NodeKind::ImportDeclaration)) {
                    if !handled_imports.insert((uri.clone(), import.id.0 as usize)) {
                        continue;
                    }
                    let mut old = import.child("name").map(|n| n.identifier()).unwrap_or_default();
                    if import.flag("onDemand") {
                        old.push_str(".*");
                    }
                    let new = new_import_name(&old, &old_package, destination);
                    if import.flag("static") {
                        update.imports.remove_static_import(&old);
                        if let Some(index) = new.rfind('.').filter(|i| *i > 0 && *i < new.len() - 1) {
                            update.imports.add_static_import(&new[..index], &new[index + 1..], true, &DefaultContext);
                        }
                    } else {
                        update.imports.remove_import(&old);
                        update.imports.add_import(&new, &DefaultContext);
                    }
                    continue;
                }
                // a qualified reference: the qualifier is replaced by the new package
                let qualified = node.parent().filter(|p| p.is(NodeKind::QualifiedName) && p.child("name").is_some_and(|n| n.id == node.id) && !old_package.is_empty());
                if let Some(qualified) = qualified {
                    update.edits.push((qualified.start(), node.start() - qualified.start(), new_package.clone()));
                } else if simple_references_need_import {
                    let new = if destination.is_empty() { type_name.clone() } else { format!("{destination}.{type_name}") };
                    update.imports.add_import(&new, &DefaultContext);
                }
            }
        }
    }

    let mut changes = Vec::new();
    for (_, update) in updates {
        let mut edits = EditTree::new();
        let mut any = false;
        let mut sorted = update.edits.clone();
        sorted.sort();
        sorted.dedup();
        for (offset, length, text) in sorted {
            let index = edits.new_edit(offset as i32, length as i32, EditKind::Replace(text));
            if edits.add_child(EditTree::ROOT, index).is_ok() {
                any = true;
            }
        }
        let has_imports = update.imports.has_recorded_changes();
        if !any && !has_imports {
            continue;
        }
        changes.push(CuChange { ast: update.ast.clone(), rewrite: None, imports: has_imports.then_some(update.imports), edits: any.then_some(edits) });
    }
    (changes, binary)
}
