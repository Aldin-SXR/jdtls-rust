//! `JshSnippetSplitter`, `JshSnippetClassifier` and `JshSnippetWrapper`: a
//! JShell script is wrapped in a class, with its imports first, its
//! declarations as members and everything else in one method body. Offsets are
//! byte offsets.

use crate::features::scanner::{is_keyword, scan, TokKind, Token};
use std::collections::HashSet;
use tree_sitter::Node;

pub const SCRATCHPAD_CLASS_NAME: &str = "__JdtLsJshScratchpad__";
pub const SCRATCHPAD_METHOD_NAME: &str = "__run__";

/// JShell's own default imports.
const IMPORTS: &str = "import java.io.*;import java.math.*;import java.net.*;import java.nio.file.*;import java.util.*;import java.util.concurrent.*;import java.util.function.*;import java.util.prefs.*;import java.util.regex.*;import java.util.stream.*;";

/// The tokens up to the first malformed one (`InvalidInputException`), without comments.
fn tokens(source: &str) -> Vec<Token> {
    let mut end = 0;
    let mut out = Vec::new();
    for token in scan(source) {
        if !source[end..token.start].trim().is_empty() {
            break;
        }
        end = token.end;
        if !token.is_comment() {
            out.push(token);
        }
    }
    out
}

/// `JshSnippetSplitter.split`: the top-level statements and declarations, as
/// ranges that cover the whole source without gaps.
pub fn split(source: &str) -> Vec<(usize, usize)> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let (mut braces, mut parens, mut brackets) = (0usize, 0usize, 0usize);
    // Whether each open top-level brace is a block rather than an initializer.
    let mut blocks: Vec<bool> = Vec::new();
    let mut previous = "";
    for token in tokens(source) {
        let text = if token.kind == TokKind::Op { token.text(source) } else { "" };
        match text {
            "(" => parens += 1,
            ")" => parens = parens.saturating_sub(1),
            "[" => brackets += 1,
            "]" => brackets = brackets.saturating_sub(1),
            "{" => {
                if parens == 0 {
                    blocks.push(!matches!(previous, "=" | "," | "(" | "{"));
                }
                braces += 1;
            }
            "}" => {
                braces = braces.saturating_sub(1);
                let block = parens == 0 && blocks.pop().unwrap_or(false);
                if braces == 0 && block {
                    chunks.push((start, token.end));
                    start = token.end;
                }
            }
            ";" if braces == 0 && parens == 0 && brackets == 0 => {
                chunks.push((start, token.end));
                start = token.end;
            }
            _ => {}
        }
        previous = text;
    }
    if start < source.len() || chunks.is_empty() {
        chunks.push((start, source.len()));
    }
    chunks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Import,
    Declaration,
    Statement,
}

/// `JshSnippetClassifier.FieldInfo`; the offsets are relative to the chunk.
#[derive(Debug)]
pub struct FieldInfo {
    pub names: Vec<String>,
    pub is_var: bool,
    pub is_final: bool,
    /// End of the only declared name with its array dimensions.
    pub name_end: Option<usize>,
    pub initializer: Option<(usize, usize)>,
}

impl FieldInfo {
    /// Whether the field can be a bare declaration plus an assignment.
    pub fn is_splittable(&self) -> bool {
        !self.is_var && !self.is_final && self.names.len() == 1 && self.initializer.is_some()
    }
}

/// `parseSingleBodyDeclaration`: calls `f` with the chunk's only member when the
/// chunk is exactly one well-formed class member.
fn with_member<T>(chunk: &str, f: impl FnOnce(Node, &str) -> Option<T>) -> Option<T> {
    let source = format!("{MEMBER_PREFIX}{chunk}\n}}");
    let tree = crate::analysis::syntax::parser::JavaParser::new().parse_fresh(&source)?;
    let root = tree.root_node();
    let named = |node: Node| -> Vec<(usize, usize)> {
        let mut cursor = node.walk();
        node.named_children(&mut cursor).filter(|n| !n.is_extra()).map(|n| (n.start_byte(), n.end_byte())).collect()
    };
    if root.has_error() || named(root).len() != 1 {
        return None;
    }
    let mut cursor = root.walk();
    let class = root.named_children(&mut cursor).find(|n| !n.is_extra())?;
    let body = class.child_by_field_name("body")?;
    if named(body).len() != 1 {
        return None;
    }
    let mut cursor = body.walk();
    let member = body.named_children(&mut cursor).find(|n| !n.is_extra())?;
    f(member, &source)
}

const MEMBER_PREFIX: &str = "class X {\n";

/// The grammar takes a reserved word for a type name where no statement can
/// be (`return x;`); the compiler's parser does not.
fn is_type(node: Node, source: &str) -> bool {
    const TYPES: &[&str] = &["void", "boolean", "byte", "short", "int", "long", "char", "float", "double", "extends", "super"];
    let text = &source[node.byte_range()];
    scan(text).iter().all(|t| t.kind != TokKind::Keyword || TYPES.contains(&t.text(text)))
}

/// `parseAsField`.
pub fn parse_as_field(chunk: &str) -> Option<FieldInfo> {
    with_member(chunk, |member, source| {
        if member.kind() != "field_declaration" {
            return None;
        }
        let ty = member.child_by_field_name("type").filter(|ty| is_type(*ty, source))?;
        let mut cursor = member.walk();
        let declarators: Vec<Node> = member.children_by_field_name("declarator", &mut cursor).collect();
        let mut names = Vec::new();
        for declarator in &declarators {
            let name = &source[declarator.child_by_field_name("name")?.byte_range()];
            if is_keyword(name) {
                return None;
            }
            names.push(name.to_owned());
        }
        let mut cursor = member.walk();
        let is_final = member
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "modifiers")
            .any(|n| (0..n.child_count()).filter_map(|i| n.child(i)).any(|m| m.kind() == "final"));
        let (mut name_end, mut initializer) = (None, None);
        if let [declarator] = declarators[..] {
            let end = declarator.child_by_field_name("dimensions").or(declarator.child_by_field_name("name"))?.end_byte();
            name_end = Some(end - MEMBER_PREFIX.len());
            initializer = declarator
                .child_by_field_name("value")
                .map(|v| (v.start_byte() - MEMBER_PREFIX.len(), v.end_byte() - MEMBER_PREFIX.len()));
        }
        Some(FieldInfo { names, is_var: &source[ty.byte_range()] == "var", is_final, name_end, initializer })
    })
}

fn is_method_or_type(chunk: &str) -> bool {
    with_member(chunk, |member, source| {
        let promotable = match member.kind() {
            "method_declaration" => {
                member.child_by_field_name("type").is_some_and(|ty| is_type(ty, source))
                    && member.child_by_field_name("name").is_some_and(|n| !is_keyword(&source[n.byte_range()]))
            }
            "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration" | "annotation_type_declaration" => true,
            _ => false,
        };
        promotable.then_some(())
    })
    .is_some()
}

/// `JshSnippetClassifier.classify`.
pub fn classify(chunk: &str) -> Kind {
    if tokens(chunk).first().is_some_and(|t| t.kind == TokKind::Keyword && t.text(chunk) == "import") {
        return Kind::Import;
    }
    match parse_as_field(chunk) {
        Some(field) if field.is_var => Kind::Statement,
        Some(_) => Kind::Declaration,
        None if is_method_or_type(chunk) => Kind::Declaration,
        None => Kind::Statement,
    }
}

/// `referencesAnyIdentifier`.
pub fn references_any_identifier(chunk: &str, names: &HashSet<String>) -> bool {
    !names.is_empty() && tokens(chunk).iter().any(|t| t.kind == TokKind::Ident && names.contains(t.text(chunk)))
}

/// A verbatim copy of an original range in the wrapped source.
#[derive(Clone, Copy, Debug)]
struct Segment {
    original_start: usize,
    original_end: usize,
    synthetic_start: usize,
}

impl Segment {
    fn synthetic_end(&self) -> usize {
        self.synthetic_start + (self.original_end - self.original_start)
    }

    fn is_empty(&self) -> bool {
        self.original_start == self.original_end
    }
}

/// `JshWrapResult`.
#[derive(Clone, Debug)]
pub struct Wrapped {
    pub source: String,
    segments: Vec<Segment>,
    original_length: usize,
    last: Option<Segment>,
}

impl Wrapped {
    /// `toSyntheticOffset`; `None` when `offset` is out of range.
    pub fn to_synthetic(&self, offset: usize) -> Option<usize> {
        if offset > self.original_length {
            return None;
        }
        self.segments
            .iter()
            .find(|s| (s.original_start..s.original_end).contains(&offset) || (s.is_empty() && offset == s.original_start))
            .map(|s| s.synthetic_start + (offset - s.original_start))
            .or_else(|| self.last.filter(|_| offset == self.original_length).map(|s| s.synthetic_end()))
    }

    /// `toOriginalOffset`; `None` inside generated text.
    pub fn to_original(&self, offset: usize) -> Option<usize> {
        self.segments
            .iter()
            .find(|s| (s.synthetic_start..s.synthetic_end()).contains(&offset) || (s.is_empty() && offset == s.synthetic_start))
            .map(|s| s.original_start + (offset - s.synthetic_start))
            .or_else(|| self.last.filter(|s| offset == s.synthetic_end()).map(|_| self.original_length))
    }

    /// `toOriginalRangeEndOffset`: an exclusive end may also be the end of any copied piece.
    pub fn to_original_end(&self, offset: usize) -> Option<usize> {
        self.to_original(offset)
            .or_else(|| self.segments.iter().find(|s| s.synthetic_end() == offset).map(|s| s.original_end))
    }
}

/// Text for the wrapped source, either copied from the script or generated.
enum Piece {
    Verbatim(usize, usize),
    Synthesized(String),
}

/// `JshSnippetWrapper.wrap`.
pub fn wrap(source: &str, class_name: &str) -> Wrapped {
    let chunks = split(source);
    let parsed: Vec<(Kind, Option<FieldInfo>)> = chunks
        .iter()
        .map(|&(start, end)| (classify(&source[start..end]), parse_as_field(&source[start..end])))
        .collect();

    // A field that depends on a `var` (which cannot be a field) cannot be
    // initialized where it is declared, and neither can the fields that depend on it.
    let mut unavailable: HashSet<String> =
        parsed.iter().filter_map(|(_, f)| f.as_ref()).filter(|f| f.is_var).flat_map(|f| f.names.clone()).collect();
    loop {
        let before = unavailable.len();
        for (&(start, end), (_, field)) in chunks.iter().zip(&parsed) {
            let Some(field) = field.as_ref().filter(|f| !f.is_var && !f.names.iter().all(|n| unavailable.contains(n))) else { continue };
            if references_any_identifier(&source[start..end], &unavailable) {
                unavailable.extend(field.names.iter().cloned());
            }
        }
        if unavailable.len() == before {
            break;
        }
    }

    let (mut imports, mut declarations, mut statements) = (Vec::new(), Vec::new(), Vec::new());
    for (&(start, end), (kind, field)) in chunks.iter().zip(&parsed) {
        let whole = Piece::Verbatim(start, end);
        let dependent = field.as_ref().filter(|f| *kind == Kind::Declaration && f.names.iter().any(|n| unavailable.contains(n)));
        match (kind, dependent) {
            (_, Some(FieldInfo { names, name_end: Some(name_end), initializer: Some((from, to)), .. })) if dependent.is_some_and(FieldInfo::is_splittable) => {
                declarations.push(Piece::Verbatim(start, start + name_end));
                declarations.push(Piece::Synthesized(";\n".into()));
                statements.push(Piece::Synthesized(names[0].clone()));
                statements.push(Piece::Verbatim(start + name_end, start + from));
                statements.push(Piece::Verbatim(start + from, start + to));
                statements.push(Piece::Verbatim(start + to, end));
            }
            (Kind::Import, _) => imports.push(whole),
            (Kind::Declaration, None) => declarations.push(whole),
            _ => statements.push(whole),
        }
    }

    let mut wrapped = String::from(IMPORTS);
    let mut segments = Vec::new();
    let mut place = |pieces: Vec<Piece>, wrapped: &mut String| {
        for piece in pieces {
            match piece {
                Piece::Verbatim(start, end) => {
                    segments.push(Segment { original_start: start, original_end: end, synthetic_start: wrapped.len() });
                    wrapped.push_str(&source[start..end]);
                }
                Piece::Synthesized(text) => wrapped.push_str(&text),
            }
        }
    };
    place(imports, &mut wrapped);
    wrapped.push_str(&format!("public class {class_name} {{\n"));
    place(declarations, &mut wrapped);
    wrapped.push_str(&format!("void {SCRATCHPAD_METHOD_NAME}() throws Exception {{\n"));
    place(statements, &mut wrapped);
    wrapped.push_str("\n}}\n");

    let mut last: Option<Segment> = None;
    for segment in segments.iter().filter(|s| s.original_end == source.len()) {
        if last.is_none_or(|l| segment.original_start >= l.original_start) {
            last = Some(*segment);
        }
    }
    Wrapped { source: wrapped, segments, original_length: source.len(), last }
}
