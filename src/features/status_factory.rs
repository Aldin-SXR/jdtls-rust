//! `StatusFactory`: a structured error status with its originating plug-in
//! and optional cause. Keep the error severity distinct from LSP message types.

pub const ERROR: i32 = 4;
pub const PLUGIN_ID: &str = "org.eclipse.jdt.ls.core";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub message: String,
    pub severity: i32,
    pub plugin: String,
    pub exception: Option<String>,
}

pub fn new_error_status(message: &str) -> Status {
    Status {
        message: message.to_owned(),
        severity: ERROR,
        plugin: PLUGIN_ID.to_owned(),
        exception: None,
    }
}

pub fn new_error_status_with(message: &str, exception: &str) -> Status {
    Status {
        exception: Some(exception.to_owned()),
        ..new_error_status(message)
    }
}
