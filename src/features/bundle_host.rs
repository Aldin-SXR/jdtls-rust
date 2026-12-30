//! Bundle loading policy over native Equinox operations.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

static JAVA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// The Java the server is configured with, for the extension host.
pub fn set_java(java: String) {
    let _ = JAVA.set(java);
}

pub const UNINSTALLED: u32 = 1;
pub const STARTING: u32 = 8;
pub const ACTIVE: u32 = 32;

struct Process {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Process {
    fn call(&mut self, request: Value) -> Result<Value, String> {
        serde_json::to_writer(&mut self.input, &request).map_err(|e| e.to_string())?;
        writeln!(&mut self.input)
            .and_then(|_| self.input.flush())
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        if self
            .output
            .read_line(&mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            return Err("Java bundle host closed".into());
        }
        let response: Value =
            serde_json::from_str(&line).map_err(|e| format!("Invalid bundle response: {e}"))?;
        if let Some(error) = response.get("error").and_then(Value::as_str) {
            return Err(error.to_owned());
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| "Missing bundle result".into())
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = writeln!(self.input, "{{\"op\":\"shutdown\"}}");
        let _ = self.input.flush();
        for _ in 0..100 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[derive(Clone)]
pub struct BundleHost {
    process: Arc<Mutex<Process>>,
}
#[derive(Clone)]
pub struct Bundle {
    host: BundleHost,
    id: u64,
}
impl BundleHost {
    pub fn new() -> Result<Self, String> {
        let java = JAVA.get().map(std::path::PathBuf::from).or_else(|| std::env::var_os("JAVA_HOME")
            .map(|home| std::path::PathBuf::from(home).join("bin/java")))
            .unwrap_or_else(|| "java".into());
        let mut command = Command::new(java);
        command.args(std::env::args().filter(|argument| argument.starts_with("-D")));
        command
            .arg("-jar")
            .arg(crate::embedded_jar::jar_path().map_err(|e| e.to_string())?)
            .arg("--bundle-host");
        Self::start(command)
    }
    pub fn configuration_elements(&self, point: &str) -> Result<Vec<Value>, String> {
        serde_json::from_value(self.call(json!({"op":"configurationElements","point":point}))?)
            .map_err(|e| e.to_string())
    }
    pub fn invoke_bundle(
        &self,
        id: u64,
        class: &str,
        command: &str,
        arguments: &[Value],
    ) -> Result<Value, String> {
        self.call(json!({"op":"invoke","bundleId":id,"class":class,"command":command,"arguments":arguments}))
    }

    pub fn start(mut command: Command) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| e.to_string())?;
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Ok(Self {
            process: Arc::new(Mutex::new(Process {
                child,
                input,
                output,
            })),
        })
    }
    fn call(&self, request: Value) -> Result<Value, String> {
        self.process
            .lock()
            .map_err(|e| e.to_string())?
            .call(request)
    }
    pub fn load_bundles(&self, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut process = self.process.lock().map_err(|e| e.to_string())?;
        let mut start = std::collections::BTreeSet::new();
        let mut refresh = std::collections::BTreeSet::new();
        let mut errors = Vec::new();
        for path in paths.iter().filter(|s| !s.is_empty()) {
            let result = (|| -> Result<(), String> {
                let metadata = process.call(json!({"op":"metadata","archive":path}))?;
                let location = get_bundle_location(path, true)?;
                let found =
                    process.call(json!({"op":"find","symbolicName":metadata["symbolicName"]}))?;
                let found = found.as_array().ok_or("Invalid installed bundle list")?;
                let candidates: Vec<&Value> = if metadata["singleton"] == true {
                    if found.len() > 1 {
                        return Err(format!(
                            "Multiple singleton bundles are installed: {}",
                            metadata["symbolicName"]
                        ));
                    }
                    found.iter().collect()
                } else {
                    found
                        .iter()
                        .filter(|b| b["version"] == metadata["version"])
                        .take(1)
                        .collect()
                };
                for old in candidates {
                    if old["location"] == location && old["version"] == metadata["version"] {
                        return Ok(());
                    }
                    let id = old["id"].as_u64().ok_or("Missing bundle id")?;
                    if process.call(json!({"op":"uninstall","id":id}))? == true {
                        refresh.insert(id);
                        start.remove(&id);
                    } else if old["version"] == metadata["version"] {
                        // Already installed and required by JDT LS: it cannot be replaced.
                        return Ok(());
                    } else {
                        return Err(format!(
                            "Cannot refresh bundle {} because its dependency closure includes the org.eclipse.jdt.ls.core bundle.",
                            old["symbolicName"].as_str().unwrap_or_default()
                        ));
                    }
                }
                let installed = process.call(json!({"op":"install","location":location}))?;
                start.insert(installed["id"].as_u64().ok_or("Missing bundle id")?);
                Ok(())
            })();
            if let Err(error) = result {
                errors.push(error)
            }
        }
        if let Err(error) = process.call(json!({"op":"refresh","ids":refresh})) {
            errors.push(error)
        }
        for id in start {
            if let Err(error) = process.call(json!({"op":"start","id":id})) {
                errors.push(error)
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
    /// The installed bundles with a symbolic name and their versions, newest first.
    #[allow(dead_code)]
    pub fn find_bundles(&self, symbolic_name: &str) -> Result<Vec<(Bundle, String)>, String> {
        let found = self.call(json!({"op":"find","symbolicName":symbolic_name}))?;
        Ok(found
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| {
                Some((Bundle { host: self.clone(), id: b["id"].as_u64()? }, b["version"].as_str()?.to_owned()))
            })
            .collect())
    }
    pub fn get_bundle(&self, location: &str) -> Result<Option<Bundle>, String> {
        let value = self.call(json!({"op":"get","location":location}))?;
        if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(Bundle {
                host: self.clone(),
                id: value["id"].as_u64().ok_or("Missing bundle id")?,
            }))
        }
    }
    pub fn extension_results(&self, point: &str) -> Result<Vec<String>, String> {
        serde_json::from_value(self.call(json!({"op":"extension","point":point}))?)
            .map_err(|e| e.to_string())
    }
    pub fn invoke(&self, class: &str, command: &str, arguments: &[Value]) -> Result<Value, String> {
        self.call(json!({"op":"invoke","class":class,"command":command,"arguments":arguments}))
    }
}
impl Bundle {
    pub fn get_state(&self) -> u32 {
        self.host
            .call(json!({"op":"state","id":self.id}))
            .expect("read native bundle state")
            .as_u64()
            .expect("native bundle state") as u32
    }
    pub fn load_class(&mut self, name: &str) -> Result<(), String> {
        self.host
            .call(json!({"op":"loadClass","id":self.id,"name":name}))
            .map(|_| ())
    }
    pub fn uninstall(&mut self) -> Result<(), String> {
        self.host
            .call(json!({"op":"uninstall","id":self.id}))
            .map(|_| ())
    }
}
pub fn get_bundle_location(path: &str, use_reference: bool) -> Result<String, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let uri = url::Url::from_file_path(absolute)
        .map_err(|_| "Invalid bundle path")?
        .to_string();
    let native_uri = uri
        .strip_prefix("file://")
        .map(|p| format!("file:{p}"))
        .unwrap_or(uri);
    Ok(if use_reference {
        format!("reference:{native_uri}")
    } else {
        native_uri
    })
}
