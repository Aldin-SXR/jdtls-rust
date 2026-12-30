//! Port of jdt.ls `DocumentSymbolHandler` (source compilation units):
//! hierarchical `DocumentSymbol`s when the client supports them, flat
//! `SymbolInformation`s otherwise.  Names and details follow
//! `JavaElementLabels` with `ALL_DEFAULT` (and `M_APP_RETURNTYPE` for the
//! detail), kinds follow `SymbolUtils.mapKind`.

use tower_lsp::lsp_types::{
    DocumentSymbol, DocumentSymbolResponse, Location, Range, SymbolInformation, SymbolKind, SymbolTag, Url,
};

use super::client_caps;
use super::java_model::{self, flags, CompilationUnit, FieldDecl, Member, MethodDecl, Span, TypeDecl, TypeKind};
use super::scanner::LineIndex;

/// Include compiler-produced methods when the client asks to show generated code.
pub async fn document_symbols_with_generated(
    dispatcher: &crate::analysis::dispatcher::Dispatcher,
    uri: &Url,
    src: &str,
) -> DocumentSymbolResponse {
    symbols(uri, src, &unit_with_generated(dispatcher, uri, src).await)
}

pub(super) async fn unit_with_generated(
    dispatcher: &crate::analysis::dispatcher::Dispatcher,
    uri: &Url,
    src: &str,
) -> CompilationUnit {
    let mut cu = java_model::parse(src);
    let context = dispatcher.context_for(Some(uri)).await;
    let mut context = context;
    context.files.insert(uri.to_string(), src.to_owned());
    if let Ok(facts) = dispatcher.semantic_search(&context, serde_json::json!({"op":"sourceDeclarations", "uri":uri})).await {
        if let Some(methods) = facts["methods"].as_array() {
            add_generated_methods(&mut cu.types, methods, src, &context.options);
        }
    }
    cu
}

fn utf16_offset(source: &str, offset: i64) -> usize {
    let offset = offset.max(0) as usize;
    let mut units = 0;
    for (byte, character) in source.char_indices() {
        if units >= offset { return byte; }
        units += character.len_utf16();
    }
    source.len()
}

fn add_generated_methods(
    types: &mut [TypeDecl],
    methods: &[serde_json::Value],
    source: &str,
    options: &std::collections::BTreeMap<String, String>,
) {
    use crate::features::accessors::naming;
    for ty in types {
        let mut generated = Vec::new();
        for fact in methods {
            let Some(owner) = fact["ownerNameStart"].as_i64() else { continue };
            if utf16_offset(source, owner) != ty.name_range.0 { continue; }
            let (Some(name_start), Some(name_end), Some(source_start), Some(source_end)) = (
                fact["nameStart"].as_i64(), fact["nameEnd"].as_i64(),
                fact["sourceStart"].as_i64(), fact["sourceEnd"].as_i64(),
            ) else { continue };
            // JDTUtils.isGenerated: unavailable name range or equal name/source ranges.
            if name_end > name_start && (name_start != source_start || name_end != source_end) { continue; }
            let Some(name) = fact["name"].as_str() else { continue };
            let parameters: Vec<String> = fact["parameters"].as_array().into_iter().flatten()
                .filter_map(|value| value.as_str().map(naming::simple_type)).collect();
            if ty.members.iter().any(|member| matches!(member, Member::Method(method)
                if method.name == name && method.params == parameters)) { continue; }
            let full_range = (utf16_offset(source, source_start), utf16_offset(source, source_end));
            let mut name_range = if name_end > name_start {
                (utf16_offset(source, name_start), utf16_offset(source, name_end))
            } else { full_range };
            // JDTUtils.toLocation maps a generated accessor to its source field.
            for member in &ty.members {
                let Member::Field(field) = member else { continue };
                let getter = naming::getter(ty, field, options, true);
                let setter = naming::setter(field, options, true);
                let getter_matches = name == getter && parameters.is_empty();
                let setter_matches = name == setter && parameters.len() == 1
                    && field.type_signature.as_ref().or(field.type_label.as_ref())
                        .is_some_and(|field_type| naming::method_type(field_type) == naming::method_type(&parameters[0]));
                if getter_matches || setter_matches { name_range = field.name_range; break; }
            }
            generated.push(Member::Method(MethodDecl {
                name: name.to_owned(), name_range, source: full_range,
                flags: fact["flags"].as_u64().unwrap_or_default() as u32,
                constructor: fact["constructor"].as_bool().unwrap_or(false),
                params: parameters,
                type_params: fact["typeParameters"].as_array().into_iter().flatten().filter_map(|value| value.as_str().map(str::to_owned)).collect(),
                return_type: fact["returnType"].as_str().map(naming::simple_type), children: Vec::new(),
            }));
        }
        generated.append(&mut ty.members);
        generated.sort_by_key(|member| match member {
            Member::Method(method) => method.source.0, Member::Field(field) => field.source.0,
            Member::Type(ty) => ty.source.0, Member::Initializer(initializer) => initializer.source.0,
        });
        ty.members = generated;
        for member in &mut ty.members {
            match member {
                Member::Type(child) => add_generated_methods(std::slice::from_mut(child), methods, source, options),
                Member::Method(method) => add_generated_methods(&mut method.children, methods, source, options),
                Member::Field(field) => add_generated_methods(&mut field.children, methods, source, options),
                Member::Initializer(initializer) => add_generated_methods(&mut initializer.children, methods, source, options),
            }
        }
    }
}

pub fn document_symbols(uri: &Url, src: &str) -> DocumentSymbolResponse {
    let cu = java_model::parse(src);
    symbols(uri, src, &cu)
}

pub fn class_file_symbols(uri: &Url, src: &str, attached: bool) -> DocumentSymbolResponse {
    let mut cu = java_model::parse(src);
    let reference = crate::classfile::ClassFileRef::parse(uri.as_str());
    if attached {
        if let Some(reference) = &reference {
            let chain: Vec<&str> = reference.class_file.trim_end_matches(".class").split('$').collect();
            if let Some(ty) = binary_type(&cu.types, &chain).cloned() {
                cu.types = vec![ty];
            } else {
                cu.types.clear();
            }
        }
        for ty in &mut cu.types {
            binary_members(ty);
        }
    }
    let mut result = symbols(uri, src, &cu);
    match &mut result {
        DocumentSymbolResponse::Nested(symbols) => {
            // The Java model's package-fragment symbol covers the package
            // keyword (inclusive scanner end), rather than its name.
            if let Some(package) = symbols.iter_mut().find(|s| s.kind == SymbolKind::PACKAGE) {
                if let Some(p) = &cu.package {
                    let index = LineIndex::new(src);
                    if attached {
                        let range = index.range(src, p.source.0, p.source.0 + 6);
                        package.range = range;
                        package.selection_range = range;
                        package.children = Some(Vec::new());
                    } else {
                        package.selection_range = index.range(src, p.name_range.0, p.name_range.1);
                    }
                }
            }
        }
        DocumentSymbolResponse::Flat(symbols) => {
            for symbol in symbols {
                if !attached {
                    symbol.location.range = Range::default();
                }
                if cu.types.iter().any(|t| symbol.name == type_label(t)) {
                    symbol.container_name = reference.as_ref().map(|r| r.class_file.clone());
                }
            }
        }
        _ => {}
    }
    result
}

pub(crate) fn binary_type<'a>(types: &'a [TypeDecl], chain: &[&str]) -> Option<&'a TypeDecl> {
    let (name, rest) = chain.split_first()?;
    let ty = types.iter().find(|t| t.name == *name)?;
    if rest.is_empty() {
        return Some(ty);
    }
    for member in &ty.members {
        if let Member::Type(child) = member {
            if let Some(found) = binary_type(std::slice::from_ref(child), rest) {
                return Some(found);
            }
        }
    }
    None
}

fn binary_members(ty: &mut TypeDecl) {
    // The binary Java model includes the implicit default constructor, whose
    // source and name ranges coincide with the declaring type.
    if ty.kind == TypeKind::Class && !ty.members.iter().any(|m| matches!(m, Member::Method(m) if m.constructor)) {
        ty.members.insert(0, Member::Method(MethodDecl {
            name: ty.name.clone(), name_range: ty.name_range, source: ty.source,
            flags: ty.flags & (flags::PUBLIC | flags::PRIVATE | flags::PROTECTED),
            constructor: true, params: Vec::new(), type_params: Vec::new(), return_type: None, children: Vec::new(),
        }));
    }
    for member in &mut ty.members {
        match member {
            Member::Type(child) => binary_members(child),
            Member::Method(method) => method.children.clear(),
            Member::Field(field) => field.children.clear(),
            Member::Initializer(init) => init.children.clear(),
        }
    }
}

fn symbols(uri: &Url, src: &str, cu: &CompilationUnit) -> DocumentSymbolResponse {
    let ctx = Ctx { src, li: LineIndex::new(src), tags: client_caps::symbol_tags() };
    if client_caps::hierarchical_document_symbols() {
        DocumentSymbolResponse::Nested(ctx.hierarchical(cu))
    } else {
        let mut out = Vec::new();
        let cu_name = uri.path_segments().and_then(|mut s| s.next_back()).unwrap_or("").to_owned();
        for t in &cu.types {
            ctx.flat_type(uri, t, &cu_name, &mut out);
        }
        DocumentSymbolResponse::Flat(out)
    }
}

/// The hierarchical outline of a source text, whatever the client supports.
pub(super) fn hierarchical_symbols(src: &str) -> Vec<serde_json::Value> {
    let ctx = Ctx { src, li: LineIndex::new(src), tags: client_caps::symbol_tags() };
    ctx.hierarchical(&java_model::parse(src)).into_iter().filter_map(|s| serde_json::to_value(s).ok()).collect()
}

struct Ctx<'a> {
    src: &'a str,
    li: LineIndex,
    tags: bool,
}

/// An element of the Java model as seen by the symbol handlers.
enum Elem<'a> {
    Type(&'a TypeDecl),
    Method(&'a MethodDecl),
    Field(&'a FieldDecl),
    Initializer(&'a [TypeDecl]),
}

fn member_elem(m: &Member) -> Elem<'_> {
    match m {
        Member::Type(t) => Elem::Type(t),
        Member::Method(m) => Elem::Method(m),
        Member::Field(f) => Elem::Field(f),
        Member::Initializer(i) => Elem::Initializer(&i.children),
    }
}

pub fn type_label(t: &TypeDecl) -> String {
    if t.anonymous {
        return if t.enum_body {
            "{...}".to_owned()
        } else {
            match &t.anon_super {
                Some(s) => format!("new {s}() {{...}}"),
                None => "new Anonymous".to_owned(),
            }
        };
    }
    let mut s = t.name.clone();
    if !t.type_params.is_empty() {
        s.push('<');
        s.push_str(&t.type_params.join(", "));
        s.push('>');
    }
    s
}

pub fn method_label(m: &MethodDecl) -> String {
    let mut s = format!("{}({})", m.name, m.params.join(", "));
    if !m.type_params.is_empty() {
        s.push_str(" <");
        s.push_str(&m.type_params.join(", "));
        s.push('>');
    }
    s
}

pub(super) fn type_kind(t: &TypeDecl) -> SymbolKind {
    match t.kind {
        TypeKind::Interface | TypeKind::Annotation => SymbolKind::INTERFACE,
        TypeKind::Enum => SymbolKind::ENUM,
        _ => SymbolKind::CLASS,
    }
}

pub(super) fn field_kind(f: &FieldDecl) -> SymbolKind {
    if f.enum_constant {
        SymbolKind::ENUM_MEMBER
    } else if f.flags & flags::STATIC != 0 && f.flags & flags::FINAL != 0 {
        SymbolKind::CONSTANT
    } else {
        SymbolKind::FIELD
    }
}

impl Ctx<'_> {
    fn range(&self, s: Span) -> Range {
        self.li.range(self.src, s.0, s.1)
    }

    fn deprecation(&self, f: u32) -> (Option<Vec<SymbolTag>>, Option<bool>) {
        if f & flags::DEPRECATED == 0 {
            (None, None)
        } else if self.tags {
            (Some(vec![SymbolTag::DEPRECATED]), None)
        } else {
            (None, Some(true))
        }
    }

    // ── Hierarchical ─────────────────────────────────────────────────────────

    #[allow(deprecated)]
    fn hierarchical(&self, cu: &CompilationUnit) -> Vec<DocumentSymbol> {
        let mut out = Vec::new();
        if let Some(p) = &cu.package {
            out.push(DocumentSymbol {
                name: p.name.clone(),
                detail: Some(String::new()),
                kind: SymbolKind::PACKAGE,
                tags: None,
                deprecated: None,
                range: self.range(p.source),
                selection_range: self.range(p.source),
                children: None,
            });
        }
        out.extend(cu.types.iter().filter_map(|t| self.symbol(&Elem::Type(t))));
        out
    }

    #[allow(deprecated)]
    fn symbol(&self, e: &Elem) -> Option<DocumentSymbol> {
        let (name, detail, kind, source, name_range, fl, children): (String, String, SymbolKind, Span, Span, u32, Vec<Elem>) = match e {
            Elem::Initializer(_) => return None,
            Elem::Type(t) => (
                type_label(t),
                String::new(),
                type_kind(t),
                t.source,
                t.name_range,
                t.flags,
                t.members.iter().map(member_elem).collect(),
            ),
            Elem::Method(m) => (
                method_label(m),
                match (&m.return_type, m.constructor) {
                    (Some(r), false) => format!(" : {r}"),
                    _ => String::new(),
                },
                if m.constructor { SymbolKind::CONSTRUCTOR } else { SymbolKind::METHOD },
                m.source,
                m.name_range,
                m.flags,
                m.children.iter().map(Elem::Type).collect(),
            ),
            Elem::Field(f) => (
                f.name.clone(),
                String::new(),
                field_kind(f),
                f.source,
                f.name_range,
                f.flags,
                f.children.iter().map(Elem::Type).collect(),
            ),
        };
        let (tags, deprecated) = self.deprecation(fl);
        Some(DocumentSymbol {
            name,
            detail: Some(detail),
            kind,
            tags,
            deprecated,
            range: self.range(source),
            selection_range: self.range(name_range),
            children: if children.is_empty() { None } else { Some(children.iter().filter_map(|c| self.symbol(c)).collect()) },
        })
    }

    // ── Flat ─────────────────────────────────────────────────────────────────

    fn flat_children(&self, uri: &Url, children: &[Elem], parent_name: &str, out: &mut Vec<SymbolInformation>) {
        for c in children {
            match c {
                Elem::Type(t) => self.flat_type(uri, t, parent_name, out),
                Elem::Method(m) => {
                    let kids: Vec<Elem> = m.children.iter().map(Elem::Type).collect();
                    self.flat_children(uri, &kids, &m.name, out);
                    let kind = if m.constructor { SymbolKind::CONSTRUCTOR } else { SymbolKind::METHOD };
                    self.push(uri, method_label(m), kind, m.name_range, m.flags, parent_name, out);
                }
                Elem::Field(f) => {
                    let kids: Vec<Elem> = f.children.iter().map(Elem::Type).collect();
                    self.flat_children(uri, &kids, &f.name, out);
                    self.push(uri, f.name.clone(), field_kind(f), f.name_range, f.flags, parent_name, out);
                }
                Elem::Initializer(types) => {
                    let kids: Vec<Elem> = types.iter().map(Elem::Type).collect();
                    self.flat_children(uri, &kids, "", out);
                }
            }
        }
    }

    fn flat_type(&self, uri: &Url, t: &TypeDecl, parent_name: &str, out: &mut Vec<SymbolInformation>) {
        let kids: Vec<Elem> = t.members.iter().map(member_elem).collect();
        self.flat_children(uri, &kids, &t.name, out);
        self.push(uri, type_label(t), type_kind(t), t.name_range, t.flags, parent_name, out);
    }

    #[allow(deprecated, clippy::too_many_arguments)]
    fn push(&self, uri: &Url, name: String, kind: SymbolKind, name_range: Span, fl: u32, container: &str, out: &mut Vec<SymbolInformation>) {
        let (tags, deprecated) = self.deprecation(fl);
        let si = SymbolInformation {
            name,
            kind,
            tags,
            deprecated,
            location: Location { uri: uri.clone(), range: self.range(name_range) },
            container_name: Some(container.to_owned()),
        };
        if !out.contains(&si) {
            out.push(si);
        }
    }
}
