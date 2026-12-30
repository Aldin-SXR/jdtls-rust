//! `DocumentSymbolHandler.extendedDocumentSymbol` (`java/extendedDocumentSymbol`):
//! the outline of a document in which every type also lists the members it
//! inherits, each with the document that declares it.

use super::document_symbol::{binary_type, field_kind, method_label, type_kind, type_label, unit_with_generated};
use super::java_model::{self, flags, CompilationUnit, FieldDecl, Member, MethodDecl, Span, TypeDecl};
use super::scanner::LineIndex;
use super::semantic::{Elem, Semantic, ACC_FINAL, ACC_STATIC};
use crate::analysis::dispatcher::Dispatcher;
use crate::classfile::{ClassFileDesc, ClassFileRef};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use tower_lsp::lsp_types::{Range, SymbolKind, Url};

/// A type of the Java model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    /// Document and offset of the declaration.
    Source(String, usize),
    /// Binary name.
    Library(String),
}

#[derive(Default)]
struct Supertypes {
    interfaces: Vec<Key>,
    superclass: Option<Key>,
}

struct File {
    text: String,
    lines: LineIndex,
    unit: CompilationUnit,
}

impl File {
    fn new(text: String, unit: CompilationUnit) -> Self {
        Self { lines: LineIndex::new(&text), text, unit }
    }
    fn range(&self, span: Span) -> Range {
        self.lines.range(&self.text, span.0, span.1)
    }
}

/// `LibraryOutlineService`'s description of a class file.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Library {
    name: String,
    type_parameters: Vec<String>,
    flags: i64,
    deprecated: bool,
    superclass: Option<String>,
    interfaces: Vec<String>,
    members: Vec<LibraryMember>,
    types: Vec<String>,
    class_file: ClassFileDesc,
    /// The top-level type, whose source declares this one.
    source: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryMember {
    name: String,
    method: bool,
    constructor: bool,
    flags: i64,
    deprecated: bool,
    parameters: Vec<String>,
    type_parameters: Vec<String>,
}

struct Outline {
    files: HashMap<String, File>,
    supertypes: HashMap<Key, Supertypes>,
    libraries: HashMap<String, Library>,
    /// Attached sources by top-level type.
    sources: HashMap<String, File>,
    uris: HashMap<String, String>,
    tags: bool,
}

/// An element with what its label needs of its parents.
#[derive(Clone)]
enum Element<'a> {
    Type(&'a str, &'a TypeDecl, String),
    Method(&'a str, &'a MethodDecl, String),
    Field(&'a str, &'a FieldDecl, String),
    /// An initializer has no symbol, though its type counts it as a child.
    Initializer,
    LibraryType(&'a str),
    LibraryMember(&'a str, usize),
}

fn identity(e: &Element) -> (String, usize) {
    match e {
        Element::Type(uri, t, _) => ((*uri).to_owned(), t.name_range.0),
        Element::Method(uri, m, _) => ((*uri).to_owned(), m.name_range.0),
        Element::Field(uri, f, _) => ((*uri).to_owned(), f.name_range.0),
        Element::Initializer => (String::new(), 0),
        Element::LibraryType(name) => ((*name).to_owned(), usize::MAX),
        Element::LibraryMember(name, index) => ((*name).to_owned(), *index),
    }
}

fn joined(qualifier: &str, name: &str) -> String {
    if qualifier.is_empty() { name.to_owned() } else { format!("{qualifier}.{name}") }
}

/// `JavaElementLabelsCore` of a method without its parameter types.
fn short_method(m: &MethodDecl) -> String {
    format!("{}({})", m.name, if m.params.is_empty() { "" } else { "..." })
}

/// The simple, erased parameter types a source and a binary method share.
fn erased(parameters: &[String]) -> Vec<String> {
    parameters.iter().map(|p| {
        let mut depth = 0;
        let plain: String = p.chars().filter(|c| {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => return depth == 0 && !c.is_whitespace(),
            }
            false
        }).collect();
        let plain = plain.replace("...", "[]");
        plain.rsplit('.').next().unwrap_or("").to_owned()
    }).collect()
}

impl Outline {
    fn members<'a>(&self, uri: &'a str, ty: &'a TypeDecl, qualified: &str) -> Vec<Element<'a>> {
        ty.members.iter().map(|m| match m {
            Member::Type(t) => Element::Type(uri, t, joined(qualified, &type_name(t))),
            Member::Method(m) => Element::Method(uri, m, qualified.to_owned()),
            Member::Field(f) => Element::Field(uri, f, qualified.to_owned()),
            Member::Initializer(_) => Element::Initializer,
        }).collect()
    }

    fn library_members<'a>(&'a self, name: &'a str) -> Vec<Element<'a>> {
        let Some(library) = self.libraries.get(name) else { return Vec::new() };
        (0..library.members.len()).map(|i| Element::LibraryMember(name, i))
            .chain(library.types.iter().filter(|t| self.libraries.contains_key(*t)).map(|t| Element::LibraryType(t)))
            .collect()
    }

    /// `ITypeHierarchy.getAllSupertypes`: the interfaces, then the superclass and its supertypes.
    fn all_supertypes(&self, key: &Key, out: &mut Vec<Key>) {
        let mut current = self.supertypes.get(key);
        let mut classes = HashSet::from([key]);
        while let Some(supertypes) = current {
            self.interfaces(supertypes, out);
            let Some(superclass) = supertypes.superclass.as_ref().filter(|s| classes.insert(s)) else { return };
            out.push(superclass.clone());
            current = self.supertypes.get(superclass);
        }
    }

    fn interfaces(&self, supertypes: &Supertypes, out: &mut Vec<Key>) {
        let mut added = Vec::new();
        for i in &supertypes.interfaces {
            if !out.contains(i) {
                out.push(i.clone());
                added.push(i);
            }
        }
        for i in added {
            if let Some(next) = self.supertypes.get(i) {
                self.interfaces(next, out);
            }
        }
    }

    fn inherited<'a>(&'a self, key: &Key, visited: &HashSet<(String, usize)>) -> Vec<Element<'a>> {
        let mut supertypes = Vec::new();
        self.all_supertypes(key, &mut supertypes);
        let mut out = Vec::new();
        for supertype in &supertypes {
            let children = match supertype {
                Key::Library(name) => match self.libraries.get_key_value(name) {
                    Some((name, _)) => self.library_members(name),
                    None => continue,
                },
                Key::Source(uri, offset) => {
                    let Some((uri, file)) = self.files.get_key_value(uri) else { continue };
                    let package = file.unit.package.as_ref().map_or("", |p| p.name.as_str());
                    let mut found = None;
                    each_type(&file.unit.types, package, &mut |t, qualified| {
                        if t.name_range.0 == *offset {
                            found = Some((t, qualified.to_owned()));
                        }
                    });
                    let Some((t, qualified)) = found else { continue };
                    self.members(uri, t, &qualified)
                }
            };
            out.extend(children.into_iter().filter(|c| matches!(c, Element::Initializer) || !visited.contains(&identity(c))));
        }
        out
    }

    fn symbol(&self, e: &Element, visited: &mut HashSet<(String, usize)>) -> Option<Value> {
        if matches!(e, Element::Initializer) {
            return None;
        }
        visited.insert(identity(e));
        let detail = |owner: &str| format!(" - {owner}");
        let (name, detail, kind, range, selection, deprecated, uri, children) = match e {
            Element::Initializer => return None,
            Element::Type(uri, t, qualified) => {
                let file = &self.files[*uri];
                let mut children = self.members(uri, t, qualified);
                children.extend(self.inherited(&Key::Source((*uri).to_owned(), t.name_range.0), visited));
                (type_label(t), String::new(), type_kind(t), file.range(t.source), file.range(t.name_range),
                    t.flags & flags::DEPRECATED != 0, (*uri).to_owned(), children)
            }
            Element::Method(uri, m, owner) => {
                let file = &self.files[*uri];
                let inner = joined(owner, &short_method(m));
                (method_label(m), detail(owner), if m.constructor { SymbolKind::CONSTRUCTOR } else { SymbolKind::METHOD },
                    file.range(m.source), file.range(m.name_range), m.flags & flags::DEPRECATED != 0, (*uri).to_owned(),
                    m.children.iter().map(|t| Element::Type(uri, t, joined(&inner, &type_name(t)))).collect())
            }
            Element::Field(uri, f, owner) => {
                let file = &self.files[*uri];
                let inner = joined(owner, &f.name);
                (f.name.clone(), detail(owner), field_kind(f), file.range(f.source), file.range(f.name_range),
                    f.flags & flags::DEPRECATED != 0, (*uri).to_owned(),
                    f.children.iter().map(|t| Element::Type(uri, t, joined(&inner, &type_name(t)))).collect())
            }
            Element::LibraryType(name) => {
                let library = &self.libraries[*name];
                let mut children = self.library_members(name);
                children.extend(self.inherited(&Key::Library((*name).to_owned()), visited));
                let kind = if library.flags & 0x0200 != 0 { SymbolKind::INTERFACE }
                    else if library.flags & 0x4000 != 0 { SymbolKind::ENUM } else { SymbolKind::CLASS };
                let parameters = if library.type_parameters.is_empty() { String::new() }
                    else { format!("<{}>", library.type_parameters.join(", ")) };
                let (range, selection) = self.library_ranges(name, None);
                (format!("{}{parameters}", library.name), String::new(), kind, range, selection,
                    library.deprecated, self.uris[*name].clone(), children)
            }
            Element::LibraryMember(name, index) => {
                let m = &self.libraries[*name].members[*index];
                let mut label = m.name.clone();
                if m.method {
                    label.push_str(&format!("({})", m.parameters.join(", ")));
                    if !m.type_parameters.is_empty() {
                        label.push_str(&format!(" <{}>", m.type_parameters.join(", ")));
                    }
                }
                let kind = match (m.method, m.constructor) {
                    (true, true) => SymbolKind::CONSTRUCTOR,
                    (true, false) => SymbolKind::METHOD,
                    _ if m.flags & 0x4000 != 0 => SymbolKind::ENUM_MEMBER,
                    _ if m.flags & ACC_STATIC != 0 && m.flags & ACC_FINAL != 0 => SymbolKind::CONSTANT,
                    _ => SymbolKind::FIELD,
                };
                let (range, selection) = self.library_ranges(name, Some(m));
                (label, detail(&name.replace('$', ".")), kind, range, selection, m.deprecated, self.uris[*name].clone(), Vec::new())
            }
        };
        let mut out = Map::new();
        out.insert("uri".into(), json!(uri));
        out.insert("name".into(), json!(name));
        out.insert("detail".into(), json!(detail));
        out.insert("kind".into(), json!(kind));
        if deprecated {
            if self.tags {
                out.insert("tags".into(), json!([1]));
            } else {
                out.insert("deprecated".into(), json!(true));
            }
        }
        out.insert("range".into(), json!(range));
        out.insert("selectionRange".into(), json!(selection));
        if !children.is_empty() {
            let children: Vec<Value> = children.iter().filter_map(|c| self.symbol(c, visited)).collect();
            out.insert("children".into(), json!(children));
        }
        Some(Value::Object(out))
    }

    /// Where the attached source, if any, declares a library type or its member.
    fn library_ranges(&self, name: &str, member: Option<&LibraryMember>) -> (Range, Range) {
        let find = || {
            let file = self.sources.get(&self.libraries[name].source)?;
            let chain: Vec<&str> = name.rsplit('.').next()?.split('$').collect();
            let ty = binary_type(&file.unit.types, &chain)?;
            let declared = |m: &LibraryMember, parameters: &[String]| ty.members.iter().find_map(|d| match d {
                Member::Method(d) if m.method && d.constructor == m.constructor && d.name == m.name
                    && erased(&d.params) == erased(parameters) => Some((d.source, d.name_range)),
                Member::Field(d) if !m.method && d.name == m.name => Some((d.source, d.name_range)),
                _ => None,
            });
            let (source, name) = member.and_then(|m| declared(m, &m.parameters).or_else(|| {
                // The constructor of an inner class also takes the outer instance.
                m.parameters.get(1..).filter(|_| m.constructor).and_then(|p| declared(m, p))
            })).unwrap_or((ty.source, ty.name_range));
            Some((file.range(source), file.range(name)))
        };
        find().unwrap_or_default()
    }
}

/// The name a type has in the qualified names of its members.
fn type_name(t: &TypeDecl) -> String {
    if t.anonymous { type_label(t) } else { t.name.clone() }
}

/// Every type of a unit, local ones included, with its qualified name.
fn each_type<'a>(types: &'a [TypeDecl], qualifier: &str, visit: &mut dyn FnMut(&'a TypeDecl, &str)) {
    for t in types {
        let qualified = joined(qualifier, &type_name(t));
        visit(t, &qualified);
        for member in &t.members {
            match member {
                Member::Type(t) => each_type(std::slice::from_ref(t), &qualified, visit),
                Member::Method(m) => each_type(&m.children, &joined(&qualified, &short_method(m)), visit),
                Member::Field(f) => each_type(&f.children, &joined(&qualified, &f.name), visit),
                Member::Initializer(i) => each_type(&i.children, &joined(&qualified, "{...}"), visit),
            }
        }
    }
}

/// The declaration in `file` of a type the compiler reports.
fn declared_at(file: &File, e: &Elem) -> Option<usize> {
    let mut found = None;
    each_type(&file.unit.types, "", &mut |t, _| {
        let same = if e.anonymous {
            t.anonymous && e.range.is_some_and(|r| r.to_lsp().end == file.range(t.source).end)
        } else {
            e.name_range.is_some_and(|r| r.to_lsp().start == file.range(t.name_range).start)
        };
        if same {
            found = Some(t.name_range.0);
        }
    });
    found
}

pub async fn extended_document_symbols(d: &Dispatcher, uri: &Url, generated: bool) -> Vec<Value> {
    let sem = Semantic::new(d).await;
    let mut outline = Outline {
        files: HashMap::new(), supertypes: HashMap::new(), libraries: HashMap::new(),
        sources: HashMap::new(), uris: HashMap::new(), tags: super::client_caps::symbol_tags(),
    };
    let mut names = Vec::new();
    let binary = ClassFileRef::parse(uri.as_str());
    if let Some(reference) = &binary {
        let class = reference.class_file.trim_end_matches(".class");
        names.push(joined(&reference.package, class));
    } else {
        let mut work = vec![uri.to_string()];
        // Declarations of supertypes, resolved once their files are read.
        let mut facts = Vec::new();
        while let Some(next) = work.pop() {
            if outline.files.contains_key(&next) {
                continue;
            }
            let Ok(url) = Url::parse(&next) else { continue };
            let Some(text) = super::document_text(d, &url).await else { continue };
            let unit = if generated { unit_with_generated(d, &url, &text).await } else { java_model::parse(&text) };
            outline.files.insert(next.clone(), File::new(text, unit));
            let Some((types, supertypes)) = sem.file_types(&next).await else { continue };
            work.extend(supertypes.values().filter(|e| e.has_source_location()).filter_map(|e| e.uri.clone()));
            facts.push((next, types, supertypes));
        }
        for (file, types, supertypes) in &facts {
            for t in types {
                let Some(offset) = declared_at(&outline.files[file], t) else { continue };
                let mut key = |key: &String| {
                    let e = supertypes.get(key)?;
                    if e.from_source {
                        let uri = e.uri.clone()?;
                        let offset = declared_at(outline.files.get(&uri)?, e)?;
                        return Some(Key::Source(uri, offset));
                    }
                    let name = e.fqn.clone().filter(|n| n != "java.lang.Object")?;
                    names.push(name.clone());
                    Some(Key::Library(name))
                };
                let found = Supertypes {
                    interfaces: t.interface_keys.iter().filter_map(&mut key).collect(),
                    superclass: t.superclass_key.as_ref().and_then(&mut key),
                };
                outline.supertypes.insert(Key::Source(file.clone(), offset), found);
            }
        }
    }
    names.sort();
    names.dedup();
    if !names.is_empty() {
        let mut found = sem.library_types(uri.as_str(), &names).await.unwrap_or_default();
        outline.libraries = serde_json::from_value(found["types"].take()).unwrap_or_default();
        let sources: HashMap<String, String> = serde_json::from_value(found["sources"].take()).unwrap_or_default();
        outline.sources = sources.into_iter().map(|(name, text)| {
            let unit = java_model::parse(&text);
            (name, File::new(text, unit))
        }).collect();
    }
    let project = {
        let ws = d.workspace.read().unwrap_or_else(|e| e.into_inner());
        super::java_element::project_of(&ws, Some(uri.as_str()))
    };
    for (name, library) in &outline.libraries {
        let key = |n: &String| (n != "java.lang.Object").then(|| Key::Library(n.clone()));
        outline.supertypes.insert(Key::Library(name.clone()), Supertypes {
            interfaces: library.interfaces.iter().filter_map(key).collect(),
            superclass: library.superclass.as_ref().and_then(key),
        });
        let ws = d.workspace.read().unwrap_or_else(|e| e.into_inner());
        outline.uris.insert(name.clone(), super::navigation::class_file_uri(&ws, &project, &library.class_file));
    }
    let package = |name: &str, range: Range| json!({
        "name": name, "detail": "", "kind": SymbolKind::PACKAGE, "range": range, "selectionRange": range,
    });
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    if binary.is_some() {
        let Some(library) = names.first().and_then(|n| outline.libraries.get(n)) else { return out };
        // Without a source there is only the outline of the decompiled one, which has no inherited members.
        let Some(file) = outline.sources.get(&library.source) else { return decompiled(d, uri).await };
        if let Some(p) = &file.unit.package {
            let mut symbol = package(&p.name, file.range((p.source.0, p.source.0 + 6)));
            symbol["children"] = json!([]);
            out.push(symbol);
        }
        out.extend(outline.symbol(&Element::LibraryType(&names[0]), &mut visited));
        return out;
    }
    let Some((uri, file)) = outline.files.get_key_value(uri.as_str()) else { return out };
    if let Some(p) = &file.unit.package {
        out.push(package(&p.name, file.range(p.source)));
    }
    let qualifier = file.unit.package.as_ref().map_or("", |p| p.name.as_str());
    for t in &file.unit.types {
        out.extend(outline.symbol(&Element::Type(uri, t, joined(qualifier, &type_name(t))), &mut visited));
    }
    out
}

async fn decompiled(d: &Dispatcher, uri: &Url) -> Vec<Value> {
    fn locate(symbol: &mut Value, uri: &str) {
        symbol["uri"] = json!(uri);
        for child in symbol["children"].as_array_mut().into_iter().flatten() {
            locate(child, uri);
        }
    }
    let Some((text, _)) = super::navigation::class_file_document(d, uri.as_str()).await else { return Vec::new() };
    let mut out = super::document_symbol::hierarchical_symbols(&text);
    for symbol in &mut out {
        locate(symbol, uri.as_str());
    }
    out
}
