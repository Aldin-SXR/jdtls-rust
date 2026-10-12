//! Binary type implementations: Rust owns the transitive subtype search over
//! raw class-file headers, matching ImplementationCollector's type hierarchy.

use super::{class_file_uri, workspace};
use crate::analysis::dispatcher::Dispatcher;
use crate::classfile::ClassFileDesc;
use crate::features::semantic::{Elem, HierarchyEntry, Semantic};
use crate::index::type_index::{self, TypeOrigin};
use crate::project::{DEFAULT_PROJECT_NAME, INCLUDE_RUNNING_VM};
use std::collections::{HashMap, HashSet};
use tower_lsp::lsp_types::{Location, Position, Range, Url};

pub(super) async fn append(
    d: &Dispatcher,
    uri: &Url,
    pos: Position,
    locations: &mut Vec<Location>,
) {
    let semantic = Semantic::new(d).await;
    let Some((selected, project)) = semantic.select(uri, pos).await else {
        return;
    };
    let Some(target) = selected.select.first().filter(|e| e.is_type()) else {
        return;
    };
    let Some(fqn) = target.fqn.as_deref() else {
        return;
    };
    let mut archives = Vec::new();
    let mut include_jdk = false;
    for context in semantic
        .contexts()
        .iter()
        .filter(|c| c.project.is_some() || project.is_none())
    {
        for archive in &context.ctx.classpath {
            if !archives.contains(archive) {
                archives.push(archive.clone());
            }
        }
        include_jdk |= context
            .ctx
            .options
            .get(INCLUDE_RUNNING_VM)
            .is_none_or(|v| v != "false");
    }
    let Some(listing) = semantic.list_types(&archives, include_jdk).await else { return };
    type_index::store_listing(&listing);
    let mut types = type_index::hierarchy_listing(&listing);
    // The Java project's unnamed module observes the default system-module
    // roots and their required modules, rather than every installed module.
    for context in semantic.contexts() {
        let Some(image) = context.ctx.classpath.iter().find(|path| path.ends_with("/jrt-fs.jar")) else { continue };
        if let Some(facts) = super::module_descriptors(d, &context.ctx, uri.as_str(), image).await {
            let modules = crate::project::runtime::default_system_modules(&facts, &context.ctx.source_level);
            types.retain(|ty| match &ty.origin {
                TypeOrigin::Binary { archive, module: Some(module), .. } if archive == image => modules.contains(module),
                _ => true,
            });
        }
    }
    let name = |t: &type_index::TypeEntry| {
        let mut chain = t.enclosing.clone();
        chain.push(t.name.clone());
        if t.package.is_empty() {
            chain.join("$")
        } else {
            format!("{}.{}", t.package, chain.join("$"))
        }
    };
    // Keep the first root's definition when the build path shadows a type.
    let mut graph = HashMap::new();
    for t in &types {
        graph.entry(name(t)).or_insert(&t.super_types);
    }
    // Children by parent: a search from `java.lang.Object` walks every type once.
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (child, parents) in &graph {
        for parent in parents.iter() {
            children.entry(parent.as_str()).or_default().push(child.as_str());
        }
    }
    let mut subtypes: HashSet<String> = HashSet::new();
    let mut frontier = vec![fqn.to_owned()];
    while let Some(parent) = frontier.pop() {
        for child in children.get(parent.as_str()).into_iter().flatten() {
            if *child != fqn && subtypes.insert((*child).to_owned()) {
                frontier.push((*child).to_owned());
            }
        }
    }
    let ws = workspace(d);
    let project = project.as_deref().unwrap_or(DEFAULT_PROJECT_NAME);
    let mut emitted = HashSet::new();
    let mut candidates = Vec::new();
    let mut fallback_uris = Vec::new();
    for t in types {
        let fqn = name(&t);
        if !subtypes.contains(&fqn) || !emitted.insert(fqn.clone()) {
            continue;
        }
        let TypeOrigin::Binary {
            archive,
            module,
            class_file,
            source_file_name,
        } = t.origin
        else {
            continue;
        };
        let desc = ClassFileDesc {
            root: archive.clone(),
            module: module.clone(),
            package_name: t.package.clone(),
            class_file_name: class_file.clone(),
            source_file_name,
        };
        let Ok(uri) = Url::parse(&class_file_uri(&ws, project, &desc)) else {
            continue;
        };
        fallback_uris.push(uri);
        candidates.push(HierarchyEntry { ty: Elem {
            key: format!("L{};", fqn.replace('.', "/")), fqn: Some(fqn), kind: "type".into(),
            name: t.name, package_name: Some(t.package), archive: Some(archive), module,
            anonymous: t.anonymous, local: t.local,
            class_file: Some(class_file), ..Elem::default()
        }, method: None });
    }
    semantic.complete_binary_types(&mut candidates).await;
    for (candidate, fallback) in candidates.into_iter().zip(fallback_uris) {
        let e = candidate.ty;
        // An attached source without this declaration has no name location.
        if e.uri.is_some() && e.name_range.is_none() { continue; }
        let uri = e.uri.and_then(|uri| Url::parse(&uri).ok()).unwrap_or(fallback);
        let location = Location { uri, range: e.name_range.map(|range| range.to_lsp()).unwrap_or_default() };
        if !locations.contains(&location) {
            locations.push(location);
        }
    }
}
