//! Port of `org.eclipse.jdt.ls.core.internal.correction.UnInitializedFinalFieldQuickFixTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_title, Expected, QuickFixTest};
use serde_json::json;

#[test]
fn test_un_initialized_final_field() {
    let mut t = QuickFixTest::new();
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.compiler.problem.noEffectAssignment".into(), "ignore".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.indirectStaticAccess".into(), "error".into());
    let root = t.ws.new_empty_project(&options);
    t.set_ignored_kind(&["refactor.*", "quickassist", "source.overrideMethods", "source.generate.toString", "source.generate.constructors", "source.generate.finalModifiers", "source.generate.accessors", "refactor.extract.field", "refactor.extract.variable", "refactor.introduce.parameter", "refactor.inline"]);
    let before = "package org.sample;\n\npublic class Foo {\n    static final int i;\n    final int j;\n    static {\n        assert (i = 0) == 0;\n        System.out.println(i);\n    }\n\n    public Foo() {\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "org.sample", "Foo.java", before);
    let actions = t.evaluate_code_actions(&cu);
    assert!(actions.iter().any(|c| get_title(c) == "Initialize final field 'i' at declaration."), "{:?}", actions.iter().map(get_title).collect::<Vec<_>>());
    let after = "package org.sample;\n\npublic class Foo {\n    static final int i = 0;\n    final int j;\n    static {\n        assert (i = 0) == 0;\n        System.out.println(i);\n    }\n\n    public Foo() {\n    }\n}\n";
    let expected = Expected::with_kind("Initialize final field 'i' at declaration.", after, "quickfix");
    let range = json!({ "start": { "line": 4, "character": 22 }, "end": { "line": 4, "character": 22 } });
    t.assert_code_actions_range(&cu, range, &[expected]);
}
