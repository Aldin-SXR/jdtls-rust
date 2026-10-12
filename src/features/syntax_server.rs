//! The syntax server mode (`SyntaxLanguageServer`, selected with
//! `JDTEnvironmentUtils.isSyntaxServer`): no project import, documents belong
//! to workspace-invisible projects created while they are opened
//! (`SyntaxDocumentLifeCycleHandler.resolveCompilationUnit`), and only
//! syntax-like problems are reported.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tower_lsp::lsp_types::Url;

/// `JDTEnvironmentUtils.SYNTAX_SERVER_ID`.
pub const SYNTAX_SERVER_ID: &str = "syntaxserver";

/// `SyntaxDocumentLifeCycleHandler.KNOWN_SRC_PREFIXES`.
pub const KNOWN_SRC_PREFIXES: &[&[&str]] = &[&["src", "main", "java"], &["src", "test", "java"], &["src"]];

/// `JDTEnvironmentUtils.isSyntaxServer`: `Environment.get("syntaxserver")` reads the environment
/// variable, then the system property (`-Dsyntaxserver=true`, also from `JAVA_TOOL_OPTIONS`).
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let value = crate::features::environment::get(Some(SYNTAX_SERVER_ID));
        value.is_some_and(|v| v.eq_ignore_ascii_case("true"))
    })
}

/// `java.net.URI` quoting (`URI.quote`) of the decoded `text`: the characters that are not legal in the
/// component are percent-encoded; `extra` are the reserved characters that are legal in it.
fn quote(text: &str, extra: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || "_-!.~'()*".contains(ch) || extra.contains(ch) {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// `JDTUtils.replaceUriFragment(uri, SYNTAX_SERVER_ID)`: only `jdt` URIs, rebuilt with
/// `new URI(scheme, authority, path, query, fragment).toASCIIString()`.
pub fn mark_uri(uri: &Url) -> Url {
    if uri.scheme() != "jdt" {
        return uri.clone();
    }
    let path = crate::classfile::percent_decode(uri.path());
    let mut rebuilt = format!("jdt://{}{}", uri.host_str().unwrap_or(""), quote(&path, "/;:@&=+$,"));
    if let Some(query) = uri.query() {
        rebuilt.push('?');
        rebuilt.push_str(&quote(&crate::classfile::percent_decode(query), ";/?:@&=+$,[]"));
    }
    rebuilt.push('#');
    rebuilt.push_str(SYNTAX_SERVER_ID);
    Url::parse(&rebuilt).unwrap_or_else(|_| {
        let mut marked = uri.clone();
        marked.set_fragment(Some(SYNTAX_SERVER_ID));
        marked
    })
}

/// The locations returned by `SyntaxLanguageServer.definition` / `typeDefinition`.
pub fn mark_locations(locations: &mut [tower_lsp::lsp_types::Location]) {
    if enabled() {
        for location in locations {
            location.uri = mark_uri(&location.uri);
        }
    }
}

/// `SyntaxDocumentLifeCycleHandler.tryResolveKnownSourcePaths`: the Maven / Gradle source folders
/// of the module that contains `trigger_file`.
pub fn known_source_paths(trigger_file: &Path, root: &Path) -> Vec<PathBuf> {
    let Ok(relative) = trigger_file.strip_prefix(root) else { return Vec::new() };
    let segments: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let Some(index) = segments.iter().rposition(|s| s == "src") else { return Vec::new() };
    // The folder that contains the last `src` segment.
    let mut container = root.to_path_buf();
    container.extend(&segments[..index]);
    if !container.join("pom.xml").exists() && !container.join("build.gradle").exists() {
        return Vec::new();
    }
    ["main", "test"].iter().map(|kind| container.join("src").join(kind).join("java")).filter(|p| p.exists()).collect()
}

/// `InvisibleProjectImporter.getPackageName(javaFile, root, KNOWN_SRC_PREFIXES)`.
fn package_name(java_file: &Path, root: &Path) -> String {
    let content = std::fs::read_to_string(java_file);
    let mut file = java_file.to_path_buf();
    if content.as_ref().is_ok_and(|c| c.trim().is_empty()) {
        let nearby = java_file.parent().and_then(|dir| {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
            entries.sort();
            entries.into_iter().find(|p| {
                p.is_file()
                    && p.extension().is_some_and(|e| e == "java")
                    && p.file_name() != java_file.file_name()
                    && std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)
            })
        });
        match nearby {
            Some(found) => file = found,
            None => return infer_package_name_from_path(java_file, root),
        }
    }
    std::fs::read_to_string(&file).map(|t| crate::project::invisible::declared_package(&t)).unwrap_or_default()
}

/// `InvisibleProjectImporter.inferPackageNameFromPath` with `KNOWN_SRC_PREFIXES`.
fn infer_package_name_from_path(java_file: &Path, root: &Path) -> String {
    let parent = java_file.parent().unwrap_or(java_file);
    let relative = parent.strip_prefix(root).unwrap_or(parent);
    let segments: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    for prefix in KNOWN_SRC_PREFIXES {
        let found = (0..segments.len()).find(|&i| segments.len() >= i + prefix.len() && segments[i..i + prefix.len()].iter().zip(prefix.iter()).all(|(a, b)| a == b));
        if let Some(i) = found {
            return segments[i + prefix.len()..].join(".");
        }
    }
    segments.join(".")
}

/// `InvisibleProjectImporter.tryResolveSourceDirectory(javaFile, root, KNOWN_SRC_PREFIXES)`.
pub fn resolve_source_directory(java_file: &Path, root: &Path) -> Option<PathBuf> {
    let package = package_name(java_file, root);
    crate::project::invisible::infer_source_directory(java_file, &package)
}

/// The simple name under `(line, character)` (UTF-16 column) of `text`.
fn identifier_at(text: &str, line: u32, character: u32) -> Option<String> {
    let line_text = text.lines().nth(line as usize)?;
    let chars: Vec<(usize, char)> = line_text.char_indices().collect();
    // The char index of the UTF-16 column.
    let mut units = 0u32;
    let mut index = chars.len();
    for (i, (_, c)) in chars.iter().enumerate() {
        if units >= character {
            index = i;
            break;
        }
        units += c.len_utf16() as u32;
    }
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut start = index;
    while start > 0 && is_part(chars[start - 1].1) {
        start -= 1;
    }
    let mut end = index;
    while end < chars.len() && is_part(chars[end].1) {
        end += 1;
    }
    (end > start).then(|| chars[start..end].iter().map(|(_, c)| *c).collect())
}

/// The `(line, UTF-16 column)` of the byte offset `byte` of `text`.
fn position_of(text: &str, byte: usize) -> (u32, u32) {
    let before = &text[..byte.min(text.len())];
    let line = before.matches('\n').count() as u32;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (line, before[line_start..].encode_utf16().count() as u32)
}

/// The hover of a simple type name that doesn't resolve: the syntax server selects the type by
/// searching the source folders of the project (`ModelBasedSearchableEnvironment`). Returns the
/// bridge answer for the declaration of the first source type with that name.
pub async fn hover_unresolved_type(
    dispatcher: &crate::analysis::dispatcher::Dispatcher,
    uri: &Url,
    line: u32,
    character: u32,
    source_attachments: std::collections::HashMap<String, String>,
) -> Option<(String, Option<serde_json::Value>)> {
    use crate::analysis::semantic::BridgeResponse;
    let text = dispatcher.store.get(uri).map(|s| s.content_string())?;
    let name = identifier_at(&text, line, character)?;
    let context = dispatcher.context_for(Some(uri)).await;
    let mut files: Vec<(&String, &String)> = context.files.iter().collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    for (file_uri, content) in files {
        let (types, _) = crate::index::type_index::source_entries(file_uri, content);
        let Some(span) = types.iter().find_map(|t| match &t.origin {
            crate::index::type_index::TypeOrigin::Source { name: span, .. } if t.name == name => Some(*span),
            _ => None,
        }) else {
            continue;
        };
        let declaration = Url::parse(file_uri).ok()?;
        let (decl_line, decl_character) = position_of(content, span.0);
        let response = dispatcher.hover_info(&declaration, decl_line, decl_character, None, None, source_attachments).await.ok()?;
        return match response {
            BridgeResponse::HoverInfo { status, element, .. } => Some((status, element)),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_package_from_known_prefixes() {
        let root = Path::new("/ws");
        assert_eq!("a.b", infer_package_name_from_path(Path::new("/ws/m/src/main/java/a/b/C.java"), root));
        assert_eq!("a", infer_package_name_from_path(Path::new("/ws/src/a/C.java"), root));
        assert_eq!("x.y", infer_package_name_from_path(Path::new("/ws/x/y/C.java"), root));
    }

    #[test]
    fn marks_only_jdt_uris() {
        let jdt = Url::parse("jdt://contents/java.base/java.io/PrintStream.class?=p/x").unwrap();
        assert!(mark_uri(&jdt).as_str().ends_with("#syntaxserver"));
        let file = Url::parse("file:///a/B.java").unwrap();
        assert_eq!(file, mark_uri(&file));
    }
}
