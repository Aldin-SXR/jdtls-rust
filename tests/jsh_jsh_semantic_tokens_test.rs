//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshSemanticTokensTest`.

mod common;

use common::jdtls::*;
use common::jsh::*;
use serde_json::json;

/// Decoded `(line, character, length)`.
fn tokens(ws: &mut Workspace, uri: &str) -> Vec<(u64, u64, u64)> {
    let result = ws.request("textDocument/semanticTokens/full", json!({ "textDocument": { "uri": uri } }));
    let data: Vec<u64> = result["data"].as_array().unwrap().iter().map(|n| n.as_u64().expect("no negative deltas")).collect();
    let (mut line, mut character) = (0, 0);
    data.chunks(5)
        .map(|t| {
            character = if t[0] == 0 { character + t[1] } else { t[1] };
            line += t[0];
            (line, character, t[2])
        })
        .collect()
}

#[test]
fn test_semantic_tokens_land_within_original_document_bounds() {
    let text = "import org.apache.commons.lang3.StringUtils;\nimport java.util.Arrays;\nimport java.util.List;\n\nString greeting = \"Hello\";\nList<String> items = Arrays.asList(\"a\", \"b\");\n\nvoid printSummary(String msg, List<String> list) {\n    System.out.println(StringUtils.upperCase(msg));\n}\n\nprintSummary(greeting, items);\n";
    let (mut ws, uri) = salut("SemanticTokens.jsh", text);
    let tokens = tokens(&mut ws, &uri);
    let words: Vec<&str> = tokens
        .iter()
        .map(|&(line, start, length)| &text.lines().nth(line as usize).expect("a line of the script")[start as usize..(start + length) as usize])
        .collect();
    for word in ["StringUtils", "greeting", "printSummary", "upperCase", "msg"] {
        assert!(words.contains(&word), "{word} is not in {words:?}");
    }
}

#[test]
fn test_token_at_eof_boundary_is_not_kept_if_it_extends_past_the_document() {
    let text = "import java.util.List;";
    let (mut ws, uri) = salut("EofBoundary.jsh", text);
    for (line, start, length) in tokens(&mut ws, &uri) {
        assert!(line == 0 && start + length <= text.len() as u64);
    }
}

#[test]
fn test_no_semantic_tokens_for_closed_jsh_document() {
    let mut ws = Workspace::new();
    assert!(tokens(&mut ws, "file:///never/opened.jsh").is_empty());
}
