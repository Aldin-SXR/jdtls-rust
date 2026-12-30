//! `SuperTypeConstraintsCreator`, `SuperTypeConstraintsModel` and
//! `ExtractInterfaceConstraintsSolver`: which references to a type can name its
//! new interface instead.
//!
//! The model spans the ASTs of several units, so types, methods and variables
//! are compared by binding key.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use crate::semantic_ast::{bflag, Ast, BindingRef, Node, NodeId, NodeKind};

type Cv = usize;

/// The key of the type's erasure (`TType.getErasure()`).
pub fn erasure_key(t: BindingRef<'_>) -> String {
    let e = t.erasure().unwrap_or(t);
    e.type_declaration().unwrap_or(e).key().to_owned()
}

/// `TType`, reduced to what the solver compares.
#[derive(Clone)]
struct Ty<'a> {
    binding: Option<BindingRef<'a>>,
    key: String,
    erasure: String,
    supers: Rc<HashSet<String>>,
}

impl Ty<'_> {
    fn is_null(&self) -> bool {
        self.binding.is_some_and(|b| b.is_null_type())
    }

    /// `canAssignTo` / `isSubType` of the erasures.
    fn assignable(&self, target: &Ty<'_>) -> bool {
        self.erasure == target.erasure || target.erasure == "Ljava/lang/Object;" || self.supers.contains(&target.erasure)
    }
}

/// `SuperTypeSet`.
#[derive(Clone)]
enum TypeSet<'a> {
    Universe,
    Empty,
    Single(Ty<'a>),
    /// Subtype and supertype.
    Tuple(Ty<'a>, Ty<'a>),
}

impl<'a> TypeSet<'a> {
    /// `restrictedTo(set)`; `None` when the set stays as it is.
    fn restricted_to(&self, set: &TypeSet<'a>) -> Option<TypeSet<'a>> {
        match (self, set) {
            (TypeSet::Empty, _) | (_, TypeSet::Universe) => None,
            (TypeSet::Universe, _) => Some(set.clone()),
            (_, TypeSet::Empty) => Some(TypeSet::Empty),
            (TypeSet::Single(t), TypeSet::Single(r)) => (!t.is_null() && !t.assignable(r)).then_some(TypeSet::Empty),
            (TypeSet::Single(t), TypeSet::Tuple(sub, sup)) => (!t.is_null() && !t.assignable(sup)).then(|| TypeSet::Single(sub.clone())),
            (TypeSet::Tuple(sub, sup), TypeSet::Single(r)) => (!sub.assignable(r) || !sup.assignable(r)).then(|| TypeSet::Single(sub.clone())),
            (TypeSet::Tuple(..), TypeSet::Tuple(..)) => None,
        }
    }

    /// `chooseSingleType()`.
    fn choose(&self) -> Option<&Ty<'a>> {
        match self {
            TypeSet::Universe | TypeSet::Empty => None,
            TypeSet::Single(t) | TypeSet::Tuple(_, t) => Some(t),
        }
    }
}

/// Identity of the constraint variables of `typeconstraints2`.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    /// Unit, start, length and type of a type reference.
    Type(usize, usize, usize, String),
    Immutable(String),
    Independent(usize),
    Parameter(String, usize),
    Return(String),
    Variable(String),
}

struct Var<'a> {
    key: Key,
    ty: Ty<'a>,
    set: Option<usize>,
    /// Constraints that mention the variable.
    usage: Vec<usize>,
}

/// A type reference that can name the interface.
pub struct Occurrence<'a> {
    /// Index of the unit.
    pub unit: usize,
    pub start: usize,
    pub length: usize,
    pub estimate: BindingRef<'a>,
}

pub struct Model<'a> {
    asts: &'a [std::sync::Arc<Ast>],
    /// Erasure keys of the type and its new interface, and the interface's name.
    sub: String,
    sup: String,
    name: String,
    vars: Vec<Var<'a>>,
    index: HashMap<Key, Cv>,
    /// `SubTypeConstraint2` / `CovariantTypeConstraint`: left <= right.
    constraints: Vec<(Cv, Cv)>,
    known: HashSet<(Cv, Cv)>,
    conditionals: Vec<(Cv, Cv, Cv)>,
    sets: Vec<Vec<Cv>>,
    estimates: Vec<TypeSet<'a>>,
    supers: HashMap<String, Rc<HashSet<String>>>,
    nodes: HashMap<(usize, NodeId), Cv>,
    unit: usize,
    methods: Vec<Node<'a>>,
}

impl<'a> Model<'a> {
    pub fn new(asts: &'a [std::sync::Arc<Ast>], sub: String, sup: String, name: String) -> Self {
        Model {
            asts,
            sub,
            sup,
            name,
            vars: Vec::new(),
            index: HashMap::new(),
            constraints: Vec::new(),
            known: HashSet::new(),
            conditionals: Vec::new(),
            sets: Vec::new(),
            estimates: Vec::new(),
            supers: HashMap::new(),
            nodes: HashMap::new(),
            unit: 0,
            methods: Vec::new(),
        }
    }

    /// Records the constraints of every unit and returns the replaceable references.
    pub fn solve(mut self) -> Vec<Occurrence<'a>> {
        for unit in 0..self.asts.len() {
            self.unit = unit;
            self.walk(self.asts[unit].root());
        }
        for (expression, then, other) in std::mem::take(&mut self.conditionals) {
            self.equal(Some(then), Some(other));
            self.equal(Some(expression), Some(then));
            self.equal(Some(expression), Some(other));
        }
        self.estimate();
        self.process();
        let mut out = Vec::new();
        for var in &self.vars {
            let Key::Type(unit, start, length, _) = var.key else { continue };
            let Some(estimate) = var.set.and_then(|s| self.estimates[s].choose()) else { continue };
            if estimate.erasure == self.sup && var.ty.erasure != self.sup {
                if let Some(binding) = estimate.binding {
                    out.push(Occurrence { unit, start, length, estimate: binding });
                }
            }
        }
        out.sort_by_key(|o| (o.unit, o.start));
        out
    }

    // ─── Solver ───────────────────────────────────────────────────────────────

    /// `ExtractInterfaceConstraintsSolver.computeTypeEstimate`.
    fn type_estimate(&mut self, cv: Cv) -> TypeSet<'a> {
        let ty = self.vars[cv].ty.clone();
        if !matches!(self.vars[cv].key, Key::Immutable(_)) && ty.erasure == self.sub {
            for t in ty.binding.map(|b| b.interfaces()).unwrap_or_default() {
                if t.name().starts_with(&self.name) && erasure_key(t) == self.sup {
                    let sup = self.ty(t);
                    return TypeSet::Tuple(ty, sup);
                }
            }
        }
        TypeSet::Single(ty)
    }

    fn estimate(&mut self) {
        for cv in 0..self.vars.len() {
            if self.vars[cv].set.is_none() {
                self.vars[cv].set = Some(self.sets.len());
                self.sets.push(vec![cv]);
            }
        }
        for set in 0..self.sets.len() {
            let mut estimate = TypeSet::Universe;
            for cv in self.sets[set].clone() {
                let own = self.type_estimate(cv);
                if let Some(e) = estimate.restricted_to(&own) {
                    estimate = e;
                }
            }
            self.estimates.push(estimate);
        }
    }

    fn process(&mut self) {
        let mut queue: VecDeque<Cv> = (0..self.vars.len()).collect();
        while let Some(cv) = queue.pop_front() {
            for i in self.vars[cv].usage.clone() {
                let (left, right) = self.constraints[i];
                let (Some(l), Some(r)) = (self.vars[left].set, self.vars[right].set) else { continue };
                if let Some(e) = self.estimates[l].restricted_to(&self.estimates[r]) {
                    self.estimates[l] = e;
                    queue.extend(self.sets[l].iter().copied());
                }
            }
        }
    }

    // ─── Model ────────────────────────────────────────────────────────────────

    fn ty(&mut self, b: BindingRef<'a>) -> Ty<'a> {
        let erasure = erasure_key(b);
        let supers = match self.supers.get(&erasure) {
            Some(s) => s.clone(),
            None => {
                let mut out = HashSet::new();
                let mut todo = vec![b];
                while let Some(t) = todo.pop() {
                    let declaration = t.erasure().and_then(|e| e.type_declaration()).unwrap_or(t);
                    for source in [t, declaration] {
                        for s in source.superclass().into_iter().chain(source.interfaces()) {
                            if out.insert(erasure_key(s)) {
                                todo.push(s);
                            }
                        }
                    }
                }
                let out = Rc::new(out);
                self.supers.insert(erasure.clone(), out.clone());
                out
            }
        };
        Ty { binding: Some(b), key: b.key().to_owned(), erasure, supers }
    }

    fn var(&mut self, key: Key, ty: Ty<'a>) -> Cv {
        if let Some(cv) = self.index.get(&key) {
            return *cv;
        }
        self.vars.push(Var { key: key.clone(), ty, set: None, usage: Vec::new() });
        self.index.insert(key, self.vars.len() - 1);
        self.vars.len() - 1
    }

    /// The element type of arrays, when `isConstrainedType`.
    fn constrained(&mut self, t: Option<BindingRef<'a>>) -> Option<Ty<'a>> {
        let t = t?;
        let t = if t.is_array() { t.element_type()? } else { t };
        (!t.has(bflag::SYNTHETIC) && !t.is_primitive()).then(|| self.ty(t))
    }

    fn immutable(&mut self, t: Option<BindingRef<'a>>) -> Option<Cv> {
        let ty = self.constrained(t)?;
        Some(self.var(Key::Immutable(ty.key.clone()), ty))
    }

    fn throwable(&mut self) -> Cv {
        let key = "Ljava/lang/Throwable;".to_owned();
        let ty = Ty { binding: None, key: key.clone(), erasure: key.clone(), supers: Rc::default() };
        self.var(Key::Immutable(key), ty)
    }

    fn independent(&mut self, t: Option<BindingRef<'a>>) -> Option<Cv> {
        let ty = self.constrained(t)?;
        Some(self.var(Key::Independent(self.vars.len()), ty))
    }

    fn declaring_type(&mut self, t: BindingRef<'a>) -> Cv {
        let t = if t.is_array() { t.element_type().unwrap_or(t) } else { t };
        let ty = self.ty(t.type_declaration().unwrap_or(t));
        self.var(Key::Immutable(ty.key.clone()), ty)
    }

    fn type_reference(&mut self, t: Option<BindingRef<'a>>, node: Node<'a>) -> Option<Cv> {
        let ty = self.constrained(t)?;
        Some(self.var(Key::Type(self.unit, node.start(), node.length(), ty.key.clone()), ty))
    }

    fn parameter(&mut self, method: BindingRef<'a>, index: usize) -> Option<Cv> {
        let parameters = method.parameter_types();
        let t = *parameters.get(index.min(parameters.len().checked_sub(1)?))?;
        let ty = self.constrained(Some(t))?;
        let key = if method.declaring_class().is_some_and(|d| d.is_from_source()) {
            Key::Parameter(method.method_declaration().unwrap_or(method).key().to_owned(), index)
        } else {
            Key::Immutable(ty.key.clone())
        };
        Some(self.var(key, ty))
    }

    fn return_type(&mut self, method: BindingRef<'a>) -> Option<Cv> {
        if method.is_constructor() {
            return None;
        }
        let ty = self.constrained(method.return_type())?;
        let key = if method.declaring_class().is_some_and(|d| d.is_from_source()) { Key::Return(method.key().to_owned()) } else { Key::Immutable(ty.key.clone()) };
        Some(self.var(key, ty))
    }

    fn variable(&mut self, variable: BindingRef<'a>) -> Option<Cv> {
        let ty = self.constrained(variable.var_type())?;
        let declaration = variable.variable_declaration().unwrap_or(variable);
        let library = if declaration.is_field() {
            declaration.declaring_class().is_some_and(|d| !d.is_from_source())
        } else {
            declaration.declaring_method().and_then(|m| m.declaring_class()).is_some_and(|d| !d.is_from_source())
        };
        let key = if library { Key::Immutable(ty.key.clone()) } else { Key::Variable(declaration.key().to_owned()) };
        Some(self.var(key, ty))
    }

    fn subtype(&mut self, left: Option<Cv>, right: Option<Cv>) {
        let (Some(left), Some(right)) = (left, right) else { return };
        if self.known.insert((left, right)) {
            let i = self.constraints.len();
            self.constraints.push((left, right));
            self.vars[left].usage.push(i);
            self.vars[right].usage.push(i);
        }
    }

    fn equal(&mut self, left: Option<Cv>, right: Option<Cv>) {
        let (Some(left), Some(right)) = (left, right) else { return };
        match (self.vars[left].set, self.vars[right].set) {
            (None, None) => {
                let set = self.sets.len();
                self.sets.push(if left == right { vec![left] } else { vec![left, right] });
                self.vars[left].set = Some(set);
                self.vars[right].set = Some(set);
            }
            (None, Some(set)) => {
                self.sets[set].push(left);
                self.vars[left].set = Some(set);
            }
            (Some(set), None) => {
                self.sets[set].push(right);
                self.vars[right].set = Some(set);
            }
            (Some(first), Some(second)) if first != second => {
                for cv in std::mem::take(&mut self.sets[second]) {
                    self.vars[cv].set = Some(first);
                    self.sets[first].push(cv);
                }
            }
            _ => {}
        }
    }

    // ─── Creator ──────────────────────────────────────────────────────────────

    fn cv(&self, node: Option<Node<'a>>) -> Option<Cv> {
        self.nodes.get(&(self.unit, node?.id)).copied()
    }

    fn set(&mut self, node: Node<'a>, cv: Option<Cv>) {
        let key = (self.unit, node.id);
        match cv {
            Some(cv) => self.nodes.insert(key, cv),
            None => self.nodes.remove(&key),
        };
    }

    fn walk(&mut self, node: Node<'a>) {
        let kind = node.kind();
        if matches!(kind, NodeKind::AnnotationTypeDeclaration | NodeKind::ImportDeclaration | NodeKind::PackageDeclaration) || kind.is_comment() {
            return;
        }
        let body = matches!(kind, NodeKind::MethodDeclaration | NodeKind::LambdaExpression);
        if body {
            self.methods.push(node);
        }
        if !kind.is_type() && kind != NodeKind::ThisExpression {
            for child in node.children() {
                self.walk(child);
            }
        }
        if body {
            self.methods.pop();
        }
        self.end_visit(node);
    }

    fn end_visit(&mut self, node: Node<'a>) {
        let kind = node.kind();
        if kind == NodeKind::ArrayType {
            if let Some(element) = node.child("elementType") {
                if let Some(cv) = self.type_reference(element.binding(), element) {
                    self.set(element, Some(cv));
                    self.set(node, Some(cv));
                }
            }
            return;
        }
        if kind.is_type() {
            if is_replaceable_location(node) {
                let cv = self.type_reference(node.binding(), node);
                self.set(node, cv);
            }
            return;
        }
        match kind {
            NodeKind::ArrayAccess => {
                let cv = self.cv(node.child("array"));
                self.set(node, cv);
            }
            NodeKind::ArrayCreation => {
                let ancestor = self.cv(node.child("type"));
                self.set(node, ancestor);
                let initializer = self.cv(node.child("initializer"));
                self.subtype(initializer, ancestor);
            }
            NodeKind::ArrayInitializer => {
                let Some(t) = node.type_binding().filter(|t| t.is_array()) else { return };
                let Some(ancestor) = self.independent(Some(t)) else { return };
                self.set(node, Some(ancestor));
                for expression in node.list("expressions") {
                    let cv = self.cv(Some(expression));
                    self.subtype(cv, Some(ancestor));
                }
            }
            NodeKind::Assignment => {
                let left = self.cv(node.child("leftHandSide"));
                let right = self.cv(node.child("rightHandSide"));
                self.set(node, left);
                self.subtype(right, left);
            }
            NodeKind::CastExpression => {
                let cv = self.cv(node.child("type"));
                if cv.is_some() {
                    self.set(node, cv);
                }
            }
            NodeKind::CatchClause => {
                let exception = self.cv(node.child("exception"));
                if exception.is_some() {
                    let throwable = self.throwable();
                    self.subtype(exception, Some(throwable));
                }
            }
            NodeKind::ClassInstanceCreation => {
                let Some(method) = node.method_binding() else { return };
                self.arguments(node, method);
                let t = match node.child("anonymousClassDeclaration") {
                    Some(declaration) => declaration.binding(),
                    None => node.type_binding(),
                };
                let cv = self.immutable(t);
                if cv.is_some() {
                    self.set(node, cv);
                }
            }
            NodeKind::ConditionalExpression => {
                let then = self.cv(node.child("thenExpression"));
                let other = self.cv(node.child("elseExpression"));
                let Some(ancestor) = self.independent(node.type_binding()) else { return };
                self.set(node, Some(ancestor));
                self.subtype(then, Some(ancestor));
                self.subtype(other, Some(ancestor));
                if let (Some(then), Some(other)) = (then, other) {
                    self.conditionals.push((ancestor, then, other));
                }
            }
            NodeKind::ConstructorInvocation | NodeKind::SuperConstructorInvocation => {
                if let Some(method) = node.method_binding() {
                    self.arguments(node, method);
                }
            }
            NodeKind::FieldAccess => {
                if let Some(variable) = node.child("name").and_then(|n| n.binding()).filter(|b| b.is_variable()) {
                    self.variable_access(variable, node.child("expression"), node);
                }
            }
            NodeKind::SuperFieldAccess => {
                if let Some(variable) = node.child("name").and_then(|n| n.binding()).filter(|b| b.is_variable()) {
                    self.variable_access(variable, None, node);
                }
            }
            NodeKind::FieldDeclaration | NodeKind::VariableDeclarationExpression | NodeKind::VariableDeclarationStatement => {
                let Some(ancestor) = self.cv(node.child("type")) else { return };
                for fragment in node.list("fragments") {
                    let initializer = self.cv(Some(fragment));
                    self.subtype(initializer, Some(ancestor));
                    let variable = fragment.binding().and_then(|b| self.variable(b));
                    self.equal(Some(ancestor), variable);
                }
                self.set(node, Some(ancestor));
            }
            NodeKind::VariableDeclarationFragment => {
                if let Some(initializer) = node.child("initializer") {
                    let cv = self.cv(Some(initializer));
                    self.set(node, cv);
                }
            }
            NodeKind::SingleVariableDeclaration => {
                let ancestor = self.cv(node.child("type"));
                if ancestor.is_some() {
                    self.set(node, ancestor);
                    let initializer = self.cv(node.child("initializer"));
                    self.subtype(initializer, ancestor);
                }
            }
            NodeKind::EnhancedForStatement => {
                let Some(parameter) = node.child("parameter") else { return };
                let Some(ancestor) = self.cv(parameter.child("type")) else { return };
                if let Some(binding) = parameter.binding() {
                    let variable = self.variable(binding);
                    self.equal(Some(ancestor), variable);
                }
                if let Some(expression) = node.child("expression").filter(|e| e.type_binding().is_some_and(|t| t.is_array())) {
                    let cv = self.cv(Some(expression));
                    self.subtype(cv, Some(ancestor));
                }
            }
            NodeKind::LambdaExpression => {
                let Some(method) = node.method_binding() else { return };
                if let Some(body) = node.child("body").filter(|b| b.kind().is_expression()) {
                    if let Some(descendant) = self.cv(Some(body)) {
                        let ancestor = self.return_type(method);
                        self.subtype(Some(descendant), ancestor);
                    }
                }
                self.covariant_return(method);
                self.parameters(node, method);
            }
            NodeKind::MethodDeclaration => self.method_declaration(node),
            NodeKind::MethodInvocation => {
                let Some(method) = node.method_binding() else { return };
                let result = self.return_type(method);
                if result.is_some() {
                    self.set(node, result);
                }
                self.arguments(node, method);
                if let Some(receiver) = self.cv(node.child("expression")) {
                    self.receiver(method, receiver);
                }
            }
            k if k.is_method_reference() => self.method_reference(node),
            NodeKind::NullLiteral => {
                let cv = self.immutable(node.type_binding());
                self.set(node, cv);
            }
            NodeKind::ParenthesizedExpression => {
                let cv = self.cv(node.child("expression"));
                self.set(node, cv);
            }
            NodeKind::QualifiedName => {
                let Some(qualifier) = node.child("qualifier") else { return };
                if let Some(t) = qualifier.binding().filter(|b| b.is_type()) {
                    let cv = self.type_reference(Some(t), qualifier);
                    if cv.is_some() {
                        self.set(qualifier, cv);
                    }
                }
                if let Some(variable) = node.child("name").and_then(|n| n.binding()).filter(|b| b.is_variable()) {
                    self.variable_access(variable, Some(qualifier), node);
                }
            }
            NodeKind::SimpleName => {
                let declares = node.parent().is_none_or(|p| p.is(NodeKind::MethodDeclaration) || p.kind().is_abstract_type_declaration());
                if let Some(variable) = node.binding().filter(|b| b.is_variable() && !declares) {
                    self.variable_access(variable, None, node);
                }
            }
            NodeKind::ReturnStatement => {
                let Some(descendant) = self.cv(node.child("expression")) else { return };
                let method = self.methods.last().and_then(|m| if m.is(NodeKind::LambdaExpression) { m.method_binding() } else { m.binding() });
                if let Some(ancestor) = method.and_then(|m| self.return_type(m)) {
                    self.set(node, Some(ancestor));
                    self.subtype(Some(descendant), Some(ancestor));
                }
            }
            NodeKind::SuperMethodInvocation => {
                let Some(method) = node.method_binding() else { return };
                self.arguments(node, method);
                let enclosing = self.methods.last().filter(|m| m.is(NodeKind::MethodDeclaration)).and_then(|m| m.binding());
                if let Some(enclosing) = enclosing {
                    if let Some(ancestor) = self.return_type(method) {
                        self.set(node, Some(ancestor));
                        let descendant = self.return_type(enclosing);
                        self.equal(descendant, Some(ancestor));
                    }
                }
            }
            NodeKind::ThisExpression => {
                if let Some(t) = node.type_binding() {
                    let cv = self.declaring_type(t);
                    self.set(node, Some(cv));
                }
            }
            _ => {}
        }
    }

    fn arguments(&mut self, node: Node<'a>, method: BindingRef<'a>) {
        for (i, argument) in node.list("arguments").into_iter().enumerate() {
            let descendant = self.cv(Some(argument));
            let ancestor = self.parameter(method, i);
            self.subtype(descendant, ancestor);
        }
    }

    /// The receiver has to declare the invoked method.
    fn receiver(&mut self, method: BindingRef<'a>, receiver: Cv) {
        for original in original_methods(method) {
            if let Some(declaring) = original.declaring_class() {
                let ancestor = self.declaring_type(declaring);
                self.subtype(Some(receiver), Some(ancestor));
            }
        }
    }

    fn variable_access(&mut self, variable: BindingRef<'a>, qualifier: Option<Node<'a>>, access: Node<'a>) {
        let cv = self.variable(variable);
        self.set(access, cv);
        // `array.length` has no declaring class.
        if let (Some(qualifier), Some(t)) = (qualifier, variable.declaring_class()) {
            let ancestor = self.declaring_type(t);
            let descendant = self.cv(Some(qualifier));
            self.subtype(descendant, Some(ancestor));
        }
    }

    fn covariant_return(&mut self, method: BindingRef<'a>) {
        let descendant = self.return_type(method);
        if descendant.is_none() {
            return;
        }
        for original in original_methods(method) {
            if original.key() != method.key() {
                let ancestor = self.return_type(original);
                self.subtype(descendant, ancestor);
            }
        }
    }

    fn parameters(&mut self, node: Node<'a>, method: BindingRef<'a>) {
        let parameters = node.list("parameters");
        if parameters.is_empty() {
            return;
        }
        let originals = original_methods(method);
        for (i, declaration) in parameters.into_iter().enumerate() {
            let Some(ancestor) = self.parameter(method, i) else { continue };
            let typ = self.cv(declaration.child("type"));
            self.equal(typ, Some(ancestor));
            let variable = declaration.binding().and_then(|b| self.variable(b));
            self.equal(Some(ancestor), variable);
            for original in &originals {
                if original.key() != method.key() {
                    let descendant = self.parameter(*original, i);
                    self.equal(Some(ancestor), descendant);
                }
            }
        }
    }

    fn method_declaration(&mut self, node: Node<'a>) {
        let Some(method) = node.binding() else { return };
        if let Some(typ) = node.child("returnType2").filter(|_| !method.is_constructor()) {
            let first = self.return_type(method);
            if first.is_some() {
                let second = self.cv(Some(typ));
                self.equal(first, second);
                self.covariant_return(method);
            }
        }
        self.parameters(node, method);
        let exceptions = node.list("thrownExceptionTypes");
        if !exceptions.is_empty() {
            let throwable = self.throwable();
            for exception in exceptions {
                let descendant = self.cv(Some(exception));
                self.subtype(descendant, Some(throwable));
            }
        }
    }

    fn method_reference(&mut self, node: Node<'a>) {
        let Some(method) = node.method_binding() else { return };
        let Some(functional) = node.type_binding().and_then(|t| t.data().functional_method.map(|m| t.ast.binding(m))) else { return };
        let descendant = if node.is(NodeKind::CreationReference) {
            node.child("type").and_then(|t| t.binding()).map(|t| self.declaring_type(t))
        } else {
            self.return_type(method)
        };
        let ancestor = self.return_type(functional);
        self.subtype(descendant, ancestor);
        let (count, functional_count) = (method.parameter_types().len(), functional.parameter_types().len());
        let expression = node.child("expression").filter(|_| node.is(NodeKind::ExpressionMethodReference));
        let shift = if count == functional_count {
            // The receiver of `expression::method`; a type name has no variable.
            if let Some(receiver) = self.cv(expression) {
                self.receiver(method, receiver);
            }
            0
        } else if count + 1 == functional_count {
            let receiver = if node.is(NodeKind::TypeMethodReference) { node.child("type").and_then(|t| t.binding()) } else { expression.and_then(|e| e.type_binding()) };
            if let Some(receiver) = receiver {
                let descendant = self.parameter(functional, 0);
                let ancestor = self.declaring_type(receiver);
                self.subtype(descendant, Some(ancestor));
            }
            1
        } else {
            return;
        };
        for i in 0..count {
            let descendant = self.parameter(functional, i + shift);
            let ancestor = self.parameter(method, i);
            self.subtype(descendant, ancestor);
        }
    }
}

/// The type references `endVisit(Type)` gives a variable.
fn is_replaceable_location(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else { return false };
    match parent.kind() {
        NodeKind::ClassInstanceCreation | NodeKind::CreationReference | NodeKind::TypeLiteral | NodeKind::InstanceofExpression => false,
        NodeKind::SingleVariableDeclaration => !parent.parent().is_some_and(|p| p.kind().is_pattern() || p.is(NodeKind::PatternInstanceofExpression)),
        k => !k.is_abstract_type_declaration(),
    }
}

/// `getOriginalMethods(binding)`: the topmost declarations of a method.
fn original_methods(method: BindingRef<'_>) -> Vec<BindingRef<'_>> {
    let mut originals = Vec::new();
    if let Some(t) = method.declaring_class() {
        collect_originals(method, t, &mut originals, false, 0);
        collect_originals(method, t, &mut originals, true, 0);
    }
    if originals.is_empty() {
        originals.push(method);
    }
    originals
}

fn collect_originals<'a>(method: BindingRef<'a>, t: BindingRef<'a>, originals: &mut Vec<BindingRef<'a>>, implementations: bool, depth: usize) {
    // A broken hierarchy can be cyclic.
    if depth > 64 {
        return;
    }
    if !implementations {
        for i in t.interfaces() {
            collect_originals(method, i, originals, implementations, depth + 1);
        }
    }
    if let Some(s) = t.superclass() {
        collect_originals(method, s, originals, implementations, depth + 1);
    }
    let declared = t.declared_methods().or_else(|| t.type_declaration()?.declared_methods()).unwrap_or_default();
    for candidate in declared {
        if candidate.key() != method.key()
            && candidate.name() == method.name()
            && !originals.iter().any(|current| is_subsignature(candidate, *current))
            && is_subsignature(method, candidate)
        {
            originals.push(candidate);
        }
    }
}

/// `Bindings.isSubsignature(overriding, overridden)`; the members of
/// parameterized types are compared by their declarations' erasures.
fn is_subsignature(overriding: BindingRef<'_>, overridden: BindingRef<'_>) -> bool {
    if overriding.name() != overridden.name() {
        return false;
    }
    if overriding.data().method_subsignatures.contains(&overridden.id) {
        return true;
    }
    let (a, b) = (overriding.parameter_types(), overridden.parameter_types());
    a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| b.is_type_variable() && !a.is_primitive() || a.dimensions() == b.dimensions() && erasure_key(*a) == erasure_key(*b))
}
