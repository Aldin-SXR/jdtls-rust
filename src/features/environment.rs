//! `Environment`: environment variables take precedence over JVM properties.
//! Java supplies its property data; lookup and fallback behavior live in Rust.

use std::collections::HashMap;
use std::process::Command;
use std::sync::OnceLock;

pub fn get_environment(name: Option<&str>) -> Option<String> {
    name.filter(|name| !name.is_empty())
        .and_then(|name| std::env::var(name).ok())
}

pub fn get_property(name: Option<&str>) -> Option<String> {
    let name = name.filter(|name| !name.is_empty())?;
    static PROPERTIES: OnceLock<HashMap<String, String>> = OnceLock::new();
    PROPERTIES
        .get_or_init(|| {
            let java = std::env::var_os("JAVA_HOME")
                .map(|home| std::path::PathBuf::from(home).join("bin/java"))
                .unwrap_or_else(|| "java".into());
            let Ok(jar) = crate::embedded_jar::jar_path() else {
                return HashMap::new();
            };
            let mut command = Command::new(java);
            command.args(std::env::args().filter(|argument| argument.starts_with("-D")));
            let output = command
                .arg("-jar")
                .arg(jar)
                .arg("--system-properties")
                .output();
            match output {
                Ok(output) if output.status.success() => {
                    serde_json::from_slice(&output.stdout).unwrap_or_default()
                }
                _ => HashMap::new(),
            }
        })
        .get(name)
        .cloned()
}

pub fn get(name: Option<&str>) -> Option<String> {
    get_environment(name).or_else(|| get_property(name))
}

pub fn get_or(name: &str, default: &str) -> String {
    get(Some(name)).unwrap_or_else(|| default.to_owned())
}
