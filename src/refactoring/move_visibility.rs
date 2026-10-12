//! Port of the parts of `MemberVisibilityAdjustor` the move refactorings use: the outgoing
//! adjustments (members referenced from the moved element must stay visible from its new
//! location) and the incoming ones (the moved element must stay visible from its references).

use std::collections::HashSet;
use std::sync::Arc;

use crate::correction::edit::Env;
use crate::correction::modifier_corrections::{rewrite_field_modifiers, set_modifiers};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

/// The visibility keyword of an adjustment (`None` is the package-private default).
pub type Keyword = Option<&'static str>;

pub const VISIBILITY_MODIFIERS: i32 = modifier::PUBLIC | modifier::PRIVATE | modifier::PROTECTED;

/// `keywordToVisibility(keyword)`.
pub fn keyword_flag(keyword: Keyword) -> i32 {
    match keyword {
        Some("public") => modifier::PUBLIC,
        Some("protected") => modifier::PROTECTED,
        Some("private") => modifier::PRIVATE,
        _ => 0,
    }
}

/// `MemberVisibilityAdjustor.hasLowerVisibility(modifiers, threshold)`.
pub fn has_lower_visibility(modifiers: i32, threshold: i32) -> bool {
    if threshold & modifier::PRIVATE != 0 {
        false
    } else if threshold & modifier::PUBLIC != 0 {
        modifiers & modifier::PUBLIC == 0
    } else if threshold & modifier::PROTECTED != 0 {
        modifiers & modifier::PROTECTED == 0 && modifiers & modifier::PUBLIC == 0
    } else {
        modifiers & modifier::PRIVATE != 0
    }
}

/// A computed adjustment of one member's visibility.
#[derive(Clone)]
pub struct Adjustment {
    /// The unit holding the declaration.
    pub ast: Arc<Ast>,
    /// The declaration: a method, a type or a field's fragment.
    pub declaration: NodeId,
    pub keyword: Keyword,
    /// Key of the adjusted member.
    pub key: String,
}

impl Adjustment {
    /// `rewriteVisibility`: sets the visibility of the member in `rw`.
    pub fn rewrite(&self, rw: &mut ASTRewrite) {
        let visibility = keyword_flag(self.keyword);
        let declaration = self.ast.node(self.declaration);
        if declaration.is(NodeKind::VariableDeclarationFragment) {
            if let Some(field) = declaration.parent().filter(|p| p.is(NodeKind::FieldDeclaration)) {
                rewrite_field_modifiers(rw, field, declaration, visibility, VISIBILITY_MODIFIERS);
            }
        } else {
            set_modifiers(rw, RNode::Orig(declaration.id), visibility, VISIBILITY_MODIFIERS);
        }
    }
}

/// The element the moved member is referenced from (`fReferencing`).
pub enum Referencing<'a> {
    /// The destination type.
    Type { binding: BindingRef<'a>, uri: String },
    /// The destination package (move to a new type).
    Package(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Type,
    Field,
    Method,
}

/// The data of a referenced member the thresholds need.
struct Member {
    kind: Kind,
    flags: i32,
    uri: String,
    package: String,
    /// The declaring types, innermost first (keys).
    declaring_chain: Vec<String>,
    declaring_is_interface: bool,
    is_enum_constant: bool,
    key: String,
}

fn type_key(b: BindingRef<'_>) -> String {
    b.type_declaration().unwrap_or(b).key().to_owned()
}

fn supertypes(b: BindingRef<'_>) -> HashSet<String> {
    fn visit(b: BindingRef<'_>, out: &mut HashSet<String>) {
        let b = b.type_declaration().unwrap_or(b);
        if let Some(s) = b.superclass() {
            if out.insert(type_key(s)) {
                visit(s, out);
            }
        }
        for i in b.interfaces() {
            if out.insert(type_key(i)) {
                visit(i, out);
            }
        }
    }
    let mut out = HashSet::new();
    visit(b, &mut out);
    out
}

fn outermost_key(chain: &[String], own: &str) -> String {
    chain.last().cloned().unwrap_or_else(|| own.to_owned())
}

impl Referencing<'_> {
    /// `getVisibilityThreshold` / `computeOutgoingVisibilityThreshold` for a member.
    fn threshold(&self, member: &Member) -> Keyword {
        match self {
            Referencing::Package(package) => {
                if &member.package == package {
                    None
                } else {
                    Some("public")
                }
            }
            Referencing::Type { binding, uri } => {
                let referencing_key = type_key(*binding);
                let referencing_package = binding.package_name().unwrap_or("");
                let supers = supertypes(*binding);
                let same_unit = &member.uri == uri;
                let same_package = member.package == referencing_package;
                match member.kind {
                    Kind::Field => {
                        if member.declaring_chain.first() == Some(&referencing_key) {
                            return Some("private");
                        }
                        if member.declaring_chain.first().is_some_and(|d| supers.contains(d)) {
                            return Some("protected");
                        }
                        if same_unit {
                            Some("private")
                        } else if same_package {
                            None
                        } else {
                            Some("public")
                        }
                    }
                    Kind::Method => {
                        if member.declaring_chain.iter().any(|d| *d == referencing_key) {
                            return Some("private");
                        }
                        if member.declaring_chain.first().is_some_and(|d| supers.contains(d)) {
                            return Some("protected");
                        }
                        if same_unit {
                            let referenced_outer = outermost_key(&member.declaring_chain, "");
                            let mut chain: Vec<String> = Vec::new();
                            let mut current = binding.declaring_class();
                            while let Some(c) = current {
                                chain.push(type_key(c));
                                current = c.declaring_class();
                            }
                            let referencing_outer = chain.last().cloned().unwrap_or(referencing_key);
                            if referenced_outer != referencing_outer {
                                None
                            } else {
                                Some("private")
                            }
                        } else if same_package {
                            None
                        } else {
                            Some("public")
                        }
                    }
                    Kind::Type => {
                        // `referencing.equals(referenced.getDeclaringType())`
                        if member.declaring_chain.first() == Some(&referencing_key) {
                            return Some("private");
                        }
                        if supers.contains(&member.key) {
                            return None;
                        }
                        if same_unit {
                            if member.declaring_chain.is_empty() {
                                Some("private")
                            } else {
                                None
                            }
                        } else if same_package {
                            None
                        } else {
                            Some("public")
                        }
                    }
                }
            }
        }
    }
}

/// The unit of the declaration of `member` (the moved code's unit or the unit declaring it).
async fn locate<'a>(env: &Env<'_>, ast: &Arc<Ast>, member: BindingRef<'a>) -> Option<(Arc<Ast>, NodeId)> {
    let key = member.key();
    if let Some(node) = ast.binding_by_key(key).and_then(|b| b.declaring_node()) {
        return Some((ast.clone(), node.id));
    }
    // The top-level type declaring the member.
    let mut top = if member.is_type() { Some(member) } else { member.declaring_class() }?;
    while let Some(outer) = top.declaring_class() {
        top = outer;
    }
    let qualified = top.type_declaration().unwrap_or(top).qualified_name().to_owned();
    let (other, _) = super::move_static::find_type(env, ast, &qualified).await?;
    let node = other.binding_by_key(key).and_then(|b| b.declaring_node())?;
    let id = node.id;
    Some((other, id))
}

async fn describe(env: &Env<'_>, ast: &Arc<Ast>, b: BindingRef<'_>) -> Option<(Member, Arc<Ast>, NodeId)> {
    let kind = if b.is_type() {
        Kind::Type
    } else if b.is_method() {
        Kind::Method
    } else if b.is_variable() && b.is_field() {
        Kind::Field
    } else {
        return None;
    };
    // `isBinary() / isReadOnly()`
    let declaring = if kind == Kind::Type { b.declaring_class() } else { Some(b.declaring_class()?) };
    if !(if kind == Kind::Type { b.is_from_source() } else { declaring.is_some_and(|d| d.is_from_source()) }) {
        return None;
    }
    let (unit, declaration) = locate(env, ast, b).await?;
    let mut chain = Vec::new();
    let mut current = declaring;
    while let Some(c) = current {
        chain.push(type_key(c));
        current = c.declaring_class();
    }
    let package = if kind == Kind::Type { b.type_declaration().unwrap_or(b).package_name() } else { declaring.and_then(|d| d.package_name()) };
    let member = Member {
        kind,
        flags: b.modifiers(),
        uri: unit.uri.clone(),
        package: package.unwrap_or("").to_owned(),
        declaring_chain: chain,
        declaring_is_interface: declaring.is_some_and(|d| d.is_interface() || d.is_annotation()),
        is_enum_constant: b.is_enum_constant(),
        key: b.type_declaration().filter(|_| kind == Kind::Type).unwrap_or(b).key().to_owned(),
    };
    Some((member, unit, declaration))
}

/// The adjustment collector (`MemberVisibilityAdjustor.fAdjustments`).
#[derive(Default)]
pub struct Adjustments {
    pub items: Vec<Adjustment>,
}

impl Adjustments {
    /// `needsVisibilityAdjustments(member, threshold, adjustments)`.
    pub fn needs(&self, key: &str, threshold: Keyword) -> bool {
        match self.items.iter().find(|a| a.key == key) {
            Some(existing) => has_lower_visibility(keyword_flag(existing.keyword), keyword_flag(threshold)),
            None => true,
        }
    }

    pub fn put(&mut self, adjustment: Adjustment) {
        match self.items.iter_mut().find(|a| a.key == adjustment.key) {
            Some(existing) => *existing = adjustment,
            None => self.items.push(adjustment),
        }
    }

    /// The guarded `fAdjustments.put(member, new OutgoingMemberVisibilityAdjustment(member, keyword, ..))`
    /// of the instance method processor (`hasLowerVisibility(flags, keyword) &&
    /// needsVisibilityAdjustments(member, keyword, adjustments)`). `ast` is the unit of the
    /// processed element. Returns `false` when the member cannot be adjusted (binary, unknown).
    pub async fn put_outgoing(&mut self, env: &Env<'_>, ast: &Arc<Ast>, member: BindingRef<'_>, keyword: Keyword) -> bool {
        let Some((m, unit, declaration)) = describe(env, ast, member).await else { return false };
        if has_lower_visibility(member.modifiers(), keyword_flag(keyword)) && self.needs(&m.key, keyword) {
            self.put(Adjustment { ast: unit, declaration, keyword, key: m.key });
        }
        true
    }

    pub fn remove(&mut self, key: &str) {
        self.items.retain(|a| a.key != key);
    }

    pub fn contains(&self, key: &str) -> bool {
        self.items.iter().any(|a| a.key == key)
    }

    /// `adjustIncomingVisibility(referencing, referencedMovedElement)`.
    pub async fn adjust_incoming(&mut self, env: &Env<'_>, ast: &Arc<Ast>, referencing: &Referencing<'_>, moved: BindingRef<'_>) {
        let Some((member, unit, declaration)) = describe(env, ast, moved).await else { return };
        if member.declaring_is_interface || member.is_enum_constant {
            return;
        }
        let threshold = referencing.threshold(&member);
        if has_lower_visibility(member.flags, keyword_flag(threshold)) && self.needs(&member.key, threshold) {
            self.put(Adjustment { ast: unit, declaration, keyword: threshold, key: member.key });
        }
    }

    /// `adjustOutgoingVisibilityChain(member)`.
    async fn adjust_outgoing_chain(&mut self, env: &Env<'_>, ast: &Arc<Ast>, referencing: &Referencing<'_>, referenced: BindingRef<'_>, referenced_key: &str, moved_keys: &HashSet<String>) {
        let mut current = Some(referenced);
        while let Some(b) = current {
            let Some((member, unit, declaration)) = describe(env, ast, b).await else { break };
            // `isInsideMovedMember`
            if moved_keys.contains(&member.key) || member.declaring_chain.iter().any(|d| moved_keys.contains(d)) {
                break;
            }
            if member.flags & modifier::PUBLIC == 0 {
                let threshold = referencing.threshold(&member);
                let mut adjust = true;
                if member.declaring_is_interface || member.is_enum_constant {
                    adjust = false;
                }
                if member.declaring_chain.first().is_some_and(|d| d == referenced_key) {
                    adjust = false;
                }
                if adjust && has_lower_visibility(member.flags, keyword_flag(threshold)) && self.needs(&member.key, threshold) {
                    self.put(Adjustment { ast: unit.clone(), declaration, keyword: threshold, key: member.key.clone() });
                }
            }
            current = if b.is_type() { b.declaring_class() } else { b.declaring_class() };
        }
    }

    /// The outgoing adjustments of the moved element `moved` (searching its types, fields and
    /// methods referenced from inside, `searchReferencedTypes/Fields/Methods`).
    pub async fn adjust_outgoing(&mut self, env: &Env<'_>, ast: &Arc<Ast>, referencing: &Referencing<'_>, moved: Node<'_>, moved_key: &str) {
        let mut moved_keys: HashSet<String> = HashSet::new();
        moved_keys.insert(moved_key.to_owned());
        // the keys of everything declared inside the moved element
        for n in moved.descendants() {
            if matches!(n.kind(), NodeKind::MethodDeclaration | NodeKind::VariableDeclarationFragment) || n.kind().is_abstract_type_declaration() {
                if let Some(b) = n.binding() {
                    moved_keys.insert(b.type_declaration().or_else(|| b.method_declaration()).or_else(|| b.variable_declaration()).unwrap_or(b).key().to_owned());
                }
            }
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut referenced: Vec<BindingRef<'_>> = Vec::new();
        for n in moved.descendants() {
            let binding = match n.kind() {
                NodeKind::SimpleName => n.binding(),
                NodeKind::MethodInvocation => n.method_binding(),
                _ => None,
            };
            let Some(b) = binding else { continue };
            let b = if b.is_method() {
                b.method_declaration().unwrap_or(b)
            } else if b.is_variable() {
                if !b.is_field() {
                    continue;
                }
                b.variable_declaration().unwrap_or(b)
            } else if b.is_type() && !b.is_type_variable() && !b.is_array() && !b.is_primitive() {
                b.type_declaration().unwrap_or(b)
            } else {
                continue;
            };
            if seen.insert(b.key().to_owned()) {
                referenced.push(b);
            }
        }
        for b in referenced {
            if b.is_method() && b.is_constructor() {
                continue;
            }
            self.adjust_outgoing_chain(env, ast, referencing, b, moved_key, &moved_keys).await;
        }
    }
}
