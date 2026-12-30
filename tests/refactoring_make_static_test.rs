//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.MakeStaticTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range_len, Expected, QuickFixTest};

/// `RefactoringCoreMessages.MakeStaticRefactoring_name`.
const MAKE_STATIC: &str = "Make Static";
const REFACTOR_INLINE: &str = "refactor.inline";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    t.set_selection_test();
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

#[test]
fn test_array_parameter_and_return_type() {
    let (mut t, root) = setup();

    let input = "public class Foo {\n".to_owned()
        + "\n"
        + "	public String[] bar(String[] ending) {\n"
        + "		String[] j = new String[] {ending[0], ending[1]};\n"
        + "		return j;\n"
        + "	}\n"
        + "\n"
        + "	public static void foo() {\n"
        + "		Foo instance = new Foo();\n"
        + "		String[] stringArray = new String[] {\"bar\", \"bar\"};\n"
        + "		String[] j = instance.bar(stringArray);\n"
        + "	}\n"
        + "}";

    let cu = t.ws.create_cu(&root, "src", "", "Foo.java", &input);

    let output = "public class Foo {\n".to_owned()
        + "\n"
        + "	public static String[] bar(String[] ending) {\n"
        + "		String[] j = new String[] {ending[0], ending[1]};\n"
        + "		return j;\n"
        + "	}\n"
        + "\n"
        + "	public static void foo() {\n"
        + "		Foo instance = new Foo();\n"
        + "		String[] stringArray = new String[] {\"bar\", \"bar\"};\n"
        + "		String[] j = Foo.bar(stringArray);\n"
        + "	}\n"
        + "}";

    let expected = Expected::with_kind(MAKE_STATIC, &output, REFACTOR_INLINE);
    let range = get_range_len(&input, "bar(String[] ending)", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_concatenated_field_access_and_qualified_names() {
    let (mut t, root) = setup();

    let input = "public class Foo {\n".to_owned()
        + "	Foo foo;\n"
        + "\n"
        + "	int i= 0;\n"
        + "\n"
        + "	public void bar() {\n"
        + "		//Field Access\n"
        + "		this.foo.foo.foo.method();\n"
        + "		this.getInstance().getInstance().method();\n"
        + "		foo.getInstance().foo.getInstance().foo.method();\n"
        + "		getInstance().foo.getInstance().foo.getInstance().method();\n"
        + "\n"
        + "		this.foo.foo.foo.i++;\n"
        + "		this.getInstance().getInstance().i++;\n"
        + "		foo.getInstance().foo.getInstance().i++;\n"
        + "		getInstance().foo.getInstance().foo.getInstance().i++;\n"
        + "\n"
        + "		//Qualified Name\n"
        + "		foo.foo.foo = foo.foo;\n"
        + "	}\n"
        + "\n"
        + "	public Foo getInstance() {\n"
        + "		return this;\n"
        + "	}\n"
        + "\n"
        + "	public void method() {\n"
        + "	}\n"
        + "}";

    let cu = t.ws.create_cu(&root, "src", "", "Foo.java", &input);

    let output = "public class Foo {\n".to_owned()
        + "	Foo foo;\n"
        + "\n"
        + "	int i= 0;\n"
        + "\n"
        + "	public static void bar(Foo foo) {\n"
        + "		//Field Access\n"
        + "		foo.foo.foo.foo.method();\n"
        + "		foo.getInstance().getInstance().method();\n"
        + "		foo.foo.getInstance().foo.getInstance().foo.method();\n"
        + "		foo.getInstance().foo.getInstance().foo.getInstance().method();\n"
        + "\n"
        + "		foo.foo.foo.foo.i++;\n"
        + "		foo.getInstance().getInstance().i++;\n"
        + "		foo.foo.getInstance().foo.getInstance().i++;\n"
        + "		foo.getInstance().foo.getInstance().foo.getInstance().i++;\n"
        + "\n"
        + "		//Qualified Name\n"
        + "		foo.foo.foo.foo = foo.foo.foo;\n"
        + "	}\n"
        + "\n"
        + "	public Foo getInstance() {\n"
        + "		return this;\n"
        + "	}\n"
        + "\n"
        + "	public void method() {\n"
        + "	}\n"
        + "}";

    let expected = Expected::with_kind(MAKE_STATIC, &output, REFACTOR_INLINE);
    let range = get_range_len(&input, "bar()", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_duplicate_param_name() {
    let (mut t, root) = setup();

    let input = "public class Foo {\n".to_owned()
        + "\n"
        + "	String j= \"\";\n"
        + "\n"
        + "	public String bar(String foo) {\n"
        + "		String i= this.j;\n"
        + "		return i;\n"
        + "	}\n"
        + "\n"
        + "	public void method() {\n"
        + "		String j= this.bar(\"bar\");\n"
        + "	}\n"
        + "}";

    let cu = t.ws.create_cu(&root, "src", "", "Foo.java", &input);

    let output = "public class Foo {\n".to_owned()
        + "\n"
        + "	String j= \"\";\n"
        + "\n"
        + "	public static String bar(Foo foo2, String foo) {\n"
        + "		String i= foo2.j;\n"
        + "		return i;\n"
        + "	}\n"
        + "\n"
        + "	public void method() {\n"
        + "		String j= Foo.bar(this, \"bar\");\n"
        + "	}\n"
        + "}";

    let expected = Expected::with_kind(MAKE_STATIC, &output, REFACTOR_INLINE);
    let range = get_range_len(&input, "bar(String foo)", 0);
    t.assert_code_actions_range(&cu, range, &[expected]);
}

#[test]
fn test_default_interface_method_not_offered() {
    let (mut t, root) = setup();
    let input = "public interface Foo {\n\n\tdefault void bar() {\n\t\tSystem.out.println(\"bar\");\n\t}\n}";
    let cu = t.ws.create_cu(&root, "src", "", "Foo.java", input);
    let range = get_range_len(input, "bar()", 0);
    let actions = t.evaluate_code_actions_range(&cu, range);
    assert!(actions.iter().all(|a| common::quickfix::get_title(a) != MAKE_STATIC), "{actions:#?}");
}
