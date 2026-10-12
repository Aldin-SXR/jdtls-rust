//! Port of `org.eclipse.jdt.internal.corext.dom.CodeScopeBuilder`: the names
//! in use in the blocks of a body declaration.

use crate::refactoring::{accept, Visitor};
use crate::semantic_ast::{Node, NodeKind};

#[derive(Clone, Debug)]
struct ScopeData {
    parent: Option<usize>,
    start: usize,
    length: usize,
    names: Vec<String>,
    children: Vec<usize>,
    cursor: i64,
}

/// A tree of `CodeScopeBuilder.Scope`s; a scope is its index.
#[derive(Clone, Debug, Default)]
pub struct Scopes {
    scopes: Vec<ScopeData>,
}

impl Scopes {
    fn add(&mut self, parent: Option<usize>, start: usize, length: usize) -> usize {
        self.scopes.push(ScopeData { parent, start, length, names: Vec::new(), children: Vec::new(), cursor: 0 });
        let id = self.scopes.len() - 1;
        if let Some(p) = parent {
            self.scopes[p].children.push(id);
        }
        id
    }

    /// `CodeScopeBuilder.perform(node, ignoreBinding)`: the root scope.
    pub fn perform(node: Node<'_>, ignore: Option<&str>) -> (Scopes, usize) {
        let mut scopes = Scopes::default();
        let root = scopes.add(None, node.start(), node.length());
        let mut builder = Builder { scopes: &mut scopes, stack: Vec::new(), current: root, ignore };
        accept(node, &mut builder);
        (scopes, root)
    }

    pub fn parent(&self, scope: usize) -> Option<usize> {
        self.scopes[scope].parent
    }

    pub fn set_cursor(&mut self, scope: usize, offset: usize) {
        self.scopes[scope].cursor = offset as i64;
    }

    /// `findScope(start, length)`.
    pub fn find_scope(&self, scope: usize, start: usize, length: usize) -> Option<usize> {
        let s = &self.scopes[scope];
        if s.start <= start && start + length <= s.start + s.length {
            for &child in &s.children {
                if let Some(found) = self.find_scope(child, start, length) {
                    return Some(found);
                }
            }
            return Some(scope);
        }
        None
    }

    /// `createName(candidate, add)`.
    pub fn create_name(&mut self, scope: usize, candidate: &str, add: bool) -> String {
        let mut i = 1;
        let mut result = candidate.to_owned();
        while self.is_in_use(scope, &result) {
            result = format!("{candidate}{i}");
            i += 1;
        }
        if add {
            self.scopes[scope].names.push(result.clone());
        }
        result
    }

    /// `isInUse(name)`.
    pub fn is_in_use(&self, scope: usize, name: &str) -> bool {
        if self.internal_is_in_use(scope, name) {
            return true;
        }
        let s = &self.scopes[scope];
        s.children.iter().any(|&c| s.cursor < self.scopes[c].start as i64 && self.is_in_use_down(c, name))
    }

    fn internal_is_in_use(&self, scope: usize, name: &str) -> bool {
        let s = &self.scopes[scope];
        if s.names.iter().any(|n| n == name) {
            return true;
        }
        s.parent.is_some_and(|p| self.internal_is_in_use(p, name))
    }

    fn is_in_use_down(&self, scope: usize, name: &str) -> bool {
        let s = &self.scopes[scope];
        s.names.iter().any(|n| n == name) || s.children.iter().any(|&c| self.is_in_use_down(c, name))
    }
}

struct Builder<'s, 'i> {
    scopes: &'s mut Scopes,
    stack: Vec<usize>,
    current: usize,
    ignore: Option<&'i str>,
}

impl Builder<'_, '_> {
    fn open(&mut self, n: Node<'_>) {
        self.stack.push(self.current);
        self.current = self.scopes.add(Some(self.current), n.start(), n.length());
    }

    fn close(&mut self) {
        self.current = self.stack.pop().expect("scope stack");
    }

    fn add_name(&mut self, name: String) {
        self.scopes.scopes[self.current].names.push(name);
    }
}

impl<'a> Visitor<'a> for Builder<'_, '_> {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        !n.is(NodeKind::Javadoc)
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        match n.kind() {
            NodeKind::CatchClause | NodeKind::Block | NodeKind::ForStatement => {
                self.open(n);
                true
            }
            NodeKind::SimpleName => {
                if self.ignore.is_some() && n.binding().is_some_and(|b| Some(b.key()) == self.ignore) {
                    return false;
                }
                self.add_name(n.identifier());
                false
            }
            NodeKind::QualifiedName => {
                // only consider the left most identifier.
                if let Some(q) = n.child("qualifier") {
                    accept(q, self);
                }
                false
            }
            NodeKind::MethodInvocation => {
                match n.child("expression") {
                    None => {
                        if let Some(name) = n.child("name") {
                            if self.ignore.is_none() || name.binding().is_none_or(|b| Some(b.key()) != self.ignore) {
                                accept(name, self);
                            }
                        }
                    }
                    Some(receiver) => accept(receiver, self),
                }
                for a in n.list("arguments") {
                    accept(a, self);
                }
                false
            }
            NodeKind::TypeDeclarationStatement => {
                if let Some(name) = n.child("declaration").and_then(|d| d.child("name")) {
                    self.add_name(name.identifier());
                }
                false
            }
            _ => true,
        }
    }

    fn end_visit(&mut self, n: Node<'a>) {
        if matches!(n.kind(), NodeKind::CatchClause | NodeKind::Block | NodeKind::ForStatement) {
            self.close();
        }
    }
}
