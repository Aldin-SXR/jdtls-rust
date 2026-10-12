//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.AnonymousClassToNestedTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range_len, Expected, QuickFixTest};

const CONVERT_ANONYMOUS_TO_NESTED: &str = "Convert anonymous to nested class";
const REFACTOR: &str = "refactor";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    t.set_selection_test();
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

#[test]
fn test_convert_to_nested_with_interface() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Runnable run = new Runnable() {\n");
    buf.push_str("            @Override\n");
    buf.push_str("            public void run() {}\n");
    buf.push_str("        };\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class RunnableImplementation implements Runnable {\n");
    buf.push_str("        @Override\n");
    buf.push_str("        public void run() {}\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Runnable run = new RunnableImplementation();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "Runnable() {", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_with_static_modifier() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public static void test() {\n");
    buf.push_str("        Runnable run = new Runnable() {\n");
    buf.push_str("            @Override\n");
    buf.push_str("            public void run() {}\n");
    buf.push_str("        };\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private static final class RunnableImplementation implements Runnable {\n");
    buf.push_str("        @Override\n");
    buf.push_str("        public void run() {}\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public static void test() {\n");
    buf.push_str("        Runnable run = new RunnableImplementation();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "Runnable() {", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_with_constructor() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("interface Foo {\n");
    buf.push_str("    int bar();\n");
    buf.push_str("}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        int i = 1;\n");
    buf.push_str("        Foo foo = new Foo() {\n");
    buf.push_str("            @Override\n");
    buf.push_str("            public int bar() {\n");
    buf.push_str("                return i;\n");
    buf.push_str("            }\n");
    buf.push_str("        };\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("interface Foo {\n");
    buf.push_str("    int bar();\n");
    buf.push_str("}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class FooImplementation implements Foo {\n");
    buf.push_str("        private final int i;\n");
    buf.push_str("\n");
    buf.push_str("        private FooImplementation(int i) {\n");
    buf.push_str("            this.i = i;\n");
    buf.push_str("        }\n");
    buf.push_str("\n");
    buf.push_str("        @Override\n");
    buf.push_str("        public int bar() {\n");
    buf.push_str("            return i;\n");
    buf.push_str("        }\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        int i = 1;\n");
    buf.push_str("        Foo foo = new FooImplementation(i);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "Foo() {", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_with_extends() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new Foo() {};\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class FooExtension extends Foo {\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new FooExtension();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "Foo() {", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_cursor1() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new Foo(/*cursor*/) {};\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class FooExtension extends Foo {\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new FooExtension();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "/*cursor*/", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_cursor2() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new Foo() /*cursor*/{};\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class FooExtension extends Foo {\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new FooExtension();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "/*cursor*/", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_convert_to_nested_cursor3() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new Foo() {/*cursor*/};\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let source = buf;

    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("class Foo {}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private final class FooExtension extends Foo {\n");
    buf.push_str("    }\n");
    buf.push_str("\n");
    buf.push_str("    public void test() {\n");
    buf.push_str("        Foo foo = new FooExtension();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let expected = Expected::with_kind(CONVERT_ANONYMOUS_TO_NESTED, &buf, REFACTOR);

    let range = get_range_len(&source, "/*cursor*/", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}
