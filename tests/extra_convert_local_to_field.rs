//! Extra scenarios beyond the upstream suite: "Convert Local Variable to Field"
//! (`PromoteTempToFieldRefactoring`), which jdt.ls offers as "Extract to field" on a local
//! variable. Upstream has no test for it. The expected texts were captured from jdt.ls 1.58.0
//! (`JDTLS_ORACLE=1` runs this file against it).
//!
//! * the basic client gets the edit in the code action;
//! * a client with `advancedExtractRefactoringSupport` gets a `convertVariableToField` command
//!   listing the initialization scopes the refactoring allows, and `java/getRefactorEdit` returns
//!   the edit for each scope.
mod common;

use common::jdtls::test_default_options;
use common::quickfix::{evaluate_workspace_edit, get_selection_range, QuickFixTest};
use serde_json::{json, Value};

/// `(name, source, edit of the code action for a basic client, scopes of the command of an
/// advanced client (None: no action), edit per scope ("default": no scope given))`.
type Case = (&'static str, &'static str, Option<&'static str>, Option<&'static [&'static str]>, &'static [(&'static str, &'static str)]);

fn client(advanced: bool) -> QuickFixTest {
    let mut t = QuickFixTest::new();
    if advanced {
        t.ws.init_options["extendedClientCapabilities"]["advancedExtractRefactoringSupport"] = json!(true);
    }
    t.set_selection_test();
    t.set_only(&["refactor"]);
    t
}

fn project(t: &mut QuickFixTest, source: &str) -> String {
    let mut options = test_default_options();
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "21".into());
    }
    let root = t.ws.new_empty_project(&options);
    t.ws.create_cu(&root, "src", "test1", "E.java", source)
}

fn extract_field_actions(t: &mut QuickFixTest, uri: &str) -> Vec<Value> {
    t.evaluate_code_actions(uri).into_iter().filter(|a| a["kind"] == "refactor.extract.field").collect()
}

/// The edit `java/getRefactorEdit` returns for the marked selection.
fn refactor_edit(t: &mut QuickFixTest, uri: &str, scope: Option<&str>) -> Value {
    let diagnostics = t.diagnostics(uri);
    let range = get_selection_range(&t.ws.read(uri));
    let arguments = match scope {
        Some(scope) => json!([scope]),
        None => json!([]),
    };
    t.ws.request(
        "java/getRefactorEdit",
        json!({
            "command": "convertVariableToField",
            "commandArguments": arguments,
            "context": { "textDocument": { "uri": uri }, "range": range, "context": { "diagnostics": diagnostics, "only": ["refactor"] } }
        }),
    )
}

const CASES: &[Case] = &[
    ("simple", r#"package test1;
class E {
	void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ x = 5;

    void m() {
		System.out.println(x);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
        x = 5;
    }

    void m() {
		System.out.println(x);
	}
}
"#)]),
    ("noinit", r#"package test1;
class E {
	void m() {
		int /*]*/x/*[*/;
		x = 3;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 3;
		System.out.println(x);
	}
}
"#), Some(&[]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 3;
		System.out.println(x);
	}
}
"#)]),
    ("multi_second", r#"package test1;
class E {
	void m() {
		int a = 1, /*]*/b/*[*/ = 2, c = 3;
		System.out.println(a + b + c);
	}
}
"#, Some(r#"package test1;
class E {
	private int b;

    void m() {
		int a = 1;
        b = 2;
        int c = 3;
		System.out.println(a + b + c);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int b;

    void m() {
		int a = 1;
        b = 2;
        int c = 3;
		System.out.println(a + b + c);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int b;

    void m() {
		int a = 1;
        b = 2;
        int c = 3;
		System.out.println(a + b + c);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int b = 2;

    void m() {
		int a = 1, c = 3;
		System.out.println(a + b + c);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int b;

    E() {
        b = 2;
    }

    void m() {
		int a = 1, c = 3;
		System.out.println(a + b + c);
	}
}
"#)]),
    ("multi_first", r#"package test1;
class E {
	void m() {
		int /*]*/a/*[*/ = 1, b = 2, c = 3;
		System.out.println(a + b + c);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ a;

    void m() {
		a = 1;
        int /*]*/ b = 2, c = 3;
        System.out.println(a + b + c);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ a;

    void m() {
		a = 1;
        int /*]*/ b = 2, c = 3;
        System.out.println(a + b + c);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ a;

    void m() {
		a = 1;
        int /*]*/ b = 2, c = 3;
        System.out.println(a + b + c);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ a = 1;

    void m() {
		int /*]*/b = 2, c = 3;
		System.out.println(a + b + c);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ a;

    E() {
        a = 1;
    }

    void m() {
		int /*]*/b = 2, c = 3;
		System.out.println(a + b + c);
	}
}
"#)]),
    ("static_method", r#"package test1;
class E {
	static void m() {
		String /*]*/s/*[*/ = "a" + 1;
		System.out.println(s);
	}
}
"#, Some(r#"package test1;
class E {
	private static String /*]*/ s;

    static void m() {
		s = "a" + 1;
		System.out.println(s);
	}
}
"#), Some(&["Current method", "Field declaration"]), &[("default", r#"package test1;
class E {
	private static String /*]*/ s;

    static void m() {
		s = "a" + 1;
		System.out.println(s);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private static String /*]*/ s;

    static void m() {
		s = "a" + 1;
		System.out.println(s);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private static String /*]*/ s = "a" + 1;

    static void m() {
		System.out.println(s);
	}
}
"#)]),
    ("array_init", r#"package test1;
class E {
	void m() {
		int[] /*]*/arr/*[*/ = {1, 2, 3};
		System.out.println(arr.length);
	}
}
"#, Some(r#"package test1;
class E {
	private int[] /*]*/ arrs;

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int[] /*]*/ arrs;

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int[] /*]*/ arrs;

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int[] /*]*/ arrs = {1, 2, 3};

    void m() {
		System.out.println(arrs.length);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int[] /*]*/ arrs;

    E() {
        arrs = new int[] {1, 2, 3};
    }

    void m() {
		System.out.println(arrs.length);
	}
}
"#)]),
    ("extra_dims", r#"package test1;
class E {
	void m() {
		int /*]*/arr/*[*/[] = {1, 2, 3};
		System.out.println(arr.length);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ arrs/*[*/[];

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ arrs/*[*/[];

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ arrs/*[*/[];

    void m() {
		arrs = new int[] {1, 2, 3};
		System.out.println(arrs.length);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ arrs/*[*/[] = {1, 2, 3};

    void m() {
		System.out.println(arrs.length);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ arrs/*[*/[];

    E() {
        arrs = new int[] {1, 2, 3};
    }

    void m() {
		System.out.println(arrs.length);
	}
}
"#)]),
    ("var_type", r#"package test1;
import java.util.*;
class E {
	void m() {
		var /*]*/list/*[*/ = new ArrayList<String>();
		list.add("x");
	}
}
"#, Some(r#"package test1;
import java.util.*;
class E {
	private ArrayList<String> list;

    void m() {
		list = new ArrayList<String>();
		list.add("x");
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
import java.util.*;
class E {
	private ArrayList<String> list;

    void m() {
		list = new ArrayList<String>();
		list.add("x");
	}
}
"#), ("Current method", r#"package test1;
import java.util.*;
class E {
	private ArrayList<String> list;

    void m() {
		list = new ArrayList<String>();
		list.add("x");
	}
}
"#), ("Field declaration", r#"package test1;
import java.util.*;
class E {
	private ArrayList<String> list = new ArrayList<String>();

    void m() {
		list.add("x");
	}
}
"#), ("Class constructors", r#"package test1;
import java.util.*;
class E {
	private ArrayList<String> list;

    E() {
        list = new ArrayList<String>();
    }

    void m() {
		list.add("x");
	}
}
"#)]),
    ("final_local", r#"package test1;
class E {
	void m() {
		final int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ x = 5;

    void m() {
		System.out.println(x);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
        x = 5;
    }

    void m() {
		System.out.println(x);
	}
}
"#)]),
    ("generic", r#"package test1;
import java.util.*;
class E<T> {
	void m(T t) {
		List<T> /*]*/l/*[*/ = new ArrayList<T>();
		l.add(t);
	}
}
"#, Some(r#"package test1;
import java.util.*;
class E<T> {
	private List<T> /*]*/ l;

    void m(T t) {
		l = new ArrayList<T>();
		l.add(t);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
import java.util.*;
class E<T> {
	private List<T> /*]*/ l;

    void m(T t) {
		l = new ArrayList<T>();
		l.add(t);
	}
}
"#), ("Current method", r#"package test1;
import java.util.*;
class E<T> {
	private List<T> /*]*/ l;

    void m(T t) {
		l = new ArrayList<T>();
		l.add(t);
	}
}
"#), ("Field declaration", r#"package test1;
import java.util.*;
class E<T> {
	private List<T> /*]*/ l = new ArrayList<T>();

    void m(T t) {
		l.add(t);
	}
}
"#), ("Class constructors", r#"package test1;
import java.util.*;
class E<T> {
	private List<T> /*]*/ l;

    E() {
        l = new ArrayList<T>();
    }

    void m(T t) {
		l.add(t);
	}
}
"#)]),
    ("method_tparam", r#"package test1;
import java.util.*;
class E {
	<T> void m(T t) {
		List<T> /*]*/l/*[*/ = new ArrayList<T>();
		l.add(t);
	}
}
"#, None, None, &[]),
    ("name_conflict", r#"package test1;
class E {
	int x;
	void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	int x;
    private int /*]*/ x2;
	void m() {
		x2 = 5;
		System.out.println(x2);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	int x;
    private int /*]*/ x2;
	void m() {
		x2 = 5;
		System.out.println(x2);
	}
}
"#), ("Current method", r#"package test1;
class E {
	int x;
    private int /*]*/ x2;
	void m() {
		x2 = 5;
		System.out.println(x2);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	int x;
    private int /*]*/ x2 = 5;
	void m() {
		System.out.println(x2);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	int x;
    private int /*]*/ x2;
	E() {
        x2 = 5;
    }
    void m() {
		System.out.println(x2);
	}
}
"#)]),
    ("with_ctor", r#"package test1;
class E {
	int f;
	E() {
		f = 1;
	}
	E(int a) {
		this();
	}
	void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	int f;
    private int /*]*/ x;
	E() {
		f = 1;
	}
	E(int a) {
		this();
	}
	void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	int f;
    private int /*]*/ x;
	E() {
		f = 1;
	}
	E(int a) {
		this();
	}
	void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Current method", r#"package test1;
class E {
	int f;
    private int /*]*/ x;
	E() {
		f = 1;
	}
	E(int a) {
		this();
	}
	void m() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	int f;
    private int /*]*/ x = 5;
	E() {
		f = 1;
	}
	E(int a) {
		this();
	}
	void m() {
		System.out.println(x);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	int f;
    private int /*]*/ x;
	E() {
		f = 1;
        x = 5;
	}
	E(int a) {
		this();
	}
	void m() {
		System.out.println(x);
	}
}
"#)]),
    ("ctor_method", r#"package test1;
class E {
	E() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    E() {
		x = 5;
		System.out.println(x);
	}
}
"#), Some(&["Current method", "Field declaration"]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
		x = 5;
		System.out.println(x);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ x = 5;

    E() {
		System.out.println(x);
	}
}
"#)]),
    ("prefix_naming", r#"package test1;
class E {
	void m() {
		int /*]*/count/*[*/ = 5;
		System.out.println(count);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ count;

    void m() {
		count = 5;
		System.out.println(count);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ count;

    void m() {
		count = 5;
		System.out.println(count);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ count;

    void m() {
		count = 5;
		System.out.println(count);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ count = 5;

    void m() {
		System.out.println(count);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ count;

    E() {
        count = 5;
    }

    void m() {
		System.out.println(count);
	}
}
"#)]),
    ("lambda_use", r#"package test1;
class E {
	void m() {
		int /*]*/x/*[*/ = 5;
		Runnable r = () -> System.out.println(x);
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		Runnable r = () -> System.out.println(x);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		Runnable r = () -> System.out.println(x);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ x;

    void m() {
		x = 5;
		Runnable r = () -> System.out.println(x);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ x = 5;

    void m() {
		Runnable r = () -> System.out.println(x);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
        x = 5;
    }

    void m() {
		Runnable r = () -> System.out.println(x);
	}
}
"#)]),
    ("in_switch", r#"package test1;
class E {
	void m(int k) {
		switch (k) {
		case 1:
			int /*]*/x/*[*/ = 5;
			System.out.println(x);
		}
	}
}
"#, Some(r#"package test1;
class E {
	private int /*]*/ x;

    void m(int k) {
		switch (k) {
		case 1:
			x = 5;
			System.out.println(x);
		}
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int /*]*/ x;

    void m(int k) {
		switch (k) {
		case 1:
			x = 5;
			System.out.println(x);
		}
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int /*]*/ x;

    void m(int k) {
		switch (k) {
		case 1:
			x = 5;
			System.out.println(x);
		}
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int /*]*/ x = 5;

    void m(int k) {
		switch (k) {
		case 1:
			System.out.println(x);
		}
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int /*]*/ x;

    E() {
        x = 5;
    }

    void m(int k) {
		switch (k) {
		case 1:
			System.out.println(x);
		}
	}
}
"#)]),
    ("local_class", r#"package test1;
class E {
	void m() {
		class L {}
		L /*]*/l/*[*/ = new L();
	}
}
"#, None, None, &[]),
    ("anonymous", r#"package test1;
class E {
	void m() {
		new Object() {
			void n() {
				int /*]*/x/*[*/ = 5;
				System.out.println(x);
			}
		};
	}
}
"#, Some(r#"package test1;
class E {
	void m() {
		new Object() {
			private int /*]*/ x;

            void n() {
				x = 5;
				System.out.println(x);
			}
		};
	}
}
"#), Some(&["Current method", "Field declaration"]), &[("default", r#"package test1;
class E {
	void m() {
		new Object() {
			private int /*]*/ x;

            void n() {
				x = 5;
				System.out.println(x);
			}
		};
	}
}
"#), ("Current method", r#"package test1;
class E {
	void m() {
		new Object() {
			private int /*]*/ x;

            void n() {
				x = 5;
				System.out.println(x);
			}
		};
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	void m() {
		new Object() {
			private int /*]*/ x = 5;

            void n() {
				System.out.println(x);
			}
		};
	}
}
"#)]),
    ("interface_default", r#"package test1;
interface E {
	default void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#, None, None, &[]),
    ("use_site", r#"package test1;
class E {
	void m() {
		int x = 5;
		System.out.println(/*]*/x/*[*/);
	}
}
"#, Some(r#"package test1;
class E {
	private int x;

    void m() {
		x = 5;
		System.out.println(/*]*/x/*[*/);
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private int x;

    void m() {
		x = 5;
		System.out.println(/*]*/x/*[*/);
	}
}
"#), ("Current method", r#"package test1;
class E {
	private int x;

    void m() {
		x = 5;
		System.out.println(/*]*/x/*[*/);
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private int x = 5;

    void m() {
		System.out.println(/*]*/x/*[*/);
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private int x;

    E() {
        x = 5;
    }

    void m() {
		System.out.println(/*]*/x/*[*/);
	}
}
"#)]),
    ("param", r#"package test1;
class E {
	void m(int /*]*/x/*[*/) {
		System.out.println(x);
	}
}
"#, None, None, &[]),
    ("fields_before", r#"package test1;
class E {
	int a;
	int b;
	void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
	int c;
}
"#, Some(r#"package test1;
class E {
	int a;
	int b;
	void m() {
		x = 5;
		System.out.println(x);
	}
	int c;
    private int /*]*/ x;
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	int a;
	int b;
	void m() {
		x = 5;
		System.out.println(x);
	}
	int c;
    private int /*]*/ x;
}
"#), ("Current method", r#"package test1;
class E {
	int a;
	int b;
	void m() {
		x = 5;
		System.out.println(x);
	}
	int c;
    private int /*]*/ x;
}
"#), ("Field declaration", r#"package test1;
class E {
	int a;
	int b;
	void m() {
		System.out.println(x);
	}
	int c;
    private int /*]*/ x = 5;
}
"#), ("Class constructors", r#"package test1;
class E {
	int a;
	int b;
	E() {
        x = 5;
    }
    void m() {
		System.out.println(x);
	}
    private int /*]*/ x;
	int c;
}
"#)]),
    ("nested_scope", r#"package test1;
class E {
	void m() {
		if (true) {
			String /*]*/s/*[*/ = "q";
			System.out.println(s);
		}
	}
}
"#, Some(r#"package test1;
class E {
	private String /*]*/ s;

    void m() {
		if (true) {
			s = "q";
			System.out.println(s);
		}
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
class E {
	private String /*]*/ s;

    void m() {
		if (true) {
			s = "q";
			System.out.println(s);
		}
	}
}
"#), ("Current method", r#"package test1;
class E {
	private String /*]*/ s;

    void m() {
		if (true) {
			s = "q";
			System.out.println(s);
		}
	}
}
"#), ("Field declaration", r#"package test1;
class E {
	private String /*]*/ s = "q";

    void m() {
		if (true) {
			System.out.println(s);
		}
	}
}
"#), ("Class constructors", r#"package test1;
class E {
	private String /*]*/ s;

    E() {
        s = "q";
    }

    void m() {
		if (true) {
			System.out.println(s);
		}
	}
}
"#)]),
    ("generic_method_call", r#"package test1;
import java.util.*;
class E {
	void m() {
		Map<String, List<Integer>> /*]*/m/*[*/ = new HashMap<>();
		m.clear();
	}
}
"#, Some(r#"package test1;
import java.util.*;
class E {
	private Map<String, List<Integer>> /*]*/ m;

    void m() {
		m = new HashMap<>();
		m.clear();
	}
}
"#), Some(&["Current method", "Field declaration", "Class constructors"]), &[("default", r#"package test1;
import java.util.*;
class E {
	private Map<String, List<Integer>> /*]*/ m;

    void m() {
		m = new HashMap<>();
		m.clear();
	}
}
"#), ("Current method", r#"package test1;
import java.util.*;
class E {
	private Map<String, List<Integer>> /*]*/ m;

    void m() {
		m = new HashMap<>();
		m.clear();
	}
}
"#), ("Field declaration", r#"package test1;
import java.util.*;
class E {
	private Map<String, List<Integer>> /*]*/ m = new HashMap<>();

    void m() {
		m.clear();
	}
}
"#), ("Class constructors", r#"package test1;
import java.util.*;
class E {
	private Map<String, List<Integer>> /*]*/ m;

    E() {
        m = new HashMap<>();
    }

    void m() {
		m.clear();
	}
}
"#)]),
];

#[test]
fn basic_client_gets_the_edit_in_the_code_action() {
    for (name, source, expected, _, _) in CASES {
        let mut t = client(false);
        let uri = project(&mut t, source);
        let actions = extract_field_actions(&mut t, &uri);
        match expected {
            None => assert!(actions.is_empty(), "{name}: {actions:#?}"),
            Some(expected) => {
                assert_eq!(actions.len(), 1, "{name}: {actions:#?}");
                assert_eq!(actions[0]["title"], "Extract to field", "{name}");
                let edit = evaluate_workspace_edit(&t.ws, &actions[0]["edit"]).expect("an edit");
                assert_eq!(*expected, edit, "{name}");
            }
        }
    }
}

#[test]
fn advanced_client_gets_a_command_with_the_initialization_scopes() {
    for (name, source, _, scopes, _) in CASES {
        let mut t = client(true);
        let uri = project(&mut t, source);
        let actions = extract_field_actions(&mut t, &uri);
        match scopes {
            None => assert!(actions.is_empty(), "{name}: {actions:#?}"),
            Some(scopes) => {
                assert_eq!(actions.len(), 1, "{name}: {actions:#?}");
                let command = &actions[0]["command"];
                assert_eq!(command["command"], "java.action.applyRefactoringCommand", "{name}");
                assert_eq!(command["arguments"][0], "convertVariableToField", "{name}");
                assert_eq!(command["arguments"][2]["initializedScopes"], json!(scopes), "{name}");
            }
        }
    }
}

#[test]
fn refactor_edit_for_every_initialization_scope() {
    for (name, source, _, scopes, edits) in CASES {
        if scopes.is_none() {
            continue;
        }
        let mut t = client(true);
        let uri = project(&mut t, source);
        for (scope, expected) in *edits {
            let scope = (*scope != "default").then_some(*scope);
            let result = refactor_edit(&mut t, &uri, scope);
            assert!(!result["edit"].is_null(), "{name} {scope:?}: {result}");
            let edit = evaluate_workspace_edit(&t.ws, &result["edit"]).expect("an edit");
            assert_eq!(*expected, edit, "{name} {scope:?}");
            assert_eq!(result["command"]["command"], "java.action.rename", "{name} {scope:?}");
        }
    }
}

/// The rename command points at the field name of the assignment that initializes it.
#[test]
fn rename_command_points_at_the_new_assignment() {
    let mut t = client(true);
    let uri = project(&mut t, r#"package test1;
class E {
	void m() {
		int /*]*/x/*[*/ = 5;
		System.out.println(x);
	}
}
"#);
    let result = refactor_edit(&mut t, &uri, Some("Current method"));
    let edit = evaluate_workspace_edit(&t.ws, &result["edit"]).unwrap();
    let rename = &result["command"]["arguments"][0];
    let offset = rename["offset"].as_u64().unwrap() as usize;
    assert_eq!(&edit[offset..offset + 5], "x = 5", "{edit}");
    assert_eq!(rename["length"], 1);
}
