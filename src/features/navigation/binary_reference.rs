//! MatchLocator's binary method handle lookup over raw compiler and class-file facts.

use crate::analysis::semantic::protocol::{RawLocation, RawSyntaxAncestor};
use crate::classfile::ClassFileDesc;
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn resolve_members(locations: &mut Vec<RawLocation>, units: &HashMap<String, Value>) {
    let mut default_constructors = Vec::new();
    locations.retain_mut(|location| {
        let Some(desc) = &mut location.class_file else { return true };
        let identity = location.binary_source_identity.clone().unwrap_or_else(|| format!("{}|{}|{}|{}", desc.root,
            desc.module.as_deref().unwrap_or("null"), desc.package_name, desc.source_file_name.as_deref().unwrap_or("null")));
        let Some(unit) = units.get(&identity) else { return true };
        if location.javadoc && location.syntax_ancestors.iter().any(|node| node.header_end == Some(0)) {
            // Enum constants have no declaration header in the search AST;
            // their initializer traversal starts after the Javadoc.
            return false;
        }
        if location.compiler_node_end.is_some_and(|end| location.syntax_ancestors.iter().any(|node|
            node.header_end.is_some_and(|header_end| location.start_offset <= header_end && end > header_end))) {
            // Extra array dimensions after a field's name extend the compiler
            // type node past the header searched by MatchLocator.
            return false;
        }
        if !location.syntax_ancestors.iter().any(|node| node.binary_name.is_some()) {
            // Imports are reported against the original possible match.
            if let Some(first) = unit["candidates"].as_array().and_then(|items| items.first()) {
                if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(first["classFile"].clone()) {
                    *desc = class_file;
                }
            }
            return true;
        }
        // A binary method must have a handle before its local types are visited.
        for (index, _) in location.syntax_ancestors.iter().enumerate().filter(|(_, node)| node.kind == "MethodDeclaration") {
            if selected_method(unit, &location.syntax_ancestors, index).is_none() { return false };
        }
        if let Some(node) = location.syntax_ancestors.iter().find(|node| node.kind == "ClassInstanceCreation"
            && node.clinit_start.is_some_and(|start| start <= location.start_offset)
            && node.clinit_end.is_some_and(|end| location.compiler_node_end.unwrap_or(location.start_offset) <= end)) {
            // A synthetic anonymous-class initializer can cover its allocation
            // header. It consumes these matches before the enclosing field.
            let mut declaration = node.clone();
            declaration.name = Some("<clinit>".into());
            declaration.parameters.clear();
            let Some(found) = unit["candidates"].as_array().into_iter().flatten()
                .find(|facts| has_method(facts, &declaration)) else { return false };
            if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(found["classFile"].clone()) { *desc = class_file; }
            return true;
        }
        let local_type_in_member = location.syntax_ancestors.iter().enumerate().any(|(index, node)|
            node.binary_name.is_some() && node.compiler_bits & 256 != 0
                && location.syntax_ancestors[..index].iter().any(|parent|
                    matches!(parent.kind.as_str(), "MethodDeclaration" | "FieldDeclaration" | "Initializer")));
        if local_type_in_member {
            // reportMatching(TypeDeclaration, IMember) uses the possible
            // match's class file for a local declaration in a binary member.
            if let Some(first) = unit["candidates"].as_array().and_then(|items| items.first()) {
                if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(first["classFile"].clone()) {
                    *desc = class_file;
                }
            }
        }
        if location.default_constructor {
            // A compiler clinit exists even when its constant initializers
            // generate no bytecode. Its header match uses the same binary
            // method and similar-match lookup as other source members.
            if let Some(owner) = location.syntax_ancestors.iter().rposition(|node| node.binary_name.is_some()) {
                let declaration = &location.syntax_ancestors[owner];
                if declaration.clinit_start.zip(declaration.clinit_end)
                    .is_some_and(|(start, end)| start <= location.start_offset && location.start_offset <= end) {
                    let mut ancestors = location.syntax_ancestors[..=owner].to_vec();
                    ancestors.push(RawSyntaxAncestor {
                        kind: "MethodDeclaration".into(), name: Some("<clinit>".into()), start: declaration.start,
                        ..RawSyntaxAncestor::default()
                    });
                    if let Some(found) = selected_method(unit, &ancestors, ancestors.len() - 1) {
                        if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(found["classFile"].clone()) {
                            let mut duplicate = location.clone();
                            duplicate.class_file = Some(class_file);
                            duplicate.syntax_ancestors = ancestors;
                            default_constructors.push(duplicate);
                        }
                    }
                }
            }
            return true;
        }
        let Some(index) = location.syntax_ancestors.iter().rposition(|node| node.kind == "MethodDeclaration") else {
            if !local_type_in_member {
                if let Some(owner) = location.syntax_ancestors.iter().rev().find(|node| node.binary_name.is_some()) {
                    let name = format!("{}.class", owner.binary_name.as_deref().unwrap_or("").rsplit('.').next().unwrap_or(""));
                    let facts = if owner.anonymous {
                        unit["candidates"].as_array().and_then(|items| items.first())
                    } else { unit["types"].get(&name) };
                    if let Some(facts) = facts {
                        if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(facts["classFile"].clone()) {
                            *desc = class_file;
                        }
                    }
                }
            }
            return true;
        };
        if location.syntax_ancestors[index + 1..].iter().any(|node| node.binary_name.is_some()) {
            // The local declaration already chose its binary type above.
            return true;
        }
        let Some(found) = selected_method(unit, &location.syntax_ancestors, index) else { return false };
        if let Ok(class_file) = serde_json::from_value::<ClassFileDesc>(found["classFile"].clone()) {
            *desc = class_file;
        }
        true
    });
    locations.extend(default_constructors);
    for location in locations {
        let Some(identity) = location.binary_source_identity.as_deref() else { continue };
        let Some(unit) = units.get(identity) else { continue };
        let Some(desc) = &location.class_file else { continue };
        if desc.source_file_name.as_deref() == unit["sourceFileName"].as_str() {
            location.binary_range_unavailable = false;
        }
    }
}

/// MatchLocator.createHandle and its anonymous-type nest-ancestor fallback.
fn selected_method<'a>(unit: &'a Value, ancestors: &[RawSyntaxAncestor], index: usize) -> Option<&'a Value> {
    let declaration = &ancestors[index];
    let owner_index = ancestors[..index].iter().rposition(|node| node.binary_name.is_some())?;
    let owner = &ancestors[owner_index];
    let actual = format!("{}.class", owner.binary_name.as_deref()?.rsplit('.').next()?);
    let member = ancestors[..owner_index].iter().rev()
        .find(|node| matches!(node.kind.as_str(), "MethodDeclaration" | "FieldDeclaration" | "Initializer" | "LambdaExpression"));
    let local = owner.compiler_bits & 256 != 0 && member.is_some();
    if (owner.anonymous || local) && member.is_some_and(|node| node.kind == "LambdaExpression") {
        // LambdaMethod is a source member, even in a binary source unit.
        // Its nested source type and method retain the lambda's openable.
        let parent = ancestors[..owner_index].iter().rposition(|node| node.kind == "MethodDeclaration")?;
        return selected_method(unit, ancestors, parent);
    }
    let primary = unit["candidates"].as_array()?.first()?;
    let model_name = if owner.anonymous && member.is_some_and(|node| node.kind == "Initializer") {
        // A binary initializer's handle is its type. getType("") therefore
        // denotes Outer$.class, which has no reader until the nest fallback.
        let enclosing = ancestors[..owner_index].iter().rev().find_map(|node| node.binary_name.as_deref())?;
        format!("{}$.class", enclosing.rsplit('.').next()?)
    } else if owner.anonymous || local {
        primary["classFile"]["classFileName"].as_str()?.to_owned()
    } else { actual };
    let lookup = |name: &str| {
        let facts = unit["types"].get(name)?;
        // createHandle returns immediately for a missing class-file reader.
        facts.get("modifiers")?;
        if has_method(facts, declaration) { return Some(facts) };
        // Similar matches exclude the original possible match.
        unit["candidates"].as_array()?.iter().skip(1).find(|facts| has_method(facts, declaration))
    };
    if let Some(found) = lookup(&model_name) { return Some(found) };
    if owner.anonymous {
        let mut name = model_name.strip_suffix(".class")?;
        while let Some((parent, _)) = name.rsplit_once('$') {
            name = parent;
            if let Some(found) = lookup(&format!("{name}.class")) { return Some(found) };
        }
    }
    None
}

fn has_method(facts: &Value, declaration: &RawSyntaxAncestor) -> bool {
    if declaration.constructor && facts["modelName"].as_str() != declaration.name.as_deref() {
        return false;
    }
    let mut parameters = declaration.parameters.clone();
    if declaration.constructor && facts["member"].as_bool().unwrap_or(false)
        && facts["modifiers"].as_i64().unwrap_or(0) & 8 == 0 {
        let Some(enclosing) = facts["enclosing"].as_str() else { return false };
        parameters.insert(0, enclosing.replace('/', ".").replace('$', "."));
    }
    facts["methods"].as_array().into_iter().flatten().any(|method| {
        if declaration.constructor != method["constructor"].as_bool().unwrap_or(false) { return false; }
        if !declaration.constructor && method["name"].as_str() != declaration.name.as_deref() { return false; }
        let Some(binary_parameters) = method["parameters"].as_array() else { return false };
        binary_parameters.len() == parameters.len() && binary_parameters.iter().zip(&parameters).all(|(binary, source)|
            binary.as_str().is_some_and(|binary| binary.replace('$', ".").ends_with(&source.replace('$', "."))))
    })
}

/// The selected binary method's generic parameter signatures, as used by its model handle.
pub(crate) fn method_facts<'a>(location: &RawLocation, units: &'a HashMap<String, Value>) -> Option<&'a Value> {
    let desc = location.class_file.as_ref()?;
    let identity = location.binary_source_identity.clone().unwrap_or_else(|| format!("{}|{}|{}|{}", desc.root,
        desc.module.as_deref().unwrap_or("null"), desc.package_name, desc.source_file_name.as_deref().unwrap_or("null")));
    let facts = &units.get(&identity)?["types"][&desc.class_file_name];
    let declaration = location.syntax_ancestors.iter().rev().find(|node| node.kind == "MethodDeclaration")?;
    let mut parameters = declaration.parameters.clone();
    if declaration.constructor && facts["member"].as_bool().unwrap_or(false) && facts["modifiers"].as_i64().unwrap_or(0) & 8 == 0 {
        parameters.insert(0, facts["enclosing"].as_str()?.replace('/', ".").replace('$', "."));
    }
    let method = facts["methods"].as_array()?.iter().find(|method| {
        declaration.constructor == method["constructor"].as_bool().unwrap_or(false)
            && (declaration.constructor || method["name"].as_str() == declaration.name.as_deref())
            && method["parameters"].as_array().is_some_and(|binary| binary.len() == parameters.len()
                && binary.iter().zip(&parameters).all(|(binary, source)| binary.as_str()
                    .is_some_and(|binary| binary.replace('$', ".").ends_with(&source.replace('$', ".")))))
    })?;
    Some(method)
}
