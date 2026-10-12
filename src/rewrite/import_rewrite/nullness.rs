//! RedundantNullnessTypeAnnotationsFilter and StubUtility2Core's copy policy.
use super::TypeLocation;
use crate::semantic_ast::{
    annotation::{Annotation, Value},
    Ast, BindingRef, NodeId, NodeKind,
};
use std::collections::{BTreeMap, HashSet};

const PREFIX: &str = "org.eclipse.jdt.core.compiler.annotation.";
fn option<'a>(options: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    options.get(&format!("{PREFIX}{name}")).map(String::as_str)
}
#[derive(Clone, Debug)]
pub struct Filter {
    nonnull: String,
    nullable: String,
    pub defaults: HashSet<TypeLocation>,
}
impl Filter {
    pub fn create(
        ast: &Ast,
        node: Option<NodeId>,
        options: &BTreeMap<String, String>,
    ) -> Option<Self> {
        if option(options, "nullanalysis") != Some("enabled") {
            return None;
        }
        let node = node?;
        let nonnull = option(options, "nonnull")?.to_owned();
        let nullable = option(options, "nullable")?.to_owned();
        let mut names = HashSet::from([option(options, "nonnullbydefault")?.to_owned()]);
        if let Some(secondary) = option(options, "nonnullbydefault.secondary") {
            names.extend(
                secondary
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        Some(Self {
            nonnull,
            nullable,
            defaults: default_locations(ast, node, &names),
        })
    }
    pub fn remove<'a>(
        &self,
        annotations: &'a [Annotation],
        location: TypeLocation,
        typ: BindingRef<'_>,
    ) -> Vec<&'a Annotation> {
        if location == TypeLocation::Other {
            return Vec::new();
        }
        if typ.is_type_variable() || typ.is_wildcard_type() {
            return annotations.iter().collect();
        }
        let exclude_all = matches!(
            location,
            TypeLocation::LocalVariable
                | TypeLocation::Cast
                | TypeLocation::Exception
                | TypeLocation::New
                | TypeLocation::Instanceof
                | TypeLocation::Receiver
        );
        annotations
            .iter()
            .filter(|a| {
                let name = typ.ast.binding(a.annotation_type).qualified_name();
                !(exclude_all || self.defaults.contains(&location))
                    || name != self.nonnull && (!exclude_all || name != self.nullable)
            })
            .collect()
    }
}
fn named<'a>(
    ast: &Ast,
    annotations: impl IntoIterator<Item = &'a Annotation>,
    names: &HashSet<String>,
) -> Vec<&'a Annotation> {
    annotations
        .into_iter()
        .filter(|a| names.contains(ast.binding(a.annotation_type).qualified_name()))
        .collect()
}
/// Nearest explicit default wins, including an empty/false default that cancels
/// the enclosing one. Package annotations precede module annotations.
pub fn default_locations(
    ast: &Ast,
    start: NodeId,
    names: &HashSet<String>,
) -> HashSet<TypeLocation> {
    find_default_locations(ast, start, names).unwrap_or_default()
}
/// [`default_locations`], `None` when no enclosing element carries a default annotation.
pub fn find_default_locations(
    ast: &Ast,
    start: NodeId,
    names: &HashSet<String>,
) -> Option<HashSet<TypeLocation>> {
    let mut node = Some(ast.node(start));
    while let Some(current) = node {
        if current.kind() == NodeKind::CompilationUnit {
            if let Some(package) = current.child("package").and_then(|p| p.binding()) {
                let annotations = named(ast, &package.data().annotations, names);
                if !annotations.is_empty() {
                    return Some(annotation_locations(ast, &annotations));
                }
                if let Some(module) = package.data().module.map(|id| ast.binding(id)) {
                    let annotations = named(ast, &module.data().annotations, names);
                    if !annotations.is_empty() {
                        return Some(annotation_locations(ast, &annotations));
                    }
                }
            }
        } else {
            let modifiers = if current.kind() == NodeKind::VariableDeclarationFragment {
                current
                    .parent()
                    .filter(|p| {
                        matches!(
                            p.kind(),
                            NodeKind::FieldDeclaration
                                | NodeKind::MethodDeclaration
                                | NodeKind::TypeDeclaration
                                | NodeKind::EnumDeclaration
                                | NodeKind::AnnotationTypeDeclaration
                        )
                    })
                    .map(|p| p.list("modifiers"))
                    .unwrap_or_default()
            } else if matches!(
                current.kind(),
                NodeKind::TypeDeclaration
                    | NodeKind::AnnotationTypeDeclaration
                    | NodeKind::EnumDeclaration
                    | NodeKind::AnnotationTypeMemberDeclaration
                    | NodeKind::MethodDeclaration
                    | NodeKind::FieldDeclaration
                    | NodeKind::EnumConstantDeclaration
                    | NodeKind::VariableDeclarationStatement
                    | NodeKind::VariableDeclarationExpression
                    | NodeKind::SingleVariableDeclaration
            ) {
                current.list("modifiers")
            } else {
                Vec::new()
            };
            let annotations = named(
                ast,
                modifiers
                    .iter()
                    .filter_map(|m| ast.data(m.id).annotation.as_ref()),
                names,
            );
            if !annotations.is_empty() {
                return Some(annotation_locations(ast, &annotations));
            }
        }
        node = current.parent();
    }
    None
}
fn annotation_locations(ast: &Ast, annotations: &[&Annotation]) -> HashSet<TypeLocation> {
    let mut locations = HashSet::new();
    for annotation in annotations {
        if annotation.all_members.is_empty() {
            let annotation_type = ast.binding(annotation.annotation_type);
            if let Some(meta) = annotation_type
                .data()
                .annotations
                .iter()
                .find(|a| ast.binding(a.annotation_type).name() == "TypeQualifierDefault")
            {
                for (_, value) in &meta.all_members {
                    add_value(ast, value, &mut locations, true);
                }
            } else {
                add_value(ast, &Value::Boolean(true), &mut locations, false);
            }
        } else {
            // IMemberValuePairBinding.getKey currently always returns null,
            // so JDT processes each resolved member, not only one named value.
            for (_, value) in &annotation.all_members {
                add_value(ast, value, &mut locations, false);
            }
        }
    }
    locations
}
fn add_value(ast: &Ast, value: &Value, locations: &mut HashSet<TypeLocation>, element_types: bool) {
    if let Value::Array(values) = value {
        for value in values {
            add_scalar_value(ast, value, locations, element_types);
        }
    } else {
        add_scalar_value(ast, value, locations, element_types);
    }
}
fn add_scalar_value(
    ast: &Ast,
    value: &Value,
    locations: &mut HashSet<TypeLocation>,
    element_types: bool,
) {
    match value {
        Value::Boolean(true) if !element_types => locations.extend([
            TypeLocation::ReturnType,
            TypeLocation::Parameter,
            TypeLocation::Field,
        ]),
        Value::Enum(id) => {
            let name = ast.binding(*id).name();
            let location = if element_types {
                match name {
                    "METHOD" => Some(TypeLocation::ReturnType),
                    "PARAMETER" => Some(TypeLocation::Parameter),
                    "FIELD" => Some(TypeLocation::Field),
                    _ => None,
                }
            } else {
                match name {
                    "PARAMETER" => Some(TypeLocation::Parameter),
                    "RETURN_TYPE" => Some(TypeLocation::ReturnType),
                    "FIELD" => Some(TypeLocation::Field),
                    "TYPE_PARAMETER" => Some(TypeLocation::TypeParameter),
                    "TYPE_BOUND" => Some(TypeLocation::TypeBound),
                    "TYPE_ARGUMENT" => Some(TypeLocation::TypeArgument),
                    "ARRAY_CONTENTS" => Some(TypeLocation::ArrayContents),
                    "LOCAL_VARIABLE" => Some(TypeLocation::LocalVariable),
                    "CAST" => Some(TypeLocation::Cast),
                    "INSTANCEOF" => Some(TypeLocation::Instanceof),
                    "NEW" => Some(TypeLocation::New),
                    "RECEIVER" => Some(TypeLocation::Receiver),
                    "EXCEPTION" => Some(TypeLocation::Exception),
                    "OTHER" => Some(TypeLocation::Other),
                    "UNKNOWN" => Some(TypeLocation::Unknown),
                    _ => None,
                }
            };
            locations.extend(location);
        }
        _ => {}
    }
}
/// Only the configured primary nullness annotation types are copied. This is
/// independent of null-analysis enablement, as in StubUtility2Core.
pub fn copy_on_inherit(
    annotation: &Annotation,
    ast: &Ast,
    options: &BTreeMap<String, String>,
    defaults: Option<&HashSet<TypeLocation>>,
    location: TypeLocation,
) -> bool {
    if option(options, "inheritNullAnnotations") == Some("enabled") {
        return false;
    }
    let name = ast.binding(annotation.annotation_type).qualified_name();
    if option(options, "nonnull") == Some(name) {
        return defaults.is_none_or(|d| !d.contains(&location));
    }
    option(options, "nullable") == Some(name)
}

pub fn inherited_parameter_annotations<'a>(
    method: BindingRef<'a>,
    index: usize,
    options: &BTreeMap<String, String>,
    defaults: Option<&HashSet<TypeLocation>>,
) -> Vec<&'a Annotation> {
    method
        .data()
        .parameter_annotations
        .get(index)
        .into_iter()
        .flatten()
        .filter(|a| copy_on_inherit(a, method.ast, options, defaults, TypeLocation::Parameter))
        .collect()
}

/// The default locations declared by the annotations of a `module-info.java` (an annotation of
/// one of `names`, matched by qualified name or through the unit's imports): the Java model's
/// `IModuleDescription` annotations that `NullAnnotationsRewriteOperations.hasNonNullDefault`
/// reads. `None` when the module is not annotated. An annotation without arguments takes the
/// locations of `@NonNullByDefault`'s default value.
pub fn module_info_default_locations(source: &str, names: &HashSet<String>) -> Option<HashSet<TypeLocation>> {
    let stripped = strip_comments(source);
    let at = find_module_keyword(&stripped)?;
    let (imports_text, header) = stripped[..at].split_at(stripped[..at].find('@').unwrap_or(at));
    let imports: Vec<&str> = imports_text
        .split(';')
        .filter_map(|s| s.trim().strip_prefix("import"))
        .map(str::trim)
        .filter(|s| !s.starts_with("static"))
        .collect();
    let mut result: Option<HashSet<TypeLocation>> = None;
    let bytes = header.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }
        i += 1;
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$' || bytes[i] == b'.' || bytes[i].is_ascii_whitespace() && header[start..i].trim_end().ends_with('.')) {
            i += 1;
        }
        let name: String = header[start..i].split_whitespace().collect();
        let mut arguments = None;
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'(' {
            let mut depth = 0;
            let mut k = j;
            while k < bytes.len() {
                match bytes[k] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            arguments = Some(&header[j + 1..k.min(header.len())]);
            i = (k + 1).min(bytes.len());
        }
        let qualified = if name.contains('.') && names.contains(&name) {
            Some(name.clone())
        } else {
            imports
                .iter()
                .find_map(|imp| {
                    if imp.ends_with(&format!(".{name}")) {
                        Some((*imp).to_owned())
                    } else if let Some(pkg) = imp.strip_suffix(".*") {
                        Some(format!("{pkg}.{name}"))
                    } else {
                        None
                    }
                })
                .filter(|q| names.contains(q))
        };
        if qualified.is_none() {
            continue;
        }
        let mut locations = HashSet::new();
        match arguments.map(str::trim).filter(|a| !a.is_empty()) {
            None => locations.extend([
                TypeLocation::Parameter,
                TypeLocation::ReturnType,
                TypeLocation::Field,
                TypeLocation::TypeBound,
                TypeLocation::TypeArgument,
            ]),
            Some(arguments) => {
                let value = arguments.split_once('=').map_or(arguments, |(_, v)| v);
                for token in value.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                    locations.extend(match token {
                        "PARAMETER" => Some(TypeLocation::Parameter),
                        "RETURN_TYPE" => Some(TypeLocation::ReturnType),
                        "FIELD" => Some(TypeLocation::Field),
                        "TYPE_PARAMETER" => Some(TypeLocation::TypeParameter),
                        "TYPE_BOUND" => Some(TypeLocation::TypeBound),
                        "TYPE_ARGUMENT" => Some(TypeLocation::TypeArgument),
                        "ARRAY_CONTENTS" => Some(TypeLocation::ArrayContents),
                        "LOCAL_VARIABLE" => Some(TypeLocation::LocalVariable),
                        _ => None,
                    });
                }
            }
        }
        result.get_or_insert_with(HashSet::new).extend(locations);
    }
    result
}

fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            for n in chars.by_ref() {
                if n == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = ' ';
            for n in chars.by_ref() {
                if prev == '*' && n == '/' {
                    break;
                }
                prev = n;
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

/// The offset of the `module` keyword (after an optional `open`) that starts the declaration.
fn find_module_keyword(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut search = 0;
    while let Some(found) = source[search..].find("module") {
        let at = search + found;
        let before_ok = at == 0 || bytes[at - 1].is_ascii_whitespace() || bytes[at - 1] == b')';
        let after_ok = bytes.get(at + 6).is_some_and(|b| b.is_ascii_whitespace());
        if before_ok && after_ok {
            return Some(at);
        }
        search = at + 6;
    }
    None
}
