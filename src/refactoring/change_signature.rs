//! Port of jdt.ui `ChangeSignatureProcessor` (with `ParameterInfo`,
//! `ExceptionInfo`), jdt.ls `ChangeSignatureHandler` and
//! `ChangeSignatureInfoHandler`, for method declarations of source units.
//!
//! Not ported: delegate methods, lambda and implicit constructor call sites,
//! the shadowing and type-variable checks, resolving the new parameter types
//! against the stub type context (types are written as typed; fully qualified
//! names found by the type search are imported).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};
use tower_lsp::lsp_types::{Position, Url};

use super::extract_temp::CuRewrite;
use super::{severity, Status};
use crate::correction::edit::Env;
use crate::correction::messages;
use crate::correction::modifier_corrections::set_modifiers;
use crate::correction::CuChange;
use crate::rewrite::import_rewrite::DefaultContext;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// `ParameterInfo.INDEX_FOR_ADDED`.
pub const INDEX_FOR_ADDED: i32 = -1;

/// `org.eclipse.jdt.core.dom.Modifier.NONE`.
pub const VISIBILITY_NONE: i32 = 0;

/// `ModifierRewrite.VISIBILITY_MODIFIERS`.
const VISIBILITY_MODIFIERS: i32 = modifier::PUBLIC | modifier::PRIVATE | modifier::PROTECTED;

const CANNOT_CHANGE_SIGNATURE: &str = "Cannot change signature.";

/// `RefactoringStatusCodes.OVERRIDES_ANOTHER_METHOD` / `METHOD_DECLARED_IN_INTERFACE`.
pub const OVERRIDES_ANOTHER_METHOD: i32 = 1001;
pub const METHOD_DECLARED_IN_INTERFACE: i32 = 1002;

fn msg(key: &str) -> &'static str {
    messages::refactoring(key)
}

// ─── ParameterInfo / ExceptionInfo ───────────────────────────────────────────

/// `org.eclipse.jdt.internal.corext.refactoring.ParameterInfo`.
#[derive(Clone, Debug)]
pub struct ParameterInfo {
    pub old_type: String,
    pub old_name: String,
    pub old_index: i32,
    pub new_type: String,
    pub new_name: String,
    pub default_value: String,
    pub deleted: bool,
    /// The resolved new type (`getNewTypeBinding()`), when it is known.
    pub resolved: Option<TypeExpr>,
}

impl ParameterInfo {
    pub fn old(type_name: &str, name: &str, index: i32) -> Self {
        ParameterInfo {
            old_type: type_name.to_owned(),
            old_name: name.to_owned(),
            old_index: index,
            new_type: type_name.to_owned(),
            new_name: name.to_owned(),
            default_value: String::new(),
            deleted: false,
            resolved: None,
        }
    }

    /// `createInfoForAddedParameter(type, name, defaultValue)`.
    pub fn added(type_name: &str, name: &str, default_value: &str) -> Self {
        ParameterInfo {
            old_type: String::new(),
            old_name: String::new(),
            old_index: INDEX_FOR_ADDED,
            new_type: type_name.to_owned(),
            new_name: name.to_owned(),
            default_value: default_value.to_owned(),
            deleted: false,
            resolved: None,
        }
    }

    pub fn is_added(&self) -> bool {
        self.old_index == INDEX_FOR_ADDED
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_type_name_changed(&self) -> bool {
        self.old_type != self.new_type
    }

    pub fn is_renamed(&self) -> bool {
        self.old_name != self.new_name
    }

    pub fn is_old_varargs(&self) -> bool {
        is_varargs(&self.old_type)
    }

    pub fn is_new_varargs(&self) -> bool {
        is_varargs(&self.new_type)
    }
}

/// `ParameterInfo.isVarargs(typeName)`.
pub fn is_varargs(type_name: &str) -> bool {
    type_name.ends_with("...")
}

/// `ParameterInfo.stripEllipsis(typeName)`.
pub fn strip_ellipsis(type_name: &str) -> &str {
    if is_varargs(type_name) {
        &type_name[..type_name.len() - 3]
    } else {
        type_name
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionKind {
    Old,
    Added,
    Deleted,
}

/// `org.eclipse.jdt.internal.corext.refactoring.ExceptionInfo`.
#[derive(Clone, Debug)]
pub struct ExceptionInfo {
    pub kind: ExceptionKind,
    /// `getFullyQualifiedName()`.
    pub fqn: String,
    /// `getElement().getElementName()`.
    pub simple_name: String,
    pub handle: Option<String>,
}

impl ExceptionInfo {
    fn new(kind: ExceptionKind, fqn: &str, handle: Option<String>) -> Self {
        let simple_name = fqn.rsplit('.').next().unwrap_or(fqn).to_owned();
        ExceptionInfo { kind, fqn: fqn.to_owned(), simple_name, handle }
    }

    pub fn is_old(&self) -> bool {
        self.kind == ExceptionKind::Old
    }

    pub fn is_added(&self) -> bool {
        self.kind == ExceptionKind::Added
    }

    pub fn is_deleted(&self) -> bool {
        self.kind == ExceptionKind::Deleted
    }
}

// ─── Type strings and signatures ─────────────────────────────────────────────

/// `Signature.toString(unresolvedTypeSignature)` of a type node as written.
pub fn type_string(t: Node<'_>) -> String {
    match t.kind() {
        NodeKind::PrimitiveType => t.simple("primitiveTypeCode").unwrap_or("").to_owned(),
        NodeKind::SimpleType => t.child("name").map(|n| n.identifier()).unwrap_or_default(),
        NodeKind::QualifiedType => {
            let q = t.child("qualifier").map(type_string).unwrap_or_default();
            format!("{q}.{}", t.child("name").map(|n| n.identifier()).unwrap_or_default())
        }
        NodeKind::NameQualifiedType => {
            let q = t.child("qualifier").map(|n| n.identifier()).unwrap_or_default();
            format!("{q}.{}", t.child("name").map(|n| n.identifier()).unwrap_or_default())
        }
        NodeKind::ArrayType => {
            let mut s = t.child("elementType").map(type_string).unwrap_or_default();
            for _ in 0..t.list("dimensions").len() {
                s.push_str("[]");
            }
            s
        }
        NodeKind::ParameterizedType => {
            let mut s = t.child("type").map(type_string).unwrap_or_default();
            let args: Vec<String> = t.list("typeArguments").into_iter().map(type_string).collect();
            if !args.is_empty() {
                s.push('<');
                s.push_str(&args.join(","));
                s.push('>');
            }
            s
        }
        NodeKind::WildcardType => match t.child("bound") {
            Some(b) => format!("? {} {}", if t.flag("upperBound") { "extends" } else { "super" }, type_string(b)),
            None => "?".to_owned(),
        },
        NodeKind::UnionType | NodeKind::IntersectionType => t.list("types").into_iter().map(type_string).collect::<Vec<_>>().join("|"),
        _ => t.source_text(),
    }
}

/// `Signature.createTypeSignature(typeString, false)` for a type node.
pub fn type_signature(t: Node<'_>) -> String {
    match t.kind() {
        NodeKind::PrimitiveType => match t.simple("primitiveTypeCode").unwrap_or("") {
            "int" => "I",
            "boolean" => "Z",
            "byte" => "B",
            "char" => "C",
            "short" => "S",
            "long" => "J",
            "float" => "F",
            "double" => "D",
            "void" => "V",
            _ => "I",
        }
        .to_owned(),
        NodeKind::ArrayType => {
            let element = t.child("elementType").map(type_signature).unwrap_or_default();
            format!("{}{element}", "[".repeat(t.list("dimensions").len()))
        }
        NodeKind::ParameterizedType => {
            let base = t.child("type").map(type_string).unwrap_or_default();
            let args: String = t.list("typeArguments").into_iter().map(type_signature).collect();
            format!("Q{base}<{args}>;")
        }
        NodeKind::WildcardType => match t.child("bound") {
            Some(b) => format!("{}{}", if t.flag("upperBound") { "+" } else { "-" }, type_signature(b)),
            None => "*".to_owned(),
        },
        _ => format!("Q{};", type_string(t)),
    }
}

fn extra_dimensions(decl: Node<'_>) -> usize {
    decl.list("extraDimensions2").len()
}

/// The type of a `SingleVariableDeclaration` as `createParameterInfoList`
/// prints it.
fn parameter_type_string(p: Node<'_>) -> String {
    let mut s = p.child("type").map(type_string).unwrap_or_default();
    for _ in 0..extra_dimensions(p) {
        s.push_str("[]");
    }
    if p.flag("varargs") {
        s.push_str("...");
    }
    s
}

/// The unresolved signature of a parameter's type (varargs are arrays).
fn parameter_signature(p: Node<'_>) -> String {
    let mut s = p.child("type").map(type_signature).unwrap_or_default();
    for _ in 0..extra_dimensions(p) + usize::from(p.flag("varargs")) {
        s.insert(0, '[');
    }
    s
}


// ─── Resolved types ──────────────────────────────────────────────────────────

/// A type written as text, with the qualified names its simple names stand
/// for (what `TypeContextChecker.checkAndResolveMethodTypes` resolves).
#[derive(Clone, Debug, Default)]
pub struct TypeExpr {
    pub name: String,
    pub fqn: Option<String>,
    pub args: Vec<TypeExpr>,
    pub dims: usize,
    /// `? extends X` (`true`) or `? super X` (`false`) with its bound.
    pub wildcard: Option<(bool, Option<Box<TypeExpr>>)>,
}

impl TypeExpr {
    /// Parses `List<String>[]`, `? extends Number`, `java.util.Map.Entry<K,V>`.
    pub fn parse(text: &str) -> TypeExpr {
        let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace() || false).collect();
        let _ = chars;
        let raw: Vec<char> = text.trim().chars().collect();
        let mut pos = 0;
        Self::parse_at(&raw, &mut pos)
    }

    fn skip_ws(raw: &[char], pos: &mut usize) {
        while *pos < raw.len() && raw[*pos].is_whitespace() {
            *pos += 1;
        }
    }

    fn parse_at(raw: &[char], pos: &mut usize) -> TypeExpr {
        Self::skip_ws(raw, pos);
        let mut expr = TypeExpr::default();
        if raw.get(*pos) == Some(&'?') {
            *pos += 1;
            Self::skip_ws(raw, pos);
            expr.name = "?".to_owned();
            let rest: String = raw[*pos..].iter().take(8).collect();
            let kind = if rest.starts_with("extends") {
                Some(true)
            } else if rest.starts_with("super") {
                Some(false)
            } else {
                None
            };
            if let Some(extends) = kind {
                *pos += if extends { 7 } else { 5 };
                let bound = Self::parse_at(raw, pos);
                expr.wildcard = Some((extends, Some(Box::new(bound))));
            } else {
                expr.wildcard = Some((true, None));
            }
            return expr;
        }
        let mut name = String::new();
        while *pos < raw.len() && !matches!(raw[*pos], '<' | '>' | ',' | '[') {
            if !raw[*pos].is_whitespace() {
                name.push(raw[*pos]);
            }
            *pos += 1;
        }
        expr.name = name;
        Self::skip_ws(raw, pos);
        if raw.get(*pos) == Some(&'<') {
            *pos += 1;
            loop {
                let arg = Self::parse_at(raw, pos);
                expr.args.push(arg);
                Self::skip_ws(raw, pos);
                match raw.get(*pos) {
                    Some(',') => *pos += 1,
                    Some('>') => {
                        *pos += 1;
                        break;
                    }
                    _ => break,
                }
            }
        }
        Self::skip_ws(raw, pos);
        while raw.get(*pos) == Some(&'[') {
            *pos += 1;
            Self::skip_ws(raw, pos);
            if raw.get(*pos) == Some(&']') {
                *pos += 1;
            }
            expr.dims += 1;
            Self::skip_ws(raw, pos);
        }
        expr
    }

    /// The type of a binding.
    pub fn from_binding(b: BindingRef<'_>) -> TypeExpr {
        if b.is_array() {
            let mut inner = b.element_type().map(TypeExpr::from_binding).unwrap_or_default();
            inner.dims += b.dimensions().max(1) as usize;
            return inner;
        }
        if b.is_wildcard_type() || b.is_capture() {
            let mut expr = TypeExpr { name: "?".to_owned(), ..Default::default() };
            expr.wildcard = Some((true, None));
            if b.is_wildcard_type() {
                if let Some(bound) = b.bound() {
                    expr.wildcard = Some((b.has(crate::semantic_ast::bflag::UPPERBOUND), Some(Box::new(TypeExpr::from_binding(bound)))));
                }
            }
            return expr;
        }
        if b.is_primitive() || b.is_type_variable() || b.is_null_type() {
            return TypeExpr { name: b.name().to_owned(), ..Default::default() };
        }
        let decl = b.type_declaration().unwrap_or(b);
        let fqn = decl.qualified_name().to_owned();
        let name = if fqn.is_empty() { b.name().to_owned() } else { fqn.rsplit('.').next().unwrap_or(&fqn).to_owned() };
        TypeExpr { name, fqn: (!fqn.is_empty()).then_some(fqn), args: b.type_arguments().into_iter().map(TypeExpr::from_binding).collect(), dims: 0, wildcard: None }
    }

    /// The text of the type; resolved names are imported.
    pub fn render(&self, imports: &mut crate::rewrite::import_rewrite::ImportRewrite, erasure: bool) -> String {
        let mut s = String::new();
        if let Some((extends, bound)) = &self.wildcard {
            s.push('?');
            if let Some(bound) = bound.as_ref().filter(|_| !erasure) {
                s.push_str(if *extends { " extends " } else { " super " });
                s.push_str(&bound.render(imports, false));
            }
            return s;
        }
        match &self.fqn {
            Some(fqn) => s.push_str(&imports.add_import(fqn, &DefaultContext)),
            None => s.push_str(&self.name),
        }
        if !erasure && !self.args.is_empty() {
            s.push('<');
            s.push_str(&self.args.iter().map(|a| a.render(imports, false)).collect::<Vec<_>>().join(","));
            s.push('>');
        }
        for _ in 0..self.dims {
            s.push_str("[]");
        }
        s
    }

    /// Resolves the simple names against `resolver`.
    fn resolve(&mut self, resolver: &Resolver<'_>) {
        if self.fqn.is_none() && self.wildcard.is_none() {
            self.fqn = resolver.resolve(&self.name);
        }
        for a in &mut self.args {
            a.resolve(resolver);
        }
        if let Some((_, Some(bound))) = &mut self.wildcard {
            bound.resolve(resolver);
        }
    }
}

/// Resolves type names in the context of a unit (`StubTypeContext`).
struct Resolver<'a> {
    ast: &'a Ast,
    types: crate::features::organize_imports::operation::SearchTypes,
    type_parameters: HashSet<String>,
}

impl Resolver<'_> {
    fn exists(&self, container: &str, name: &str) -> bool {
        use crate::rewrite::import_rewrite::TypeLookup;
        self.types.type_exists(container, name)
    }

    fn resolve(&self, written: &str) -> Option<String> {
        if written.is_empty() || self.type_parameters.contains(written) {
            return None;
        }
        if matches!(written, "int" | "long" | "short" | "byte" | "char" | "boolean" | "float" | "double" | "void") {
            return None;
        }
        let (first, rest) = match written.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (written, None),
        };
        let head = self.resolve_simple(first);
        match (head, rest) {
            (Some(h), None) => Some(h),
            (Some(h), Some(r)) => Some(format!("{h}.{r}")),
            (None, Some(_)) => {
                let (container, name) = written.rsplit_once('.')?;
                self.exists(container, name).then(|| written.to_owned())
            }
            (None, None) => None,
        }
    }

    fn resolve_simple(&self, name: &str) -> Option<String> {
        // Types declared in the unit.
        for n in self.ast.all_nodes() {
            if n.kind().is_abstract_type_declaration() && n.child("name").is_some_and(|x| x.identifier() == name) {
                if let Some(b) = n.binding() {
                    return Some(b.qualified_name().to_owned());
                }
            }
        }
        let root = self.ast.root();
        for import in root.list("imports") {
            if import.flag("static") || import.flag("onDemand") {
                continue;
            }
            if let Some(q) = import.child("name").map(|n| n.identifier()) {
                if q.rsplit('.').next() == Some(name) {
                    return Some(q);
                }
            }
        }
        let package = package_name(self.ast);
        if self.exists(&package, name) {
            return Some(if package.is_empty() { name.to_owned() } else { format!("{package}.{name}") });
        }
        if self.exists("java.lang", name) {
            return Some(format!("java.lang.{name}"));
        }
        for import in root.list("imports") {
            if import.flag("static") || !import.flag("onDemand") {
                continue;
            }
            if let Some(q) = import.child("name").map(|n| n.identifier()) {
                if self.exists(&q, name) {
                    return Some(format!("{q}.{name}"));
                }
            }
        }
        None
    }
}

// ─── Handles ─────────────────────────────────────────────────────────────────

/// The names of the enclosing types of `node`, outermost first (`None` for
/// local and anonymous types, which have no handle here).
pub fn enclosing_type_chain(node: Node<'_>) -> Option<Vec<String>> {
    let mut chain = Vec::new();
    for a in node.ancestors() {
        if a.kind().is_abstract_type_declaration() {
            chain.push(a.child("name")?.identifier());
        } else if matches!(a.kind(), NodeKind::AnonymousClassDeclaration | NodeKind::TypeDeclarationStatement | NodeKind::MethodDeclaration | NodeKind::Initializer) {
            return None;
        }
    }
    chain.reverse();
    Some(chain)
}

pub fn package_name(ast: &Ast) -> String {
    ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default()
}

/// `IMethod.getHandleIdentifier()` of a method declaration.
pub fn method_handle(env: &Env<'_>, ast: &Ast, decl: Node<'_>) -> Option<String> {
    let chain = enclosing_type_chain(decl)?;
    let name = if decl.flag("constructor") { chain.last()?.clone() } else { decl.child("name")?.identifier() };
    let elem = crate::features::semantic::Elem {
        kind: if decl.flag("constructor") { "constructor" } else { "method" }.to_owned(),
        name,
        from_source: true,
        uri: Some(ast.uri.clone()),
        package_name: Some(package_name(ast)),
        type_chain: chain,
        param_sigs: decl.list("parameters").into_iter().map(parameter_signature).collect(),
        ..Default::default()
    };
    let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
    let project = crate::features::java_element::project_of(&ws, Some(&ast.uri));
    Some(crate::features::java_element::handle_identifier(&elem, &ws, &project))
}

/// The handle identifier of the type `fqn` (a thrown exception).
async fn type_handle(env: &Env<'_>, ast: &Ast, fqn: &str, binding: Option<BindingRef<'_>>) -> Option<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut current = binding;
    while let Some(b) = current {
        chain.push(b.name().to_owned());
        current = b.declaring_class();
    }
    chain.reverse();
    if chain.is_empty() {
        chain.push(fqn.rsplit('.').next()?.to_owned());
    }
    let project = {
        let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
        crate::features::java_element::project_of(&ws, Some(&ast.uri))
    };
    let lookup = binding.and_then(|b| b.binary_name()).unwrap_or(fqn);
    let uri = crate::features::navigation::type_uri(env.dispatcher, &project, lookup).await?;
    let mut handle = if let Some(r) = crate::classfile::ClassFileRef::parse(&uri) {
        r.handle_identifier()
    } else {
        let source = crate::semantic_ast::fetch(env.dispatcher, &Url::parse(&uri).ok()?).await.ok()?;
        let elem = crate::features::semantic::Elem {
            kind: "type".to_owned(),
            name: chain.last()?.clone(),
            from_source: true,
            uri: Some(uri.clone()),
            package_name: Some(package_name(&source)),
            type_chain: chain.clone(),
            ..Default::default()
        };
        let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
        return Some(crate::features::java_element::handle_identifier(&elem, &ws, &project));
    };
    for t in &chain {
        handle.push('[');
        for c in t.chars() {
            if "\\=/<^~|{([%#!@]})&\"`*".contains(c) {
                handle.push('\\');
            }
            handle.push(c);
        }
    }
    Some(handle)
}

// ─── Visibility ──────────────────────────────────────────────────────────────

/// `JdtFlags.getVisibilityCode(IMember)` of a method declaration.
fn visibility_code(decl: Node<'_>) -> i32 {
    let flags = decl.modifiers();
    if flags & modifier::PUBLIC != 0 {
        return modifier::PUBLIC;
    }
    if flags & modifier::PROTECTED != 0 {
        return modifier::PROTECTED;
    }
    if flags & modifier::PRIVATE != 0 {
        return modifier::PRIVATE;
    }
    let in_interface = decl.parent().is_some_and(|p| (p.is(NodeKind::TypeDeclaration) && p.flag("interface")) || p.is(NodeKind::AnnotationTypeDeclaration));
    if in_interface {
        modifier::PUBLIC
    } else {
        VISIBILITY_NONE
    }
}

/// `JdtFlags.getVisibilityString(visibility)`.
pub fn visibility_string(visibility: i32) -> &'static str {
    match visibility {
        modifier::PUBLIC => "public",
        modifier::PROTECTED => "protected",
        modifier::PRIVATE => "private",
        _ => "",
    }
}

/// `JdtFlags.getVisibilityCode(String)`.
pub fn visibility_from_string(s: &str) -> i32 {
    match s {
        "public" => modifier::PUBLIC,
        "protected" => modifier::PROTECTED,
        "private" => modifier::PRIVATE,
        _ => VISIBILITY_NONE,
    }
}

/// `JdtFlags.isHigherVisibility(visibility1, visibility2)`.
fn is_higher_visibility(a: i32, b: i32) -> bool {
    let order = |v: i32| match v {
        modifier::PRIVATE => 0,
        VISIBILITY_NONE => 1,
        modifier::PROTECTED => 2,
        _ => 3,
    };
    order(a) > order(b)
}

// ─── The processor ───────────────────────────────────────────────────────────

/// `BodyUpdater`: what happens to the body of the changed method.
#[derive(Clone, Debug)]
pub enum BodyUpdater {
    /// `IntroduceParameterRefactoring.replaceSelectedExpression`.
    ReplaceExpression { uri: String, start: usize, length: usize, name: String },
}

/// The changes computed by [`ChangeSignature::create_changes`].
pub struct Changes {
    pub units: Vec<CuChange>,
    /// The node of the base unit's rewrite that replaced the selected
    /// expression (`BodyUpdater` tracking).
    pub tracked: Option<RNode>,
    pub status: Status,
}

/// `ChangeSignatureProcessor`.
pub struct ChangeSignature {
    pub ast: Arc<Ast>,
    method: NodeId,
    pub old_method_name: String,
    pub method_name: String,
    pub old_visibility: i32,
    pub visibility: i32,
    pub old_return_type: String,
    pub return_type: String,
    pub parameter_infos: Vec<ParameterInfo>,
    pub exception_infos: Vec<ExceptionInfo>,
    pub body_updater: Option<BodyUpdater>,
    pub delegate_updating: bool,
    old_vararg_index: i32,
    old_parameter_count: usize,
    resolutions: std::collections::HashMap<String, TypeExpr>,
    is_constructor: bool,
}

impl ChangeSignature {
    /// `new ChangeSignatureProcessor(method)` and `checkInitialConditions`
    /// for a method declaration. The error carries the fatal status.
    pub async fn create(env: &Env<'_>, ast: &Arc<Ast>, decl: Node<'_>) -> Result<ChangeSignature, Status> {
        let params = decl.list("parameters");
        let is_constructor = decl.flag("constructor");
        let parameter_infos: Vec<ParameterInfo> =
            params.iter().enumerate().map(|(i, p)| ParameterInfo::old(&parameter_type_string(*p), &p.child("name").map(|n| n.identifier()).unwrap_or_default(), i as i32)).collect();
        let return_type = if is_constructor {
            "void".to_owned()
        } else {
            let mut s = decl.child("returnType2").map(type_string).unwrap_or_else(|| "void".to_owned());
            for _ in 0..extra_dimensions(decl) {
                s.push_str("[]");
            }
            s
        };
        let method_name = decl.child("name").map(|n| n.identifier()).unwrap_or_default();
        let visibility = visibility_code(decl);
        let mut exception_infos = Vec::new();
        for t in decl.list("thrownExceptionTypes") {
            let Some(binding) = t.type_binding().or_else(|| t.binding()).filter(|b| !b.is_recovered()) else {
                return Err(Status::fatal(msg("ChangeSignatureRefactoring_no_exception_binding")));
            };
            let fqn = binding.qualified_name().to_owned();
            let handle = type_handle(env, ast, &fqn, Some(binding)).await;
            exception_infos.push(ExceptionInfo::new(ExceptionKind::Old, &fqn, handle));
        }
        let processor = ChangeSignature {
            ast: ast.clone(),
            method: decl.id,
            old_method_name: method_name.clone(),
            method_name,
            old_visibility: visibility,
            visibility,
            old_return_type: return_type.clone(),
            return_type,
            parameter_infos,
            exception_infos,
            body_updater: None,
            delegate_updating: false,
            old_vararg_index: if decl.flag("varargs") || params.last().is_some_and(|p| p.flag("varargs")) { params.len() as i32 - 1 } else { -1 },
            old_parameter_count: params.len(),
            resolutions: Default::default(),
            is_constructor,
        };
        processor.check_overridden(env, decl).await?;
        Ok(processor)
    }

    /// `MethodChecks.overridesAnotherMethod` / `isDeclaredInInterface`: the
    /// top method of the ripple must be the method itself.
    async fn check_overridden(&self, _env: &Env<'_>, decl: Node<'_>) -> Result<(), Status> {
        let Some(binding) = decl.binding() else { return Ok(()) };
        if self.is_constructor || binding.modifiers() & (modifier::STATIC | modifier::PRIVATE) != 0 {
            return Ok(());
        }
        let declaring = binding.declaring_class();
        for overridden in binding.data().method_overrides.iter().map(|id| decl.ast.binding(*id)) {
            let Some(class) = overridden.declaring_class() else { continue };
            // A parameterized version of the method itself is not an overridden method.
            if overridden.method_declaration().unwrap_or(overridden).key() == binding.key() || declaring.is_some_and(|d| d.type_declaration().unwrap_or(d).key() == class.type_declaration().unwrap_or(class).key()) {
                continue;
            }
            let is_interface = class.is_interface();
            let key = if is_interface { "MethodChecks_implements" } else { "MethodChecks_overrides" };
            let signature = format!(
                "{}({})",
                overridden.name(),
                overridden.parameter_types().iter().map(|t| t.name().to_owned()).collect::<Vec<_>>().join(", ")
            );
            let text = messages::format(msg(key), &[&signature, class.qualified_name()]);
            let mut status = Status::default();
            status.add_entry(severity::FATAL, text, if is_interface { METHOD_DECLARED_IN_INTERFACE } else { OVERRIDES_ANOTHER_METHOD });
            return Err(status);
        }
        Ok(())
    }

    /// `MethodChecks.overridesAnotherMethod` / `isDeclaredInInterface`: the
    /// declaration of the top method `decl` overrides or implements.
    pub async fn find_top_method(env: &Env<'_>, ast: &Arc<Ast>, decl: Node<'_>) -> Option<(Arc<Ast>, NodeId)> {
        let binding = decl.binding()?;
        let own = binding.declaring_class().map(|c| c.type_declaration().unwrap_or(c).key().to_owned());
        let mut top: Option<crate::semantic_ast::BindingRef<'_>> = None;
        let mut seen = HashSet::new();
        let mut queue = vec![binding];
        while let Some(current) = queue.pop() {
            if !seen.insert(current.key().to_owned()) {
                continue;
            }
            for overridden in current.data().method_overrides.iter().map(|id| decl.ast.binding(*id)) {
                let Some(class) = overridden.declaring_class() else { continue };
                if overridden.method_declaration().unwrap_or(overridden).key() == binding.key() || own.as_deref() == Some(class.type_declaration().unwrap_or(class).key()) {
                    continue;
                }
                if top.is_none_or(|t| class.is_interface() || !t.declaring_class().is_some_and(|c| c.is_interface())) {
                    top = Some(overridden);
                }
                queue.push(overridden);
            }
        }
        let top = top?.method_declaration().unwrap_or(top?);
        let class = top.declaring_class()?;
        let class = class.type_declaration().unwrap_or(class);
        let target = match top.declaring_node() {
            Some(_) => ast.clone(),
            None => crate::correction::type_mismatch::proposals::compilation_unit_for(env, ast, class).await?,
        };
        let node = target.binding_by_key(top.key())?.declaring_node().filter(|n| n.is(NodeKind::MethodDeclaration))?;
        let id = node.id;
        Some((target, id))
    }

    pub fn can_change_name_and_return_type(&self) -> bool {
        !self.is_constructor
    }

    fn not_deleted_infos(&self) -> Vec<&ParameterInfo> {
        self.parameter_infos.iter().filter(|i| !i.is_deleted()).collect()
    }

    /// `isOrderSameAsInitial()`.
    pub fn is_order_same_as_initial(&self) -> bool {
        self.parameter_infos.iter().enumerate().all(|(i, info)| info.old_index == i as i32 && !info.is_deleted())
    }

    fn are_parameter_types_same_as_initial(&self) -> bool {
        self.parameter_infos.iter().all(|i| i.is_added() || i.is_deleted() || !i.is_type_name_changed())
    }

    fn are_names_same_as_initial(&self) -> bool {
        self.parameter_infos.iter().all(|i| !i.is_renamed())
    }

    fn are_exceptions_same_as_initial(&self) -> bool {
        self.exception_infos.iter().all(ExceptionInfo::is_old)
    }

    fn is_return_type_same_as_initial(&self) -> bool {
        self.old_return_type == self.return_type
    }

    fn is_method_name_same_as_initial(&self) -> bool {
        self.old_method_name == self.method_name
    }

    fn is_visibility_same_as_initial(&self) -> bool {
        self.visibility == self.old_visibility
    }

    /// `isSignatureSameAsInitial()`.
    pub fn is_signature_same_as_initial(&self) -> bool {
        if !self.is_visibility_same_as_initial() || !self.is_method_name_same_as_initial() || !self.is_return_type_same_as_initial() || !self.are_exceptions_same_as_initial() {
            return false;
        }
        if self.old_parameter_count == 0 && self.parameter_infos.is_empty() {
            return true;
        }
        self.are_names_same_as_initial() && self.is_order_same_as_initial() && self.are_parameter_types_same_as_initial()
    }

    // ── Signature checks ────────────────────────────────────────────────────

    /// `checkSignature()` (the parts that do not need type resolution).
    pub fn check_signature(&self) -> Status {
        let mut result = Status::ok();
        self.check_method_name(&mut result);
        if result.has_fatal_error() {
            return result;
        }
        self.check_parameter_names_and_values(&mut result);
        if result.has_fatal_error() {
            return result;
        }
        self.check_for_duplicate_parameter_names(&mut result);
        if result.has_fatal_error() {
            return result;
        }
        result.merge(self.check_varargs());
        result
    }

    fn check_method_name(&self, result: &mut Status) {
        if self.is_method_name_same_as_initial() || !self.can_change_name_and_return_type() {
            return;
        }
        if self.method_name.trim().is_empty() {
            result.add_fatal(msg("ChangeSignatureRefactoring_method_name_not_empty"));
            return;
        }
        let ast = &self.ast;
        let type_name = enclosing_type_chain(ast.node(self.method)).and_then(|c| c.last().cloned());
        if type_name.as_deref() == Some(self.method_name.as_str()) {
            result.add_warning(msg("ChangeSignatureRefactoring_constructor_name"));
        }
        if let Some(problem) = identifier_problem(&self.method_name) {
            result.add_fatal(problem);
        }
    }

    fn check_parameter_names_and_values(&self, result: &mut Status) {
        for (i, info) in self.parameter_infos.iter().enumerate() {
            if info.is_deleted() {
                continue;
            }
            let position = i + 1;
            if info.new_name.trim().is_empty() {
                result.add_fatal(messages::format(msg("ChangeSignatureRefactoring_param_name_not_empty"), &[&position.to_string()]));
            } else if let Some(problem) = identifier_problem(&info.new_name) {
                result.add_fatal(problem);
            }
            if result.has_fatal_error() {
                return;
            }
            if info.is_added() {
                if info.is_new_varargs() {
                    if !is_valid_varargs_expression(&info.default_value) {
                        result.add_fatal(messages::format(msg("ChangeSignatureRefactoring_invalid_expression"), &[&info.default_value]));
                    }
                } else if info.default_value.trim().is_empty() {
                    result.add_fatal(messages::format(msg("ChangeSignatureRefactoring_default_value"), &[&info.new_name]));
                } else if !is_valid_expression(&info.default_value) {
                    result.add_fatal(messages::format(msg("ChangeSignatureRefactoring_invalid_expression"), &[&info.default_value]));
                }
                if result.has_fatal_error() {
                    return;
                }
            }
        }
    }

    fn check_for_duplicate_parameter_names(&self, result: &mut Status) {
        let mut found = HashSet::new();
        let mut doubled = HashSet::new();
        for info in self.not_deleted_infos() {
            if found.contains(&info.new_name) && !doubled.contains(&info.new_name) {
                result.add_fatal(messages::format(msg("ChangeSignatureRefactoring_duplicate_name"), &[&info.new_name]));
                doubled.insert(info.new_name.clone());
            } else {
                found.insert(info.new_name.clone());
            }
        }
    }

    /// `checkVarargs()` for the method itself.
    fn check_varargs(&self) -> Status {
        let infos = self.not_deleted_infos();
        for (i, info) in infos.iter().enumerate() {
            if info.is_old_varargs() && !info.is_new_varargs() {
                return Status::fatal(messages::format(msg("ChangeSignatureRefactoring_cannot_convert_vararg"), &[&info.new_name]));
            }
            if i != infos.len() - 1 && info.is_new_varargs() {
                return Status::fatal(messages::format(msg("ChangeSignatureRefactoring_vararg_must_be_last"), &[&info.new_name]));
            }
        }
        Status::ok()
    }

    // ── Occurrences ─────────────────────────────────────────────────────────

    /// The declarations of the ripple methods (the method itself and the
    /// methods overriding it), each with its AST.
    async fn ripple_methods(&self, env: &Env<'_>) -> Vec<(Arc<Ast>, NodeId)> {
        let mut result = vec![(self.ast.clone(), self.method)];
        let decl = self.ast.node(self.method);
        let (Some(name), Ok(uri)) = (decl.child("name"), Url::parse(&self.ast.uri)) else { return result };
        if self.is_constructor {
            return result;
        }
        let binding = decl.binding();
        if binding.is_some_and(|b| b.modifiers() & (modifier::STATIC | modifier::PRIVATE) != 0) {
            return result;
        }
        let Some(locations) = crate::features::navigation::implementation(env.dispatcher, &uri, self.ast.position(name.start())).await else { return result };
        for location in locations {
            let Ok(target) = self.ast_for(env, location.uri.as_str()).await else { continue };
            let Some(offset) = target.offset_of(location.range.start) else { continue };
            let end = target.offset_of(location.range.end).unwrap_or(offset);
            let Some(found) = NodeFinder::perform(target.root(), offset, end.saturating_sub(offset)) else { continue };
            let method = if found.is(NodeKind::MethodDeclaration) {
                Some(found)
            } else {
                found.parent().filter(|p| p.is(NodeKind::MethodDeclaration) && found.location_is("name"))
            };
            if let Some(m) = method {
                if !result.iter().any(|(a, id)| a.uri == target.uri && *id == m.id) {
                    result.push((target.clone(), m.id));
                }
            }
        }
        result
    }

    async fn ast_for(&self, env: &Env<'_>, uri: &str) -> anyhow::Result<Arc<Ast>> {
        if uri == self.ast.uri {
            return Ok(self.ast.clone());
        }
        crate::semantic_ast::fetch(env.dispatcher, &Url::parse(uri)?).await
    }

    /// `findOccurrences`: the matched name nodes per unit.
    async fn find_occurrences(&self, env: &Env<'_>, ripple: &[(Arc<Ast>, NodeId)]) -> Vec<(Arc<Ast>, Vec<NodeId>)> {
        let mut groups: Vec<(Arc<Ast>, Vec<NodeId>)> = Vec::new();
        for (ast, id) in ripple {
            let method = ast.node(*id);
            let Some(name) = method.child("name") else { continue };
            let Ok(uri) = Url::parse(&ast.uri) else { continue };
            let Some(locations) = crate::features::navigation::references(env.dispatcher, &uri, ast.position(name.start()), true).await else { continue };
            for location in locations {
                let Ok(target) = self.ast_for(env, location.uri.as_str()).await else { continue };
                let (Some(start), Some(end)) = (target.offset_of(location.range.start), target.offset_of(location.range.end)) else { continue };
                let Some(node) = NodeFinder::perform(target.root(), start, end.saturating_sub(start)) else { continue };
                if node.parent().is_none() {
                    continue;
                }
                let slot = match groups.iter().position(|(a, _)| a.uri == target.uri) {
                    Some(i) => i,
                    None => {
                        groups.push((target.clone(), Vec::new()));
                        groups.len() - 1
                    }
                };
                if !groups[slot].1.contains(&node.id) {
                    groups[slot].1.push(node.id);
                }
            }
        }
        // The declarations of the ripple methods are always updated.
        for (ast, id) in ripple {
            let Some(name) = ast.node(*id).child("name") else { continue };
            let slot = match groups.iter().position(|(a, _)| a.uri == ast.uri) {
                Some(i) => i,
                None => {
                    groups.push((ast.clone(), Vec::new()));
                    groups.len() - 1
                }
            };
            if !groups[slot].1.contains(&name.id) {
                groups[slot].1.push(name.id);
            }
        }
        groups
    }

    /// `TypeContextChecker.checkAndResolveMethodTypes`: resolves the new types
    /// in the context of the changed method's unit.
    async fn resolve_types(&mut self, env: &Env<'_>) {
        let Ok(uri) = Url::parse(&self.ast.uri) else { return };
        let ctx = env.dispatcher.context_for(Some(&uri)).await;
        let types = crate::features::organize_imports::operation::search_types(env.dispatcher, &uri, &ctx).await;
        let ast = self.ast.clone();
        let decl = ast.node(self.method);
        let mut type_parameters: HashSet<String> = decl.list("typeParameters").iter().filter_map(|p| p.child("name").map(|n| n.identifier())).collect();
        for a in decl.ancestors() {
            type_parameters.extend(a.list("typeParameters").iter().filter_map(|p| p.child("name").map(|n| n.identifier())));
        }
        let resolver = Resolver { ast: &ast, types, type_parameters };
        let mut names: Vec<String> = self.not_deleted_infos().iter().map(|i| strip_ellipsis(&i.new_type).to_owned()).collect();
        names.push(self.return_type.clone());
        for name in names {
            let mut expr = TypeExpr::parse(&name);
            expr.resolve(&resolver);
            self.resolutions.insert(name, expr);
        }
    }

    // ── Final conditions and change ─────────────────────────────────────────

    /// `checkFinalConditions` + `createChange`: the changes of every unit.
    pub async fn create_changes(&mut self, env: &Env<'_>) -> Result<Changes, Status> {
        if self.is_signature_same_as_initial() {
            return Err(Status::fatal(msg("ChangeSignatureRefactoring_unchanged")));
        }
        let mut status = self.check_signature();
        if status.has_fatal_error() {
            return Err(status);
        }
        self.resolve_types(env).await;
        let ripple = self.ripple_methods(env).await;
        let occurrences = self.find_occurrences(env, &ripple).await;
        let mut units = Vec::new();
        let mut tracked = None;
        for (ast, nodes) in occurrences {
            let options = env.options(&ast.uri).await;
            let mut cu = CuRewrite::new(&ast, &options);
            let mut cu_status = Status::ok();
            let mut deferred = Vec::new();
            for id in nodes {
                let node = ast.node(id);
                match classify_occurrence(node) {
                    Occurrence::Declaration(decl) => {
                        let t = self.update_declaration(&mut cu, &ast, &options, decl, &mut cu_status);
                        if t.is_some() {
                            tracked = t;
                        }
                    }
                    other => deferred.push(other),
                }
            }
            for occurrence in deferred {
                self.update_occurrence(&mut cu, occurrence);
            }
            status.merge(cu_status);
            if cu.rewrite.has_changes() || cu.imports.has_recorded_changes() {
                units.push(cu.into_change());
            }
        }
        // The refactoring's own unit comes first (the rename position is computed in it).
        if let Some(i) = units.iter().position(|u| u.ast.uri == self.ast.uri) {
            units.swap(0, i);
        }
        Ok(Changes { units, tracked, status })
    }
}

// ─── Name checks ─────────────────────────────────────────────────────────────

/// `Checks.checkTempName` / `checkMethodName`: the message when `name` is not
/// an identifier.
fn identifier_problem(name: &str) -> Option<String> {
    let mut chars = name.chars();
    let valid = match chars.next() {
        Some(first) => super::naming::is_java_identifier_start(first) && chars.all(super::naming::is_java_identifier_part),
        None => false,
    };
    if !valid || crate::features::scanner::is_keyword(name) || matches!(name, "true" | "false" | "null") {
        return Some(format!("'{name}' is not a valid Java identifier"));
    }
    None
}

/// `ChangeSignatureProcessor.isValidExpression(string)`: a syntactically
/// plausible expression (balanced brackets and string literals).
pub fn is_valid_expression(s: &str) -> bool {
    if s.trim().is_empty() {
        return false;
    }
    let mut stack = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                let mut closed = false;
                while let Some(d) = chars.next() {
                    if d == '\\' {
                        chars.next();
                    } else if d == c {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return false;
                }
            }
            '(' | '[' | '{' => stack.push(c),
            ')' => {
                if stack.pop() != Some('(') {
                    return false;
                }
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return false;
                }
            }
            '}' => {
                if stack.pop() != Some('{') {
                    return false;
                }
            }
            ';' if stack.is_empty() => return false,
            _ => {}
        }
    }
    stack.is_empty()
}

/// `isValidVarargsExpression(string)`.
pub fn is_valid_varargs_expression(s: &str) -> bool {
    s.trim().is_empty() || s.split(',').all(|part| is_valid_expression(part)) || is_valid_expression(s)
}

// ─── Occurrence updates ──────────────────────────────────────────────────────

enum Occurrence<'a> {
    /// `DeclarationUpdate`.
    Declaration(Node<'a>),
    /// `ReferenceUpdate`: an invocation with arguments.
    Reference(Node<'a>),
    /// `DocReferenceUpdate`: a `MemberRef` or `MethodRef`.
    DocReference(Node<'a>),
    /// `ExpressionMethodRefUpdate`.
    ExpressionMethodRef(Node<'a>),
    /// Nothing to update.
    None,
}

/// `createOccurrenceUpdate(node, ..)` for a node found at a search match.
fn classify_occurrence(node: Node<'_>) -> Occurrence<'_> {
    use NodeKind::*;
    let invocation_with_arguments = |n: Node<'_>| matches!(n.kind(), MethodInvocation | SuperMethodInvocation | ConstructorInvocation | SuperConstructorInvocation | ClassInstanceCreation | EnumConstantDeclaration);
    let mut node = node;
    // BUG_89686: the match of an enum constant is its name.
    if node.is(SimpleName) && node.parent().is_some_and(|p| p.is(EnumConstantDeclaration)) {
        node = node.parent().unwrap();
    }
    if invocation_with_arguments(node) {
        return Occurrence::Reference(node);
    }
    if let Some(parent) = node.parent() {
        if node.is(SimpleName) && node.location_is("name") {
            match parent.kind() {
                MethodDeclaration => return Occurrence::Declaration(parent),
                MethodInvocation | SuperMethodInvocation => return Occurrence::Reference(parent),
                MethodRef | MemberRef => return Occurrence::DocReference(parent),
                ExpressionMethodReference => return Occurrence::ExpressionMethodRef(parent),
                _ => {}
            }
        }
        if node.is(MethodDeclaration) {
            return Occurrence::Declaration(node);
        }
        // `new A()`: the match is the type name.
        let cic = std::iter::once(node).chain(node.ancestors().take(3)).find(|n| n.is(ClassInstanceCreation));
        if let Some(cic) = cic {
            if cic.child("type").is_some_and(|t| t.is_ancestor_or_self_of(node)) {
                return Occurrence::Reference(cic);
            }
        }
        if node.is(SimpleName) && node.location_is("name") && parent.is(ExpressionMethodReference) {
            return Occurrence::ExpressionMethodRef(parent);
        }
    }
    Occurrence::None
}

/// `Invocations.getArgumentsProperty`.
fn arguments_property(invocation: Node<'_>) -> &'static str {
    if invocation.is(NodeKind::MethodRef) {
        "parameters"
    } else {
        "arguments"
    }
}

impl ChangeSignature {
    /// `AbstractSignatureProcessor.moveNode`.
    fn move_node(&self, rw: &mut ASTRewrite, node: NodeId) -> RNode {
        rw.create_move_target(node)
    }

    /// `reshuffleElements()`.
    fn reshuffle_elements(&self, cu: &mut CuRewrite, parent: Node<'_>, prop: &'static str, create: &mut dyn FnMut(&mut CuRewrite, &ParameterInfo, &[NodeId]) -> Option<RNode>) {
        if self.is_order_same_as_initial() {
            return;
        }
        let nodes: Vec<NodeId> = parent.list_ids(prop).to_vec();
        let mut new_nodes: Vec<RNode> = Vec::new();
        for info in &self.parameter_infos {
            let old_index = info.old_index;
            if info.is_deleted() {
                if old_index != self.old_vararg_index {
                    if let Some(n) = nodes.get(old_index as usize) {
                        cu.remover.register_removed_node(*n);
                    }
                } else {
                    for n in nodes.iter().skip(old_index as usize) {
                        cu.remover.register_removed_node(*n);
                    }
                }
            } else if info.is_added() {
                if let Some(n) = create(cu, info, &nodes) {
                    new_nodes.push(n);
                }
            } else if old_index != self.old_vararg_index {
                if let Some(n) = nodes.get(old_index as usize) {
                    new_nodes.push(self.move_node(&mut cu.rewrite, *n));
                }
            } else {
                for n in nodes.iter().skip(old_index as usize) {
                    new_nodes.push(self.move_node(&mut cu.rewrite, *n));
                }
            }
        }
        let rw = &mut cu.rewrite;
        let parent_r = RNode::Orig(parent.id);
        let common = nodes.len().min(new_nodes.len());
        for i in 0..common {
            rw.list_replace(parent_r, prop, RNode::Orig(nodes[i]), new_nodes[i]);
        }
        for n in &nodes[common..] {
            rw.list_remove(parent_r, prop, RNode::Orig(*n));
        }
        for n in &new_nodes[common..] {
            rw.list_insert_last(parent_r, prop, *n);
        }
    }

    /// `createNewTypeNode(newTypeName, newTypeBinding)`: the type as text, with
    /// the names that were resolved imported.
    fn create_new_type_node(&self, cu: &mut CuRewrite, type_name: &str, resolved: Option<&TypeExpr>, erasure: bool) -> RNode {
        let expr = match resolved {
            Some(r) => r.clone(),
            None => self.resolutions.get(type_name).cloned().unwrap_or_else(|| TypeExpr::parse(type_name)),
        };
        let text = expr.render(&mut cu.imports, erasure);
        cu.rewrite.create_string_placeholder(&text, NodeKind::SimpleType)
    }

    /// `createNewSingleVariableDeclaration(info)`.
    fn create_new_parameter(&self, cu: &mut CuRewrite, info: &ParameterInfo) -> RNode {
        let typ = self.create_new_type_node(cu, strip_ellipsis(&info.new_type), info.resolved.as_ref(), false);
        let rw = &mut cu.rewrite;
        let param = rw.new_node(NodeKind::SingleVariableDeclaration);
        rw.put_child(param, "type", typ);
        rw.put_simple(param, "varargs", if info.is_new_varargs() { "true" } else { "false" });
        let name = rw.new_simple_name(&info.new_name);
        rw.put_child(param, "name", name);
        param
    }

    /// The references of the parameter `param` in its method, including its
    /// declaration name (`TempOccurrenceAnalyzer(param, false)`).
    fn parameter_occurrences<'a>(&self, method: Node<'a>, param: Node<'a>, include_declaration: bool) -> Vec<Node<'a>> {
        let Some(binding) = param.child("name").and_then(|n| n.binding()) else { return Vec::new() };
        let mut result = Vec::new();
        for n in method.descendants() {
            if !n.is(NodeKind::SimpleName) || super::checks::is_inside_javadoc(n) {
                continue;
            }
            if n.binding().is_some_and(|b| b == binding) {
                let is_declaration = param.child("name").is_some_and(|d| d.id == n.id);
                if is_declaration && !include_declaration {
                    continue;
                }
                result.push(n);
            }
        }
        result
    }

    /// `DeclarationUpdate.updateNode()`. Returns the tracked node of the body
    /// updater.
    fn update_declaration(&self, cu: &mut CuRewrite, ast: &Arc<Ast>, options: &BTreeMap<String, String>, decl: Node<'_>, status: &mut Status) -> Option<RNode> {
        let parameters = decl.list("parameters");
        // changeParamguments
        for info in &self.parameter_infos {
            if info.is_added() || info.is_deleted() {
                continue;
            }
            let Some(param) = parameters.get(info.old_index as usize).copied() else { continue };
            if info.is_renamed() {
                let current = param.child("name").map(|n| n.identifier()).unwrap_or_default();
                if info.old_name == current {
                    for occurrence in self.parameter_occurrences(decl, param, true) {
                        cu.rewrite.set_simple(RNode::Orig(occurrence.id), "identifier", Some(&info.new_name));
                    }
                }
            }
            if info.is_type_name_changed() {
                cu.rewrite.set_simple(RNode::Orig(param.id), "varargs", Some(if info.is_new_varargs() { "true" } else { "false" }));
                if let Some(old) = param.child("type") {
                    let new = self.create_new_type_node(cu, strip_ellipsis(&info.new_type), info.resolved.as_ref(), false);
                    cu.rewrite.replace(RNode::Orig(old.id), Some(new));
                    cu.remover.register_removed_node(old.id);
                    cu.rewrite.add_tight_source_node(old.id);
                }
                for d in param.list("extraDimensions2") {
                    cu.rewrite.list_remove(RNode::Orig(param.id), "extraDimensions2", RNode::Orig(d.id));
                }
            }
        }
        if self.can_change_name_and_return_type() {
            self.change_method_name(cu, decl.child("name"));
            self.change_return_type(cu, decl);
        }
        if self.needs_visibility_update(decl) {
            set_modifiers(&mut cu.rewrite, RNode::Orig(decl.id), self.visibility, VISIBILITY_MODIFIERS & !self.visibility);
        }
        let mut create = |cu: &mut CuRewrite, info: &ParameterInfo, _nodes: &[NodeId]| -> Option<RNode> { Some(self.create_new_parameter(cu, info)) };
        self.reshuffle_elements(cu, decl, "parameters", &mut create);
        self.change_exceptions(cu, decl);
        self.change_javadoc_tags(cu, decl, options);
        self.check_if_deleted_parameters_used(decl, status);
        self.update_body(cu, ast, decl)
    }

    /// `changeMethodName()`.
    fn change_method_name(&self, cu: &mut CuRewrite, name: Option<Node<'_>>) {
        if self.is_method_name_same_as_initial() {
            return;
        }
        if let Some(name) = name {
            let new = cu.rewrite.new_simple_name(&self.method_name);
            cu.rewrite.replace(RNode::Orig(name.id), Some(new));
            cu.remover.register_removed_node(name.id);
            cu.rewrite.add_tight_source_node(name.id);
        }
    }

    fn change_return_type(&self, cu: &mut CuRewrite, decl: Node<'_>) {
        if self.is_return_type_same_as_initial() {
            return;
        }
        let Some(old) = decl.child("returnType2") else { return };
        let new = self.create_new_type_node(cu, &self.return_type, None, false);
        cu.rewrite.replace(RNode::Orig(old.id), Some(new));
        cu.remover.register_removed_node(old.id);
        cu.rewrite.add_tight_source_node(old.id);
        for d in decl.list("extraDimensions2") {
            cu.rewrite.list_remove(RNode::Orig(decl.id), "extraDimensions2", RNode::Orig(d.id));
        }
    }

    fn needs_visibility_update(&self, decl: Node<'_>) -> bool {
        if self.is_visibility_same_as_initial() {
            return false;
        }
        if is_higher_visibility(self.visibility, self.old_visibility) {
            is_higher_visibility(self.visibility, visibility_code(decl))
        } else {
            is_higher_visibility(visibility_code(decl), self.visibility)
        }
    }

    /// `changeExceptions()`.
    fn change_exceptions(&self, cu: &mut CuRewrite, decl: Node<'_>) {
        let thrown = decl.list("thrownExceptionTypes");
        let decl_r = RNode::Orig(decl.id);
        for info in &self.exception_infos {
            if info.is_old() {
                continue;
            }
            if info.is_deleted() {
                for current in &thrown {
                    let Some(binding) = current.type_binding().or_else(|| current.binding()) else { continue };
                    if binding.qualified_name() == info.fqn || info.simple_name == binding.name() {
                        cu.rewrite.list_remove(decl_r, "thrownExceptionTypes", RNode::Orig(current.id));
                        cu.remover.register_removed_node(current.id);
                    }
                }
            } else {
                let exists = thrown.iter().any(|t| t.type_binding().or_else(|| t.binding()).is_some_and(|b| b.qualified_name() == info.fqn));
                if exists {
                    continue;
                }
                let imported = cu.imports.add_import(&info.fqn, &DefaultContext);
                cu.remover.register_added_import(&imported);
                let node = cu.rewrite.create_string_placeholder(&imported, NodeKind::SimpleType);
                cu.rewrite.list_insert_last(decl_r, "thrownExceptionTypes", node);
            }
        }
    }

    /// `checkIfDeletedParametersUsed()`.
    fn check_if_deleted_parameters_used(&self, decl: Node<'_>, status: &mut Status) {
        let parameters = decl.list("parameters");
        for info in self.parameter_infos.iter().filter(|i| i.is_deleted()) {
            let Some(param) = parameters.get(info.old_index as usize).copied() else { continue };
            if !self.parameter_occurrences(decl, param, false).is_empty() {
                let type_name = enclosing_type_chain(decl).and_then(|c| c.last().cloned()).unwrap_or_default();
                let name = param.child("name").map(|n| n.identifier()).unwrap_or_default();
                status.add_error(messages::format(msg("ChangeSignatureRefactoring_parameter_used"), &[&name, &self.old_method_name, &type_name]));
            }
        }
    }

    /// `fBodyUpdater.updateBody(methodDeclaration, cuRewrite, result)`.
    fn update_body(&self, cu: &mut CuRewrite, ast: &Arc<Ast>, _decl: Node<'_>) -> Option<RNode> {
        let Some(BodyUpdater::ReplaceExpression { uri, start, length, name }) = &self.body_updater else { return None };
        if ast.uri != *uri {
            return None;
        }
        let expression = NodeFinder::perform(ast.root(), *start, *length)?;
        let new = cu.rewrite.new_simple_name(name);
        let target = match expression.parent() {
            Some(p) if p.is(NodeKind::ParenthesizedExpression) => p,
            _ => expression,
        };
        cu.rewrite.replace(RNode::Orig(target.id), Some(new));
        Some(new)
    }

    // ── Javadoc ─────────────────────────────────────────────────────────────

    /// `changeJavadocTags()`.
    fn change_javadoc_tags(&self, cu: &mut CuRewrite, decl: Node<'_>, options: &BTreeMap<String, String>) {
        use crate::correction::javadoc_tags::{new_tag, text};
        let Some(javadoc) = decl.child("javadoc") else { return };
        let Some(method_binding) = decl.binding() else { return };
        if super::scope::binding_of_parent_type(decl).is_none() {
            return;
        }
        let is_top_of_ripple = crate::correction::javadoc_tags::find_overridden_method(method_binding, false).is_none();
        let todo = options.get("org.eclipse.jdt.core.compiler.taskTags").and_then(|s| s.split(',').next()).filter(|s| !s.is_empty()).map(str::to_owned);
        let doc = RNode::Orig(javadoc.id);
        let tags_of = |rw: &ASTRewrite| rw.list_rewritten(doc, "tags");
        let tag_name = |rw: &ASTRewrite, t: RNode| rw.new_value(t, "tagName").simple().map(str::to_owned);
        let insert = |rw: &mut ASTRewrite, tag: RNode, previous: Option<RNode>| match previous {
            None => rw.list_insert_first(doc, "tags", tag),
            Some(p) => rw.list_insert_after(doc, "tags", tag, p),
        };

        if !self.is_return_type_same_as_initial() {
            let tags = tags_of(&cu.rewrite);
            if self.return_type == "void" {
                for t in tags {
                    if tag_name(&cu.rewrite, t).as_deref() == Some("@return") {
                        cu.rewrite.remove(t);
                        if let RNode::Orig(id) = t {
                            cu.remover.register_removed_node(id);
                        }
                    }
                }
            } else if is_top_of_ripple && self.old_return_type == "void" {
                let mut fragments = Vec::new();
                if let Some(todo) = &todo {
                    fragments.push(text(&mut cu.rewrite, todo));
                } else {
                    fragments.push(text(&mut cu.rewrite, ""));
                }
                let return_node = new_tag(&mut cu.rewrite, "@return", fragments);
                let previous = find_tag_element_to_insert_after(&cu.rewrite, &tags, "@return");
                insert(&mut cu.rewrite, return_node, previous);
            }
        }

        let mut tags = tags_of(&cu.rewrite);
        if !self.are_names_same_as_initial() || !self.is_order_same_as_initial() {
            let mut param_tags: Vec<RNode> = Vec::new();
            for tag in tags.clone() {
                if tag_name(&cu.rewrite, tag).as_deref() != Some("@param") {
                    continue;
                }
                let fragments = cu.rewrite.new_value(tag, "fragments").list();
                let Some(first) = fragments.first().copied() else { continue };
                if cu.rewrite.kind(first) != NodeKind::SimpleName {
                    continue;
                }
                let identifier = cu.rewrite.new_value(first, "identifier").simple().unwrap_or("").to_owned();
                let mut removed = false;
                for info in &self.parameter_infos {
                    if identifier == info.old_name {
                        if info.is_deleted() {
                            cu.rewrite.remove(tag);
                            if let RNode::Orig(id) = tag {
                                cu.remover.register_removed_node(id);
                            }
                            removed = true;
                        } else if info.is_renamed() {
                            let new_name = cu.rewrite.new_simple_name(&info.new_name);
                            cu.rewrite.replace(first, Some(new_name));
                            if let RNode::Orig(id) = tag {
                                cu.remover.register_removed_node(id);
                            }
                        }
                        break;
                    }
                }
                if !removed {
                    param_tags.push(tag);
                }
            }
            tags = tags_of(&cu.rewrite);
            if !self.is_order_same_as_initial() {
                let mut previous = find_tag_element_to_insert_after(&cu.rewrite, &tags, "@param");
                let mut first = true;
                for info in &self.parameter_infos {
                    if info.is_added() {
                        first = false;
                        if !is_top_of_ripple {
                            continue;
                        }
                        let name = cu.rewrite.new_simple_name(&info.new_name);
                        let mut fragments = vec![name];
                        if let Some(todo) = &todo {
                            fragments.push(text(&mut cu.rewrite, todo));
                        } else {
                            fragments.push(text(&mut cu.rewrite, ""));
                        }
                        let param_node = new_tag(&mut cu.rewrite, "@param", fragments);
                        insert(&mut cu.rewrite, param_node, previous);
                        previous = Some(param_node);
                    } else {
                        let mut i = 0;
                        while i < param_tags.len() {
                            let tag = param_tags[i];
                            // `tag.fragments().get(0)`: the original fragment, not the renamed one
                            let fragments = cu.rewrite.original_value(tag, "fragments").list();
                            let identifier = fragments.first().map(|f| rewrite_name_text(&cu.rewrite, *f)).unwrap_or_default();
                            if info.old_name == identifier {
                                param_tags.remove(i);
                                if first {
                                    previous = Some(tag);
                                } else if let RNode::Orig(id) = tag {
                                    let moved = cu.rewrite.create_move_target(id);
                                    cu.rewrite.remove(tag);
                                    insert(&mut cu.rewrite, moved, previous);
                                    previous = Some(moved);
                                }
                                first = false;
                                continue;
                            }
                            first = false;
                            i += 1;
                        }
                    }
                }
                // params with bad names
                for tag in param_tags {
                    if let RNode::Orig(id) = tag {
                        let moved = cu.rewrite.create_move_target(id);
                        cu.rewrite.remove(tag);
                        insert(&mut cu.rewrite, moved, previous);
                        previous = Some(moved);
                    }
                }
            }
            tags = tags_of(&cu.rewrite);
        }

        if !self.are_exceptions_same_as_initial() {
            let mut exception_tags: Vec<RNode> = Vec::new();
            for tag in tags.clone() {
                let name = tag_name(&cu.rewrite, tag);
                if !matches!(name.as_deref(), Some("@throws") | Some("@exception")) {
                    continue;
                }
                let fragments = cu.rewrite.new_value(tag, "fragments").list();
                let Some(first) = fragments.first().copied() else { continue };
                if !cu.rewrite.kind(first).is_name() {
                    continue;
                }
                let tag_type = rewrite_name_text(&cu.rewrite, first);
                let mut deleted = false;
                for info in &self.exception_infos {
                    if info.is_deleted() && exception_name_matches(&tag_type, info) {
                        cu.rewrite.remove(tag);
                        if let RNode::Orig(id) = tag {
                            cu.remover.register_removed_node(id);
                        }
                        deleted = true;
                        break;
                    }
                }
                if !deleted {
                    exception_tags.push(tag);
                }
            }
            tags = tags_of(&cu.rewrite);
            let mut previous = find_tag_element_to_insert_after(&cu.rewrite, &tags, "@throws");
            for info in &self.exception_infos {
                if info.is_added() {
                    if !is_top_of_ripple {
                        continue;
                    }
                    let name = cu.rewrite.new_simple_name(&info.simple_name);
                    let mut fragments = vec![name];
                    if let Some(todo) = &todo {
                        fragments.push(text(&mut cu.rewrite, todo));
                    } else {
                        fragments.push(text(&mut cu.rewrite, ""));
                    }
                    let node = new_tag(&mut cu.rewrite, "@throws", fragments);
                    insert(&mut cu.rewrite, node, previous);
                    previous = Some(node);
                } else {
                    let mut i = 0;
                    while i < exception_tags.len() {
                        let tag = exception_tags[i];
                        let first = cu.rewrite.original_value(tag, "fragments").list().first().copied();
                        let matches = first.is_some_and(|f| exception_name_matches(&rewrite_name_text(&cu.rewrite, f), info));
                        if matches {
                            exception_tags.remove(i);
                            if let RNode::Orig(id) = tag {
                                let moved = cu.rewrite.create_move_target(id);
                                cu.rewrite.remove(tag);
                                insert(&mut cu.rewrite, moved, previous);
                                previous = Some(moved);
                            }
                            continue;
                        }
                        i += 1;
                    }
                }
            }
            // exceptions with bad names
            for tag in exception_tags {
                if let RNode::Orig(id) = tag {
                    let moved = cu.rewrite.create_move_target(id);
                    cu.rewrite.remove(tag);
                    insert(&mut cu.rewrite, moved, previous);
                    previous = Some(moved);
                }
            }
        }
    }

    // ── Other occurrences ───────────────────────────────────────────────────

    fn update_occurrence(&self, cu: &mut CuRewrite, occurrence: Occurrence<'_>) {
        match occurrence {
            Occurrence::Reference(invocation) => self.update_reference(cu, invocation),
            Occurrence::DocReference(reference) => self.update_doc_reference(cu, reference),
            Occurrence::ExpressionMethodRef(reference) => {
                if self.can_change_name_and_return_type() {
                    self.change_method_name(cu, reference.child("name"));
                }
            }
            Occurrence::Declaration(_) | Occurrence::None => {}
        }
    }

    /// `ReferenceUpdate.updateNode()`.
    fn update_reference(&self, cu: &mut CuRewrite, invocation: Node<'_>) {
        let recursive = is_recursive_reference(invocation);
        let mut create = |cu: &mut CuRewrite, info: &ParameterInfo, _nodes: &[NodeId]| -> Option<RNode> {
            if recursive {
                return Some(cu.rewrite.create_string_placeholder(&info.new_name, NodeKind::MethodInvocation));
            }
            if info.is_new_varargs() && info.default_value.trim().is_empty() {
                return None;
            }
            Some(cu.rewrite.create_string_placeholder(&info.default_value, NodeKind::MethodInvocation))
        };
        self.reshuffle_elements(cu, invocation, arguments_property(invocation), &mut create);
        if matches!(invocation.kind(), NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation) {
            self.change_method_name(cu, invocation.child("name"));
        }
    }

    /// `DocReferenceUpdate.updateNode()`.
    fn update_doc_reference(&self, cu: &mut CuRewrite, reference: Node<'_>) {
        if reference.is(NodeKind::MethodRef) {
            let parameters = reference.list("parameters");
            for info in &self.parameter_infos {
                if info.is_added() || info.is_deleted() {
                    continue;
                }
                let Some(param) = parameters.get(info.old_index as usize).copied() else { continue };
                if info.is_renamed() {
                    if let Some(name) = param.child("name") {
                        cu.rewrite.set_simple(RNode::Orig(name.id), "identifier", Some(&info.new_name));
                    }
                }
                if info.is_type_name_changed() {
                    if let Some(old) = param.child("type") {
                        let new = self.create_new_type_node(cu, strip_ellipsis(&info.new_type), info.resolved.as_ref(), true);
                        cu.rewrite.replace(RNode::Orig(old.id), Some(new));
                        cu.remover.register_removed_node(old.id);
                    }
                    cu.rewrite.set_simple(RNode::Orig(param.id), "varargs", Some(if info.is_new_varargs() { "true" } else { "false" }));
                }
            }
            let named = parameters.first().is_some_and(|p| p.child("name").is_some());
            let mut create = |cu: &mut CuRewrite, info: &ParameterInfo, _nodes: &[NodeId]| -> Option<RNode> {
                let typ = self.create_new_type_node(cu, strip_ellipsis(&info.new_type), info.resolved.as_ref(), true);
                let rw = &mut cu.rewrite;
                let param = rw.new_node(NodeKind::MethodRefParameter);
                rw.put_child(param, "type", typ);
                rw.put_simple(param, "varargs", if info.is_new_varargs() { "true" } else { "false" });
                if named {
                    let name = rw.new_simple_name(&info.new_name);
                    rw.put_child(param, "name", name);
                }
                Some(param)
            };
            self.reshuffle_elements(cu, reference, "parameters", &mut create);
        }
        if self.can_change_name_and_return_type() {
            self.change_method_name(cu, reference.child("name"));
        }
    }
}

/// `ReferenceUpdate.isRecursiveReference()`.
fn is_recursive_reference(invocation: Node<'_>) -> bool {
    let Some(enclosing) = invocation.ancestors().find(|a| a.is(NodeKind::MethodDeclaration)) else { return false };
    let (Some(enclosing_binding), Some(called)) = (enclosing.binding(), invocation.method_binding()) else { return false };
    match invocation.kind() {
        NodeKind::SuperMethodInvocation => is_same_method(called, enclosing_binding),
        NodeKind::SuperConstructorInvocation | NodeKind::EnumConstantDeclaration => false,
        _ => enclosing_binding.key() == called.key(),
    }
}

/// `ReferenceUpdate.isSameMethod(m1, m2)`.
fn is_same_method(m1: BindingRef<'_>, m2: BindingRef<'_>) -> bool {
    if m1.is_constructor() {
        if !m2.is_constructor() {
            return false;
        }
    } else if m1.name() != m2.name() {
        return false;
    }
    let (p1, p2) = (m1.parameter_types(), m2.parameter_types());
    p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(a, b)| a.erasure().unwrap_or(*a).key() == b.erasure().unwrap_or(*b).key())
}

/// The text of a (qualified) name node of the rewrite or the original AST.
fn rewrite_name_text(rw: &ASTRewrite, name: RNode) -> String {
    match name {
        RNode::Orig(id) => rw.ast.node(id).identifier(),
        RNode::New(_) => {
            if rw.kind(name) == NodeKind::QualifiedName {
                let q = rw.new_value(name, "qualifier").node().map(|q| rewrite_name_text(rw, q)).unwrap_or_default();
                let n = rw.new_value(name, "name").node().map(|n| rewrite_name_text(rw, n)).unwrap_or_default();
                format!("{q}.{n}")
            } else {
                rw.new_value(name, "identifier").simple().unwrap_or("").to_owned()
            }
        }
    }
}

fn exception_name_matches(tag_type: &str, info: &ExceptionInfo) -> bool {
    tag_type == info.fqn || tag_type == info.simple_name || tag_type.rsplit('.').next() == Some(info.simple_name.as_str())
}

/// `JavadocUtil.findTagElementToInsertAfter(tags, tagName)`.
fn find_tag_element_to_insert_after(rw: &ASTRewrite, tags: &[RNode], tag_name: &str) -> Option<RNode> {
    const ORDER: [&str; 13] = ["@author", "@version", "@param", "@return", "@throws", "@exception", "@see", "@since", "@serial", "@serialField", "@serialData", "@deprecated", "@value"];
    let goal = ORDER.iter().position(|t| *t == tag_name)?;
    for (i, tag) in tags.iter().enumerate() {
        let name = rw.new_value(*tag, "tagName").simple().map(str::to_owned);
        let ordinal = name.and_then(|n| ORDER.iter().position(|t| *t == n)).map_or(-1i32, |o| o as i32);
        if ordinal >= goal as i32 {
            return if i == 0 { None } else { Some(tags[i - 1]) };
        }
    }
    tags.last().copied()
}

// ─── ChangeSignatureHandler / ChangeSignatureInfoHandler ─────────────────────

/// `ChangeSignatureHandler.MethodParameter`.
#[derive(Clone, Debug)]
pub struct MethodParameter {
    pub type_name: String,
    pub name: String,
    pub default_value: String,
    pub original_index: i64,
}

/// `ChangeSignatureHandler.MethodException`.
#[derive(Clone, Debug)]
pub struct MethodException {
    pub type_name: String,
    pub type_handle_identifier: Option<String>,
}

/// `JSONUtility.toModel`: a JSON value or a JSON-encoded string.
pub fn to_model(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| v.clone()),
        other => other.clone(),
    }
}

pub fn parse_parameters(v: &Value) -> Vec<MethodParameter> {
    to_model(v)
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| MethodParameter {
                    type_name: p["type"].as_str().unwrap_or("").to_owned(),
                    name: p["name"].as_str().unwrap_or("").to_owned(),
                    default_value: p["defaultValue"].as_str().unwrap_or("").to_owned(),
                    original_index: p["originalIndex"].as_f64().map(|n| n as i64).unwrap_or(INDEX_FOR_ADDED as i64),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_exceptions(v: &Value) -> Vec<MethodException> {
    to_model(v)
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| MethodException { type_name: e["type"].as_str().unwrap_or("").to_owned(), type_handle_identifier: e["typeHandleIdentifier"].as_str().map(str::to_owned) })
                .collect()
        })
        .unwrap_or_default()
}

/// `CodeActionUtility.inferASTNode(coveringNode, MethodDeclaration.class)`.
pub fn infer_method_declaration<'a>(covering: Node<'a>) -> Option<Node<'a>> {
    let mut node = Some(covering);
    while let Some(n) = node {
        if n.is(NodeKind::MethodDeclaration) {
            return Some(n);
        }
        if n.kind().is_statement() || n.kind().is_body_declaration() {
            return None;
        }
        node = n.parent();
    }
    None
}

/// `RefactoringAvailabilityTesterCore.isChangeSignatureAvailable(method)`.
pub fn is_change_signature_available(decl: Node<'_>) -> bool {
    decl.parent().is_some_and(|p| p.kind().is_abstract_type_declaration() && !p.is(NodeKind::AnnotationTypeDeclaration))
        && decl.binding().is_some()
}

/// `ChangeSignatureInfoHandler.getChangeSignatureInfo(params)`.
pub async fn get_change_signature_info(env: &Env<'_>, params: Value) -> Option<Value> {
    let action: tower_lsp::lsp_types::CodeActionParams = serde_json::from_value(params).ok()?;
    let ast = crate::semantic_ast::fetch(env.dispatcher, &action.text_document.uri).await.ok()?;
    let start = ast.offset_of(action.range.start)?;
    let end = ast.offset_of(action.range.end).unwrap_or(start);
    let covering = NodeFinder::new(ast.root(), start, end.saturating_sub(start)).covering?;
    let decl = infer_method_declaration(covering)?;
    decl.binding()?;
    if !is_change_signature_available(decl) {
        return Some(error_info(CANNOT_CHANGE_SIGNATURE));
    }
    let handle = method_handle(env, &ast, decl);
    match ChangeSignature::create(env, &ast, decl).await {
        Ok(processor) => {
            let parameters: Vec<Value> = processor
                .parameter_infos
                .iter()
                .map(|i| json!({ "type": i.old_type, "name": i.old_name, "defaultValue": if i.default_value.is_empty() { json!("") } else { json!(i.default_value) }, "originalIndex": i.old_index }))
                .collect();
            let exceptions: Vec<Value> = processor.exception_infos.iter().map(|e| json!({ "type": e.fqn, "typeHandleIdentifier": e.handle })).collect();
            Some(json!({
                "methodIdentifier": handle,
                "modifier": visibility_string(processor.visibility),
                "returnType": processor.return_type,
                "methodName": processor.old_method_name,
                "parameters": parameters,
                "exceptions": exceptions,
            }))
        }
        Err(status) => {
            let text = status.entry_with_highest_severity().map(|e| e.message.clone()).unwrap_or_default();
            Some(error_info(&format!("{CANNOT_CHANGE_SIGNATURE}{text}")))
        }
    }
}

fn error_info(message: &str) -> Value {
    json!({ "errorMessage": message })
}

/// Finds the method declaration `handle` names in `ast`.
fn find_method_by_handle<'a>(env: &Env<'_>, ast: &'a Ast, handle: &str) -> Option<Node<'a>> {
    ast.all_nodes().filter(|n| n.is(NodeKind::MethodDeclaration)).find(|n| method_handle(env, ast, *n).as_deref() == Some(handle))
}

/// Finds the types matching the simple name `name` in the search scope.
async fn find_types_by_simple_name(env: &Env<'_>, ast: &Ast, name: &str) -> Vec<String> {
    let Ok(uri) = Url::parse(&ast.uri) else { return Vec::new() };
    let ctx = env.dispatcher.context_for(Some(&uri)).await;
    let types = crate::features::organize_imports::operation::search_types(env.dispatcher, &uri, &ctx).await;
    let mut found: Vec<String> = Vec::new();
    for t in types.entries() {
        if t.name == name && t.enclosing.is_empty() && t.modifiers & 0x1 != 0 {
            let fqn = if t.package.is_empty() { t.name.clone() } else { format!("{}.{}", t.package, t.name) };
            if !found.contains(&fqn) {
                found.push(fqn);
            }
        }
    }
    found
}

/// `ChangeSignatureHandler.getChangeSignatureRefactoring(..)` followed by
/// `createChange`. The error is the message `showMessage` would carry.
#[allow(clippy::too_many_arguments)]
pub async fn change_signature_changes(
    env: &Env<'_>,
    ast: &Arc<Ast>,
    handle: &str,
    is_delegate: bool,
    method_name: &str,
    modifier: &str,
    return_type: &str,
    parameters: &[MethodParameter],
    exceptions: &[MethodException],
) -> Result<Vec<CuChange>, String> {
    let decl = find_method_by_handle(env, ast, handle).ok_or_else(String::new)?;
    let mut processor = match ChangeSignature::create(env, ast, decl).await {
        Ok(p) => p,
        Err(status) => return Err(status.entry_with_highest_severity().map(|e| e.message.clone()).unwrap_or_default()),
    };
    processor.method_name = method_name.to_owned();
    processor.visibility = visibility_from_string(modifier);
    processor.return_type = return_type.to_owned();
    processor.delegate_updating = is_delegate;

    let old = std::mem::take(&mut processor.parameter_infos);
    let mut new_infos: Vec<ParameterInfo> = Vec::new();
    for param in parameters {
        if param.original_index != INDEX_FOR_ADDED as i64 && (param.original_index as usize) < old.len() && param.original_index >= 0 {
            let mut info = old[param.original_index as usize].clone();
            info.new_type = param.type_name.clone();
            info.new_name = param.name.clone();
            new_infos.push(info);
        } else {
            new_infos.push(ParameterInfo::added(&param.type_name, &param.name, &param.default_value));
        }
    }
    let mut infos: Vec<ParameterInfo> = old.into_iter().filter(|o| !new_infos.iter().any(|n| n.old_index == o.old_index && !n.is_added())).collect();
    for info in &mut infos {
        info.deleted = true;
    }
    infos.extend(new_infos);
    processor.parameter_infos = infos;

    let old_exceptions = processor.exception_infos.clone();
    let mut new_exceptions: Vec<ExceptionInfo> = Vec::new();
    for (index, exception) in exceptions.iter().enumerate() {
        if exception.type_handle_identifier.is_some() && (index >= old_exceptions.len() || old_exceptions[index].fqn == exception.type_name) {
            new_exceptions.push(ExceptionInfo::new(ExceptionKind::Added, &exception.type_name, exception.type_handle_identifier.clone()));
            continue;
        }
        let mut fqn: Option<String> = None;
        if exception.type_name == "Exception" {
            fqn = Some("java.lang.Exception".to_owned());
        }
        if fqn.is_none() && exception.type_name.contains('.') {
            fqn = Some(exception.type_name.clone());
        }
        if fqn.is_none() {
            // possible match types in the existing imports
            for import in ast.root().list("imports") {
                let Some(name) = import.child("name").map(|n| n.identifier()) else { continue };
                if !import.flag("static") && !import.flag("onDemand") && name.rsplit('.').next() == Some(exception.type_name.as_str()) {
                    fqn = Some(name);
                    break;
                }
            }
        }
        if fqn.is_none() {
            let found = find_types_by_simple_name(env, ast, &exception.type_name).await;
            if found.len() == 1 {
                fqn = found.into_iter().next();
            } else {
                return Err(format!("Ambigious exception types are found for {}, please use fully qualified name instead.", exception.type_name));
            }
        }
        if let Some(fqn) = fqn {
            new_exceptions.push(ExceptionInfo::new(ExceptionKind::Added, &fqn, None));
        }
    }
    for old in &mut processor.exception_infos {
        if !new_exceptions.iter().any(|n| n.fqn == old.fqn) {
            old.kind = ExceptionKind::Deleted;
        }
    }
    for new in new_exceptions {
        if !processor.exception_infos.iter().any(|o| o.fqn == new.fqn) {
            processor.exception_infos.push(new);
        }
    }

    match processor.create_changes(env).await {
        Ok(changes) if !changes.status.has_fatal_error() => Ok(changes.units),
        Ok(changes) => Err(changes.status.entry_with_highest_severity().map(|e| e.message.clone()).unwrap_or_default()),
        Err(status) => Err(status.entry_with_highest_severity().map(|e| e.message.clone()).unwrap_or_default()),
    }
}

/// `RefactorProposalUtility.getChangeSignatureProposal`.
pub fn change_signature_proposal(ctx: &crate::correction::Context, params: &tower_lsp::lsp_types::CodeActionParams) -> Option<crate::correction::Proposal> {
    let covering = ctx.covering_node()?;
    let decl = infer_method_declaration(covering)?;
    decl.binding()?;
    if !is_change_signature_available(decl) {
        return None;
    }
    let name = decl.child("name")?.identifier();
    let label = messages::format(messages::ls_refactoring("ChangeSignatureRefactoring_change_signature_for"), &[&name]);
    Some(crate::correction::Proposal::command(
        label,
        "refactor.change.signature",
        crate::correction::relevance::CHANGE_METHOD_SIGNATURE,
        "java.action.applyRefactoringCommand",
        vec![json!("changeSignature"), serde_json::to_value(params).ok()?],
    ))
}

#[allow(dead_code)]
fn position_of(ast: &Ast, offset: usize) -> Position {
    ast.position(offset)
}

/// `GetRefactorEditHandler` `changeSignature`: the workspace edit of the
/// refactoring described by `commandArguments`.
pub async fn get_refactor_edit(env: &Env<'_>, ast: &Arc<Ast>, arguments: &[Value]) -> Option<Value> {
    if arguments.len() != 8 {
        return None;
    }
    let handle = to_model(&arguments[0]).as_str()?.to_owned();
    let is_delegate = to_model(&arguments[1]).as_bool().unwrap_or(false);
    let method_name = to_model(&arguments[2]).as_str()?.to_owned();
    let modifier = to_model(&arguments[3]).as_str()?.to_owned();
    let return_type = to_model(&arguments[4]).as_str()?.to_owned();
    let parameters = parse_parameters(&arguments[5]);
    let exceptions = parse_exceptions(&arguments[6]);
    let units = change_signature_changes(env, ast, &handle, is_delegate, &method_name, &modifier, &return_type, &parameters, &exceptions).await.ok()?;
    let mut change = crate::correction::Change::Cu(units);
    let edit = crate::correction::edit::to_workspace_edit(env, &mut change).await.ok()?;
    let mut edit = serde_json::to_value(edit).ok()?;
    // A preview request to a client with change annotation support: every edit carries the
    // annotation, which asks the user to confirm the change.
    let preview = to_model(&arguments[7]).as_bool().unwrap_or(false);
    if preview && crate::features::client_caps::change_annotations() {
        annotate_edit(&mut edit);
    }
    Some(json!({ "edit": edit }))
}

/// `ChangeSignatureHandler.CHANGE_SIGNATURE_ANNOTATION_ID`.
const CHANGE_SIGNATURE_ANNOTATION_ID: &str = "java.refactor.ChangeSignature";

/// `ChangeUtil.convertToWorkspaceEdit(change, annotationId)` plus the `needsConfirmation`
/// change annotation of `GetRefactorEditHandler`.
fn annotate_edit(edit: &mut Value) {
    if let Some(changes) = edit.get_mut("documentChanges").and_then(Value::as_array_mut) {
        for change in changes {
            if let Some(edits) = change.get_mut("edits").and_then(Value::as_array_mut) {
                for text_edit in edits {
                    text_edit["annotationId"] = json!(CHANGE_SIGNATURE_ANNOTATION_ID);
                }
            } else if change.get("kind").is_some() {
                change["annotationId"] = json!(CHANGE_SIGNATURE_ANNOTATION_ID);
            }
        }
    }
    edit["changeAnnotations"] = json!({ CHANGE_SIGNATURE_ANNOTATION_ID: { "label": "", "needsConfirmation": true } });
}
