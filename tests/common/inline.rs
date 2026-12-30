//! Shared steps of `InlineMethodTest`, `InlineConstantTest` and `InlineVariableTest`: the inline
//! refactorings as a code action and as a `java/getRefactorEdit` request.

use serde_json::{json, Value};

use super::jdtls::test_default_options;
use super::quickfix::{evaluate_workspace_edit, get_selection_range, get_title, QuickFixTest};

pub struct InlineTest {
    pub t: QuickFixTest,
    pub root: std::path::PathBuf,
    title: &'static str,
    operation: &'static str,
}

impl InlineTest {
    /// `confirmation`: `isInlineRefactoringConfirmationSupported()`; `resolve`: `isResolveCodeActionSupported()`.
    pub fn with(title: &'static str, operation: &'static str, confirmation: bool, resolve: bool) -> Self {
        let mut t = QuickFixTest::new();
        t.set_selection_test();
        if confirmation {
            t.ws.init_options["extendedClientCapabilities"]["inlineRefactoringConfirmationSupport"] = json!(true);
        }
        if resolve {
            t.ws.capabilities["textDocument"]["codeAction"]["dataSupport"] = json!(true);
            t.ws.capabilities["textDocument"]["codeAction"]["resolveSupport"] = json!({ "properties": ["edit"] });
        }
        let root = t.ws.new_empty_project(&test_default_options());
        InlineTest { t, root, title, operation }
    }

    pub fn unit(&mut self, source: &str) -> String {
        self.t.ws.create_cu(&self.root, "src", "test", "E.java", &format!("package test;\n{source}"))
    }

    pub fn params(&self, unit: &str) -> Value {
        json!({ "textDocument": { "uri": unit }, "range": get_selection_range(&self.t.ws.read(unit)), "context": { "diagnostics": [] } })
    }

    pub fn request_with(&mut self, context: &Value, token: Option<&str>) -> Value {
        self.t.ws.request("java/getRefactorEdit", json!({ "command": self.operation, "context": context, "confirmationToken": token }))
    }

    pub fn request(&mut self, unit: &str) -> Value {
        let params = self.params(unit);
        self.request_with(&params, None)
    }

    /// `evaluateWorkspaceEdit(result.edit)`.
    pub fn evaluate(&self, edit: &Value) -> String {
        evaluate_workspace_edit(&self.t.ws, edit).unwrap()
    }

    fn action(&mut self, unit: &str) -> Option<Value> {
        let title = self.title;
        self.t.evaluate_code_actions(unit).into_iter().find(|a| get_title(a) == title)
    }

    pub fn assert_command(&mut self, unit: &str) {
        let action = self.action(unit).expect(self.title);
        assert_eq!("refactor.inline", action["kind"]);
        assert!(action["edit"].is_null());
        assert_eq!("java.action.applyRefactoringCommand", action["command"]["command"]);
        assert_eq!(self.operation, action["command"]["arguments"][0]);
    }

    pub fn assert_not_offered(&mut self, unit: &str) {
        let title = self.title;
        self.t.assert_code_action_not_exists(unit, title);
    }

    pub fn assert_inlined(&mut self, unit: &str, expected: &str) {
        self.assert_command(unit);
        let result = self.request(unit);
        assert_normal_edit(&result);
        assert_eq!(expected, self.evaluate(&result["edit"]));
    }

    /// `getLegacyEdit(unit, resolveSupported)`.
    pub fn legacy_edit(&mut self, unit: &str) -> Value {
        let mut action = self.action(unit).expect(self.title);
        assert_eq!("refactor.inline", action["kind"]);
        assert!(action["command"].is_null(), "Older clients must not receive the new Inline command");
        if action["edit"].is_null() {
            assert!(!action["data"].is_null());
            action = self.t.ws.request("codeAction/resolve", action);
        }
        assert!(action["command"].is_null());
        assert!(!action["edit"].is_null());
        action["edit"].clone()
    }

    /// `assertConfirmation(unit, operation)`: the confirmed edit.
    pub fn assert_confirmation(&mut self, unit: &str) -> Value {
        let mut context = self.params(unit);
        let first = self.request_with(&context, None);
        assert!(first["edit"].is_null(), "{first:#}");
        assert!(first["errorMessage"].is_string());
        let token = first["confirmationToken"].as_str().expect("token").to_owned();
        let assert_stale = |result: Value| {
            assert_failure(&result);
            assert!(result["errorMessage"].as_str().unwrap().contains("conditions changed"), "{result:#}");
        };
        assert_stale(self.request_with(&context, Some("invalid-token")));
        let original = self.t.ws.read(unit);
        self.t.ws.open(unit);
        self.t.ws.change(unit, &format!("{original}\n// source changed\n"));
        assert_stale(self.request_with(&context, Some(&token)));
        self.t.ws.change(unit, &original);
        context["context"]["diagnostics"] = json!([{ "range": context["range"], "message": "Refreshed client diagnostics" }]);
        context["workDoneToken"] = json!("updated-progress-token");
        context["partialResultToken"] = json!("updated-results-token");
        let confirmed = self.request_with(&context, Some(&token));
        assert_normal_edit(&confirmed);
        confirmed["edit"].clone()
    }
}

pub fn assert_normal_edit(result: &Value) {
    assert!(!result["edit"].is_null(), "{result:#}");
    assert!(result["errorMessage"].is_null());
    assert!(result["confirmationToken"].is_null());
}

pub fn assert_failure(result: &Value) {
    assert!(result["edit"].is_null(), "{result:#}");
    assert!(result["errorMessage"].is_string());
    assert!(result["confirmationToken"].is_null());
}
