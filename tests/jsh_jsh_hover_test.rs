//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshHoverTest`.

mod common;

use common::jdtls::*;
use common::jsh::*;

fn hover(ws: &mut Workspace, uri: &str, line: u32, character: usize) -> String {
    ws.request("textDocument/hover", at(uri, line, character))["contents"].to_string()
}

const IS_BLANK: &str = "org.apache.commons.lang3.StringUtils.isBlank(\"\");";

#[test]
fn test_hover_resolves_against_real_classpath() {
    let (mut ws, uri) = salut("Hover.jsh", IS_BLANK);
    let contents = hover(&mut ws, &uri, 0, IS_BLANK.find("isBlank").unwrap() + 2);
    assert!(contents.contains("isBlank"), "{contents}");
}

#[test]
fn test_hover_on_second_line_resolves_to_original_line() {
    let (mut ws, uri) = salut("HoverSecondLine.jsh", &format!("int x = 1;\n{IS_BLANK}"));
    let contents = hover(&mut ws, &uri, 1, IS_BLANK.find("isBlank").unwrap() + 2);
    assert!(contents.contains("isBlank"), "{contents}");
}

#[test]
fn test_hover_signature_does_not_leak_the_synthetic_wrapper_class_name() {
    let (mut ws, uri) = salut("HoverNoLeak.jsh", "void doSomething() {\n    int iii = 3;\n}\n");
    let contents = hover(&mut ws, &uri, 1, "    int i".len());
    assert!(!contents.contains("__JdtLsJshScratchpad__") && contents.contains("doSomething"), "{contents}");
}

#[test]
fn test_hover_outside_content_returns_empty() {
    let (mut ws, uri) = salut("HoverEmpty.jsh", "int x = 1;");
    let contents = hover(&mut ws, &uri, 0, "int x = 1;".len());
    assert!(["\"\"", "[]", "[\"\"]"].contains(&contents.as_str()), "{contents}");
}
