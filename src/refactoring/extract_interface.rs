//! Port of jdt.ls `ExtractInterfaceHandler` and JDT's `ExtractInterfaceProcessor`
//! (`Extract interface...`, `java/checkExtractInterfaceStatus` and the
//! `extractInterface` command of `java/getRefactorEdit`).

mod constraints;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};
use tower_lsp::lsp_types::{CodeActionParams, Url};

use self::constraints::{erasure_key, Model, Occurrence};
use super::change_signature::{enclosing_type_chain, method_handle, package_name, to_model, type_string};
use super::extract_temp::{import_context, CuRewrite};
use super::move_handler::{assemble, cu_ops, package_destinations, Op, DEFAULT_PACKAGE_DISPLAYNAME};
use super::move_static::trim_indentation;
use super::msg;
use crate::analysis::dispatcher::RequestContext;
use crate::correction::edit::{cu_tree, Env};
use crate::correction::messages;
use crate::correction::modifier_corrections::{find_declaring_node, set_all_modifiers};
use crate::correction::null_annotations::annotation_name;
use crate::features::organize_imports::operation::{declaration_import_references, search_types};
use crate::rewrite::formatter::{rewrite_with_bridge, K_COMPILATION_UNIT};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLookup};
use crate::rewrite::text_edit::EditKind;
use crate::rewrite::{indent, ASTRewrite, RNode};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::resolve::normalized_node;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

type Options = BTreeMap<String, String>;

/// `IProblem.Syntax`.
const SYNTAX: i32 = 0x4000_0000;

// ─── Extractable members ─────────────────────────────────────────────────────

/// `ICompilationUnit.findPrimaryType()`.
fn primary_type(ast: &Ast) -> Option<Node<'_>> {
    let file = crate::project::uri_to_path(&Url::parse(&ast.uri).ok()?)?;
    let name = file.file_stem()?.to_str()?.to_owned();
    ast.root().list("types").into_iter().find(|t| t.child("name").is_some_and(|n| n.identifier() == name))
}

/// `Checks.checkIfCuBroken`: whether the unit has syntax errors.
fn is_broken(ast: &Ast) -> bool {
    ast.problems.iter().any(|p| p.is_error && p.id & SYNTAX != 0)
}

/// A method, or the fragment of a field.
#[derive(Clone, Copy)]
struct Member<'a> {
    declaration: Node<'a>,
    fragment: Option<Node<'a>>,
}

impl Member<'_> {
    fn name(&self) -> String {
        self.fragment.unwrap_or(self.declaration).child("name").map(|n| n.identifier()).unwrap_or_default()
    }

    fn handle(&self, env: &Env<'_>) -> Option<String> {
        let Some(fragment) = self.fragment else { return method_handle(env, self.declaration.ast, self.declaration) };
        let ast = fragment.ast;
        let chain = enclosing_type_chain(fragment)?;
        let elem = crate::features::semantic::Elem {
            kind: "field".to_owned(),
            name: self.name(),
            from_source: true,
            uri: Some(ast.uri.clone()),
            package_name: Some(package_name(ast)),
            type_chain: chain,
            ..Default::default()
        };
        let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
        let project = crate::features::java_element::project_of(&ws, Some(&ast.uri));
        Some(crate::features::java_element::handle_identifier(&elem, &ws, &project))
    }
}

/// `ExtractInterfaceProcessor.getExtractableMembers()`, in source order.
fn extractable_members(typ: Node<'_>) -> Vec<Member<'_>> {
    let interface = typ.is(NodeKind::AnnotationTypeDeclaration) || typ.flag("interface");
    let mut out = Vec::new();
    for declaration in typ.list("bodyDeclarations") {
        let flags = declaration.modifiers();
        let has = |flag: i32| flags & flag != 0;
        let public = has(modifier::PUBLIC) || interface && !has(modifier::PRIVATE);
        match declaration.kind() {
            NodeKind::MethodDeclaration if public && !has(modifier::STATIC) && !declaration.flag("constructor") => out.push(Member { declaration, fragment: None }),
            NodeKind::AnnotationTypeMemberDeclaration => out.push(Member { declaration, fragment: None }),
            NodeKind::FieldDeclaration if public && (interface || has(modifier::STATIC) && has(modifier::FINAL)) => {
                out.extend(declaration.list("fragments").into_iter().map(|f| Member { declaration, fragment: Some(f) }));
            }
            _ => {}
        }
    }
    out
}

/// `Signature.getSignatureSimpleName` of a type as written, with extra dimensions.
fn simple_type_name(typ: Option<Node<'_>>, dimensions: usize) -> String {
    let text = typ.map(type_string).unwrap_or_default();
    let mut out = String::new();
    let mut word = 0;
    for c in text.chars() {
        if c == '.' {
            out.truncate(word);
            continue;
        }
        out.push(c);
        if !(c.is_alphanumeric() || c == '_' || c == '$') {
            word = out.len();
        }
    }
    out.push_str(&"[]".repeat(dimensions));
    out
}

/// `ExtractInterfaceHandler.checkExtractInterfaceStatus`.
pub async fn check_status(env: &Env<'_>, params: &CodeActionParams) -> Option<Value> {
    let uri = &params.text_document.uri;
    let ast = crate::semantic_ast::fetch(env.dispatcher, uri).await.ok()?;
    let typ = primary_type(&ast)?;
    let members: Vec<Value> = extractable_members(typ)
        .iter()
        .map(|member| {
            let declaration = member.declaration;
            let extra = |n: Node<'_>| n.list("extraDimensions2").len();
            let mut out = json!({ "name": member.name() });
            if let Some(fragment) = member.fragment {
                out["typeName"] = json!(simple_type_name(declaration.child("type"), extra(fragment)));
            } else {
                let returned = declaration.child("returnType2").or_else(|| declaration.child("type"));
                out["typeName"] = json!(simple_type_name(returned, extra(declaration)));
                let parameters: Vec<String> =
                    declaration.list("parameters").into_iter().map(|p| simple_type_name(p.child("type"), extra(p) + usize::from(p.flag("varargs")))).collect();
                out["parameters"] = json!(parameters);
            }
            out["handleIdentifier"] = json!(member.handle(env));
            out
        })
        .collect();
    Some(json!({
        "members": members,
        "subTypeName": typ.child("name")?.identifier(),
        "destinationResponse": package_destinations(env, &[uri.to_string()]),
    }))
}

/// `RefactorProposalUtility.getExtractInterfaceProposal`.
pub fn extract_interface_proposal(ctx: &crate::correction::Context, params: &CodeActionParams) -> Option<crate::correction::Proposal> {
    let typ = primary_type(&ctx.ast)?;
    if typ.is(NodeKind::AnnotationTypeDeclaration) || is_broken(&ctx.ast) {
        return None;
    }
    Some(crate::correction::Proposal::command(
        "Extract interface...".to_owned(),
        "refactor.extract.interface",
        crate::correction::relevance::EXTRACT_INTERFACE,
        "java.action.applyRefactoringCommand",
        vec![json!("extractInterface"), serde_json::to_value(params).ok()?],
    ))
}

// ─── java/getRefactorEdit ────────────────────────────────────────────────────

/// `GetRefactorEditHandler` `extractInterface`: the arguments are the handles of
/// the extracted members, the interface name and the target package.
pub async fn get_refactor_edit(env: &Env<'_>, ast: &Arc<Ast>, arguments: &[Value]) -> Option<Value> {
    let [handles, name, package] = arguments else { return None };
    let handles: Vec<String> = serde_json::from_value(to_model(handles)).ok()?;
    let name = to_model(name).as_str()?.to_owned();
    let package = to_model(package);
    let typ = primary_type(ast)?;
    // The default package resolves to no fragment, which leaves the type's own.
    let target = package["uri"].as_str().filter(|_| package["isDefaultPackage"].as_bool() != Some(true)).and_then(|uri| {
        let package = package["displayName"].as_str().filter(|n| *n != DEFAULT_PACKAGE_DISPLAYNAME)?;
        Some((uri.trim_end_matches('/').to_owned(), package.to_owned()))
    });
    let (folder, package) = target.unwrap_or_else(|| (ast.uri.rsplit_once('/').map(|(f, _)| f.to_owned()).unwrap_or_default(), package_name(ast)));
    let refactoring = ExtractInterface {
        env,
        ast: ast.clone(),
        typ: typ.id,
        members: extractable_members(typ).into_iter().filter(|m| m.handle(env).is_some_and(|h| handles.contains(&h))).map(|m| (m.declaration.id, m.fragment.map(|f| f.id))).collect(),
        uri: format!("{folder}/{name}.java"),
        name,
        package,
        options: env.options(&ast.uri).await,
    };
    match refactoring.run().await {
        Ok(ops) => Some(json!({ "edit": assemble(ops) })),
        Err(message) => {
            env.lifecycle.show_error(message).await;
            None
        }
    }
}

struct ExtractInterface<'e> {
    env: &'e Env<'e>,
    ast: Arc<Ast>,
    typ: NodeId,
    /// Declaration, and the fragment of a field.
    members: Vec<(NodeId, Option<NodeId>)>,
    /// The new unit.
    uri: String,
    name: String,
    package: String,
    options: Options,
}

impl ExtractInterface<'_> {
    fn typ(&self) -> Node<'_> {
        self.ast.node(self.typ)
    }

    fn qualified_name(&self) -> String {
        if self.package.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.package, self.name)
        }
    }

    fn other_package(&self) -> bool {
        self.package != package_name(&self.ast)
    }

    async fn run(&self) -> Result<Vec<Op>, String> {
        if is_broken(&self.ast) {
            return Err(msg("Checks_cu_not_parsed").to_owned());
        }
        if self.typ().is(NodeKind::AnnotationTypeDeclaration) {
            return Err(msg("ExtractInterfaceProcessor_no_annotation").to_owned());
        }
        let url = Url::parse(&self.ast.uri).map_err(|e| e.to_string())?;
        let ctx = self.env.dispatcher.context_for(Some(&url)).await;
        // checkSuperType
        if search_types(self.env.dispatcher, &url, &ctx).await.type_exists(&self.package, &self.name) {
            return Err(if self.package.is_empty() {
                messages::format(msg("ExtractInterfaceProcessor_existing_default_type"), &[&self.name])
            } else {
                messages::format(msg("ExtractInterfaceProcessor_existing_type"), &[&self.name, &self.package])
            });
        }

        let mut source = self.interface_source(&url, &ctx).await?;
        let mut subtype = self.subtype_rewrite();
        let mut others = Vec::new();
        if crate::features::preferences::get_bool("java.refactoring.extract.interface.replace").unwrap_or(false) {
            if self.other_package() {
                subtype.imports.add_import(&self.qualified_name(), &DefaultContext);
            }
            others = self.replace_occurrences(&url, &mut subtype, &mut source).await?;
        }
        self.rewrite_source_methods(&mut subtype);

        let mut changes = vec![subtype.into_change()];
        changes.extend(others.into_iter().map(CuRewrite::into_change));
        let mut ops = cu_ops(self.env, changes).await?;
        ops.push(Op::Create { uri: self.uri.clone() });
        ops.push(Op::Edits {
            uri: self.uri.clone(),
            edits: vec![json!({ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": source })],
        });
        Ok(ops)
    }

    // ─── The subtype ──────────────────────────────────────────────────────────

    /// `createTypeSignature` and the removal of the members that move.
    fn subtype_rewrite(&self) -> CuRewrite {
        let mut cu = CuRewrite::new(&self.ast, &self.options);
        let typ = self.typ();
        let parameters: Vec<String> = typ.list("typeParameters").into_iter().filter_map(|p| p.child("name")).map(|n| n.identifier()).collect();
        let rw = &mut cu.rewrite;
        let name = rw.new_simple_name(&self.name);
        let mut interface = rw.new_simple_type(name);
        if !parameters.is_empty() {
            let parameterized = rw.new_node(NodeKind::ParameterizedType);
            rw.put_child(parameterized, "type", interface);
            let arguments = parameters
                .iter()
                .map(|p| {
                    let name = rw.new_simple_name(p);
                    rw.new_simple_type(name)
                })
                .collect();
            rw.put_list(parameterized, "typeArguments", arguments);
            interface = parameterized;
        }
        rw.list_insert_last(RNode::Orig(self.typ), "superInterfaceTypes", interface);

        // ASTNodeDeleteUtil.markAsDeleted
        let fields: HashSet<NodeId> = self.members.iter().filter_map(|m| m.1).collect();
        for (declaration, fragment) in &self.members {
            match fragment {
                Some(fragment) => {
                    cu.rewrite.remove(RNode::Orig(*fragment));
                    cu.remover.register_removed_node(*fragment);
                    if self.ast.node(*declaration).list_ids("fragments").iter().all(|f| fields.contains(f)) {
                        cu.rewrite.remove(RNode::Orig(*declaration));
                        cu.remover.register_removed_node(*declaration);
                    }
                }
                None if self.moves(*declaration) => {
                    cu.rewrite.remove(RNode::Orig(*declaration));
                    cu.remover.register_removed_node(*declaration);
                }
                None => {}
            }
        }
        cu
    }

    /// The abstract methods of an interface move; the others stay as implementations.
    fn moves(&self, method: NodeId) -> bool {
        self.typ().flag("interface") && self.ast.node(method).modifiers() & modifier::DEFAULT == 0
    }

    /// `rewriteSourceMethods`.
    fn rewrite_source_methods(&self, cu: &mut CuRewrite) {
        let inherit = self.options.get("org.eclipse.jdt.core.compiler.annotation.inheritNullAnnotations").is_some_and(|v| v == "enabled");
        for method in self.members.iter().filter(|m| m.1.is_none() && !self.moves(m.0)).map(|m| self.ast.node(m.0)) {
            if inherit {
                for declaration in std::iter::once(method).chain(method.list("parameters")) {
                    for annotation in declaration.list("modifiers").into_iter().filter(|m| self.is_null_annotation(*m)) {
                        cu.rewrite.list_remove(RNode::Orig(declaration.id), "modifiers", RNode::Orig(annotation.id));
                    }
                }
            }
            // StubUtility2Core.createOverrideAnnotation
            if method.list("modifiers").into_iter().any(|m| annotation_type(m).as_deref() == Some("java.lang.Override")) {
                continue;
            }
            let name = cu.imports.add_import("java.lang.Override", &DefaultContext);
            let annotation = cu.rewrite.new_node(NodeKind::MarkerAnnotation);
            let name = cu.rewrite.new_name(&name);
            cu.rewrite.put_child(annotation, "typeName", name);
            cu.rewrite.list_insert_first(RNode::Orig(method.id), "modifiers", annotation);
        }
    }

    /// `Bindings.isAnyNullAnnotation`.
    fn is_null_annotation(&self, node: Node<'_>) -> bool {
        let Some(name) = annotation_type(node) else { return false };
        ["nonnull", "nullable", "nonnullbydefault"].iter().any(|kind| {
            annotation_name(&self.options, kind).is_some_and(|n| n == name)
                || annotation_name(&self.options, &format!("{kind}.secondary")).is_some_and(|n| n.split(',').any(|n| n.trim() == name))
        })
    }

    // ─── The interface ────────────────────────────────────────────────────────

    /// `createTypeSource`.
    async fn interface_source(&self, url: &Url, ctx: &RequestContext) -> Result<String, String> {
        let typ = self.typ();
        let mut declaration = String::new();
        if typ.modifiers() & modifier::PUBLIC != 0 {
            declaration.push_str("public ");
        }
        declaration.push_str(&format!("interface {}", self.name));
        let parameters: Vec<String> = typ.list("typeParameters").iter().map(|p| p.source_text()).collect();
        if !parameters.is_empty() {
            declaration.push_str(&format!("<{}>", parameters.join(", ")));
        }
        declaration.push_str(" {\n\n");
        let mut members = self.members.clone();
        members.sort_by_key(|(declaration, fragment)| fragment.map_or_else(|| self.ast.node(*declaration).start(), |f| self.ast.node(f).start()));
        let mut previous_field = None;
        for (id, fragment) in &members {
            let field = fragment.is_some();
            match previous_field {
                Some(true) if field => declaration.push('\n'),
                Some(_) => declaration.push_str("\n\n"),
                None => {}
            }
            declaration.push_str(&self.member_source(*id, *fragment).await?);
            previous_field = Some(field);
        }
        if previous_field.is_some() {
            declaration.push_str("\n\n");
        }
        declaration.push('}');

        let package = if self.package.is_empty() { String::new() } else { format!("package {};", self.package) };
        let mut content = format!("{package}\n\n{declaration}");
        let (types, statics, bounds) = self.member_references(&members);
        if !(types.is_empty() && statics.is_empty() && bounds.is_empty()) {
            let mut request = ctx.clone();
            request.files.insert(self.uri.clone(), content.clone());
            let ast = crate::semantic_ast::fetch_with(self.env.dispatcher, &self.uri, request).await.map_err(|e| e.to_string())?;
            let mut imports = ImportRewrite::create_for_corrections(ast.clone(), &self.options);
            for bound in bounds {
                imports.add_import_binding(bound, &DefaultContext);
            }
            for name in &types {
                imports.add_import(name, &DefaultContext);
            }
            for (declaring, member, field) in &statics {
                imports.add_static_import(declaring, member, *field, &DefaultContext);
            }
            let lookup = search_types(self.env.dispatcher, url, ctx).await;
            let tree = imports.rewrite_imports(&lookup).map_err(|e| e.0)?;
            content = indent::from_u16(&tree.apply(&ast.source));
        }
        let content = content.trim_start_matches('\n').to_owned();
        let length = content.encode_utf16().count();
        let edits = self.env.dispatcher.format_source(&content, K_COMPILATION_UNIT, 0, length, "\n", self.options.clone()).await.map_err(|e| e.to_string())?;
        let mut units: Vec<u16> = content.encode_utf16().collect();
        let mut edits = edits.unwrap_or_default();
        edits.sort_by_key(|e| e.offset);
        for edit in edits.iter().rev() {
            units.splice(edit.offset..edit.offset + edit.length, edit.text.encode_utf16());
        }
        let content = String::from_utf16_lossy(&units);
        // The empty package line of the template stays as an empty line.
        Ok(if self.package.is_empty() { format!("\n{}", content.trim_start_matches('\n')) } else { content })
    }

    /// `createFieldDeclaration` / `createMethodDeclaration`: the declaration as an interface member.
    async fn member_source(&self, id: NodeId, fragment: Option<NodeId>) -> Result<String, String> {
        let node = self.ast.node(id);
        let member = RNode::Orig(id);
        let mut rw = ASTRewrite::new(self.ast.clone());
        rw.track(id);
        if let Some(fragment) = fragment {
            for other in node.list_ids("fragments").iter().filter(|f| **f != fragment) {
                rw.list_remove(member, "fragments", RNode::Orig(*other));
            }
            let dropped = modifier::PUBLIC | modifier::PROTECTED | modifier::PRIVATE | modifier::ABSTRACT | modifier::STATIC | modifier::FINAL;
            set_all_modifiers(&mut rw, member, node.modifiers() & !dropped);
        } else {
            if let Some(body) = node.child("body") {
                rw.remove(RNode::Orig(body.id));
            }
            for m in node.list("modifiers") {
                let keep = match annotation_type(m) {
                    Some(name) => name == "java.lang.Deprecated" || self.is_null_annotation(m),
                    None => m.kind().is_annotation(),
                };
                if !keep {
                    rw.list_remove(member, "modifiers", RNode::Orig(m.id));
                }
            }
            for parameter in node.list("parameters") {
                for m in parameter.list("modifiers") {
                    if !m.kind().is_annotation() || annotation_type(m).is_some() && !self.is_null_annotation(m) {
                        rw.list_remove(RNode::Orig(parameter.id), "modifiers", RNode::Orig(m.id));
                    }
                }
            }
        }
        let tree = rewrite_with_bridge(&rw, &self.options, self.env.dispatcher).await.map_err(|e| e.to_string())?;
        let (start, length) = rw.extended_range(id);
        let marker = tree
            .edits
            .iter()
            .position(|e| matches!(e.kind, EditKind::RangeMarker) && e.offset == start as i32 && e.length == length as i32)
            .ok_or_else(|| msg("ExtractInterfaceProcessor_internal_error").to_owned())?;
        let text = indent::from_u16(&tree.rendered(marker, &self.ast.source));
        Ok(trim_indentation(&text, indent::tab_width(&self.options), indent::indent_width(&self.options)).replace("\r\n", "\n"))
    }

    /// `ImportRewriteUtil.collectImports` of the extracted members: types, static members
    /// (declaring type, name, is field) and the bounds of type variables.
    #[allow(clippy::type_complexity)]
    fn member_references(&self, members: &[(NodeId, Option<NodeId>)]) -> (Vec<String>, Vec<(String, String, bool)>, Vec<BindingRef<'_>>) {
        let (mut types, mut statics, mut bounds) = (Vec::new(), Vec::new(), Vec::new());
        for (id, _) in members {
            let (type_names, static_names) = declaration_import_references(self.ast.node(*id));
            for b in type_names.into_iter().filter_map(|n| n.binding()).filter(|b| b.is_type() && !b.is_primitive() && !b.is_recovered()) {
                if b.is_type_variable() {
                    bounds.extend(b.type_bounds());
                    continue;
                }
                let name = b.type_declaration().unwrap_or(b).qualified_name().to_owned();
                if !name.is_empty() && !types.contains(&name) {
                    types.push(name);
                }
            }
            for b in static_names.into_iter().filter_map(|n| n.binding()) {
                let Some(declaring) = b.declaring_class() else { continue };
                let entry = (declaring.type_declaration().unwrap_or(declaring).qualified_name().to_owned(), b.name().to_owned(), b.is_variable());
                if !statics.contains(&entry) {
                    statics.push(entry);
                }
            }
        }
        (types, statics, bounds)
    }

    // ─── Using the interface where possible ───────────────────────────────────

    /// `rewriteTypeOccurrences`: the changes of the other units; those of the new
    /// interface go to its source.
    async fn replace_occurrences(&self, url: &Url, subtype: &mut CuRewrite, source: &mut String) -> Result<Vec<CuRewrite>, String> {
        // The type cannot see an interface of another package that is not public.
        if self.other_package() && self.typ().modifiers() & modifier::PUBLIC == 0 {
            return Ok(Vec::new());
        }
        let dispatcher = self.env.dispatcher;
        // The subtype as it will be, so that the compiler relates both types.
        let mut preview = self.subtype_rewrite();
        if self.other_package() {
            preview.imports.add_import(&self.qualified_name(), &DefaultContext);
        }
        let mut change = preview.into_change();
        let tree = cu_tree(self.env, &mut change).await.map_err(|e| e.to_string())?;
        let preview = indent::from_u16(&tree.apply(&self.ast.source));

        let Some(name) = self.typ().child("name") else { return Ok(Vec::new()) };
        let mut uris: Vec<String> = Vec::new();
        for location in crate::features::navigation::references(dispatcher, url, self.ast.position(name.start()), false).await.unwrap_or_default() {
            let uri = location.uri.to_string();
            if uri.ends_with(".java") && uri != self.ast.uri && !uris.contains(&uri) {
                uris.push(uri);
            }
        }
        uris.sort_by(|a, b| a.rsplit('/').next().cmp(&b.rsplit('/').next()).then_with(|| a.cmp(b)));
        uris.push(self.uri.clone());
        uris.push(self.ast.uri.clone());
        let mut asts: Vec<Arc<Ast>> = Vec::new();
        for uri in &uris {
            // A new file belongs to the project of the type.
            let owner = if *uri == self.uri { url.clone() } else { Url::parse(uri).map_err(|e| e.to_string())? };
            let mut request = dispatcher.context_for(Some(&owner)).await;
            request.files.insert(self.ast.uri.clone(), preview.clone());
            request.files.insert(self.uri.clone(), source.clone());
            asts.push(crate::semantic_ast::fetch_with(dispatcher, uri, request).await.map_err(|e| e.to_string())?);
        }

        let last = asts.len() - 1;
        let Some(sub) = primary_type(&asts[last]).and_then(|t| t.binding()) else { return Ok(Vec::new()) };
        let count = sub.type_parameters().len();
        let Some(sup) = sub.interfaces().into_iter().rev().find(|i| i.name().starts_with(&self.name) && i.type_arguments().len() == count) else { return Ok(Vec::new()) };
        let (sub_key, sup_key) = (erasure_key(sub), erasure_key(sup));
        // The search finds the new interface only if it mentions the type.
        let mentions = asts[last - 1].all_nodes().any(|n| n.kind().is_name() && n.binding().is_some_and(|b| b.is_type() && erasure_key(b) == sub_key));
        let model_asts: Vec<Arc<Ast>> = if mentions { asts.clone() } else { asts.iter().enumerate().filter(|(i, _)| *i != last - 1).map(|(_, a)| a.clone()).collect() };
        let occurrences = Model::new(&model_asts, sub_key, sup_key, self.name.clone()).solve();

        let mut others = Vec::new();
        for (unit, ast) in model_asts.iter().enumerate() {
            let own: Vec<&Occurrence<'_>> = occurrences.iter().filter(|o| o.unit == unit).collect();
            if own.is_empty() {
                continue;
            }
            if ast.uri == self.ast.uri {
                let mut done = HashSet::new();
                for occurrence in own {
                    if let Some(node) = original_type(ast, &self.ast, occurrence).filter(|n| done.insert(n.id)) {
                        replace_type(subtype, &self.options, node, occurrence.estimate);
                    }
                }
                continue;
            }
            let options = self.env.options(if ast.uri == self.uri { &self.ast.uri } else { &ast.uri }).await;
            let mut cu = CuRewrite::new(ast, &options);
            for occurrence in own {
                if let Some(node) = NodeFinder::perform(ast.root(), occurrence.start, occurrence.length) {
                    replace_type(&mut cu, &options, node, occurrence.estimate);
                }
            }
            if ast.uri == self.uri {
                let mut change = cu.into_change();
                let tree = cu_tree(self.env, &mut change).await.map_err(|e| e.to_string())?;
                *source = indent::from_u16(&tree.apply(&ast.source));
            } else {
                others.push(cu);
            }
        }
        Ok(others)
    }
}

/// The qualified name of an annotation's type; `None` for other nodes and unresolved annotations.
fn annotation_type(node: Node<'_>) -> Option<String> {
    if !node.kind().is_annotation() {
        return None;
    }
    let b = node.child("typeName")?.binding().filter(|b| b.is_type() && !b.is_recovered())?;
    Some(b.qualified_name().to_owned())
}

/// `rewriteTypeOccurrence(estimate, rewrite, node)`.
fn replace_type(cu: &mut CuRewrite, options: &Options, node: Node<'_>, estimate: BindingRef<'_>) {
    let ast = cu.rewrite.ast.clone();
    cu.remover.register_removed_node(node.id);
    let context = import_context(&ast, node, options);
    let text = cu.imports.add_import_binding(estimate, &context);
    cu.remover.register_added_import(text.split('<').next().unwrap_or(&text));
    let kind = if node.kind().is_type() { NodeKind::SimpleType } else { node.kind() };
    let replacement = cu.rewrite.create_string_placeholder(&text, kind);
    cu.rewrite.replace(RNode::Orig(node.id), Some(replacement));
}

/// `rewriteTypeOccurrence(range, …)`: the type in the original subtype unit for an
/// occurrence in its changed copy. Declarations are matched by binding key, and
/// types inside of them by their distance from the end.
fn original_type<'a>(copy: &Ast, original: &'a Ast, occurrence: &Occurrence<'_>) -> Option<Node<'a>> {
    let found = NodeFinder::perform(copy.root(), occurrence.start, occurrence.length)?;
    let node = normalized_node(found).parent()?;
    let declaring = |declaration: Node<'_>| find_declaring_node(original, declaration.binding()?.key());
    let first_fragment = |declaration: Node<'_>| declaring(*declaration.list("fragments").first()?);
    // The node at the same distance from the end of the enclosing declaration.
    let inside = |node: Node<'_>, stop: &dyn Fn(NodeKind) -> bool| {
        let enclosing = std::iter::once(node).chain(node.ancestors()).find(|n| stop(n.kind()))?;
        let target = declaring(enclosing)?;
        NodeFinder::perform(original.root(), target.end().checked_sub(enclosing.end().checked_sub(node.start())?)?, 0)
    };
    let method_or_fragment = |k: NodeKind| matches!(k, NodeKind::MethodDeclaration | NodeKind::VariableDeclarationFragment);
    match node.kind() {
        NodeKind::SingleVariableDeclaration => declaring(node)?.child("type"),
        NodeKind::VariableDeclarationStatement | NodeKind::FieldDeclaration => first_fragment(node)?.parent()?.child("type"),
        NodeKind::MethodDeclaration => declaring(node)?.child("returnType2"),
        NodeKind::ArrayType => {
            if let Some(field) = node.ancestors().find(|a| a.is(NodeKind::FieldDeclaration)) {
                return first_fragment(field)?.parent()?.child("type")?.child("elementType");
            }
            inside(node, &method_or_fragment).filter(|n| n.is(NodeKind::SimpleName))
        }
        NodeKind::QualifiedName => inside(node, &method_or_fragment).filter(|n| n.is(NodeKind::SimpleName)),
        NodeKind::CastExpression => inside(node, &|k| k == NodeKind::MethodDeclaration).filter(|n| n.is(NodeKind::CastExpression))?.child("type"),
        _ => None,
    }
}
