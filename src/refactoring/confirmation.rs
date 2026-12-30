//! Port of jdt.ls `RefactoringConfirmation`: a refactoring with problems is applied only after the
//! user confirmed them; the token ties the confirmation to the source and the problems shown.

use serde_json::{json, Value};

use super::Status;
use crate::project::gradle::sha256::Sha256;

fn update(digest: &mut Sha256, value: &str) {
    digest.update(&(value.len() as u32).to_be_bytes());
    digest.update(value.as_bytes());
}

/// `createToken(operationId, status, confirmationInputs)`: a lowercase hexadecimal SHA-256 fingerprint.
pub fn create_token(operation: &str, status: &Status, inputs: &[Value]) -> String {
    let mut digest = Sha256::default();
    update(&mut digest, operation);
    for input in inputs {
        update(&mut digest, &input.to_string());
    }
    for entry in &status.entries {
        update(&mut digest, &entry.severity.to_string());
        update(&mut digest, super::move_handler::message_of(&entry.message));
    }
    crate::project::gradle::sha256::hex(&digest.finalize())
}

/// The messages of the entries, one per line.
pub fn messages(status: &Status, distinct: bool) -> String {
    let mut out: Vec<&str> = Vec::new();
    for entry in &status.entries {
        let message = super::move_handler::message_of(&entry.message);
        if !distinct || !out.contains(&message) {
            out.push(message);
        }
    }
    out.join("\n")
}

/// The answer when `status` has problems the user has to confirm or the confirmation is outdated;
/// `None` when the edit can be returned.
pub fn check(operation: &str, description: &str, status: &Status, messages: String, inputs: &[Value], token: Option<&str>) -> Option<Value> {
    if !status.has_error() {
        return None;
    }
    let expected = create_token(&format!("{operation}Confirmation:v1"), status, inputs);
    match token {
        None => Some(json!({ "errorMessage": messages, "confirmationToken": expected })),
        Some(token) if token != expected => Some(json!({ "errorMessage": format!(
            "Failed to {description} because the source or refactoring conditions changed after the problems were shown. Run the refactoring again to review the current problems."
        ) })),
        Some(_) => None,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_confirmation_token_fingerprints_inputs_and_problems() {
        let mut status = Status::error("problem");
        let token = |status: &Status, source: &str| create_token("operation:v1", status, &[json!("request"), json!(source)]);
        let first = token(&status, "source");
        assert_eq!(64, first.len());
        assert_eq!(first, token(&status, "source"));
        assert_ne!(first, token(&status, "changed source"));
        status.add_warning("another problem");
        assert_ne!(first, token(&status, "source"));
    }
}
