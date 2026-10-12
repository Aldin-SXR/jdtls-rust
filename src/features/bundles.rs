//! `java.reloadBundles`: Rust chooses bundle replacements and registers delegate
//! commands. Equinox supplies native bundle, extension-registry and class-loading facts.
use crate::features::bundle_host::BundleHost;
use crate::features::execute_command::{
    CommandError, DelegateCommandHandler, DelegateCommandHandlerDescriptor,
    WorkspaceExecuteCommandHandler,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const DELEGATE_COMMAND_HANDLER: &str = "org.eclipse.jdt.ls.core.delegateCommandHandler";
static HOST: once_cell::sync::OnceCell<BundleHost> = once_cell::sync::OnceCell::new();
static REGISTERED: once_cell::sync::Lazy<Mutex<HashSet<String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashSet::new()));

struct BundleCommandHandler {
    host: BundleHost,
    bundle_id: u64,
    class: String,
}
impl DelegateCommandHandler for BundleCommandHandler {
    fn execute_command(
        &self,
        command_id: &str,
        arguments: &[Value],
    ) -> Result<Value, CommandError> {
        self.host
            .invoke_bundle(self.bundle_id, &self.class, command_id, arguments)
            .map_err(|error| CommandError::Exception(Some(error)))
    }
}

/// Read native IConfigurationElement data; each descriptor retains its actual
/// contributing bundle ID so different versions cannot execute each other's classes.
fn contributions(elements: &[Value]) -> Vec<(u64, String, Vec<String>)> {
    elements
        .iter()
        .filter_map(|element| {
            if element["name"] != "delegateCommandHandler" {
                return None;
            }
            let class = element["attributes"]["class"].as_str()?.to_owned();
            let id = element["bundle"]["id"].as_u64()?;
            let commands = element["children"]
                .as_array()?
                .iter()
                .filter(|child| child["name"] == "command")
                .filter_map(|child| child["attributes"]["id"].as_str().map(str::to_owned))
                .collect();
            Some((id, class, commands))
        })
        .collect()
}

pub fn load_bundles(locations: &[String]) -> bool {
    if locations.is_empty() {
        return true;
    }
    let host = match HOST.get_or_try_init(BundleHost::new) {
        Ok(host) => host,
        Err(error) => {
            tracing::warn!(%error,"cannot start Java extension host");
            return false;
        }
    };
    let loaded = host.load_bundles(locations);
    if let Err(error) = &loaded {
        tracing::warn!(%error,"cannot load Java extension bundles");
    }
    let elements = match host.configuration_elements(DELEGATE_COMMAND_HANDLER) {
        Ok(elements) => elements,
        Err(error) => {
            tracing::warn!(%error,"cannot read delegate command contributions");
            return false;
        }
    };
    let descriptors = contributions(&elements);
    let ids: HashSet<String> = descriptors
        .iter()
        .map(|(id, class, _)| format!("java-bundle/{id}/{class}"))
        .collect();
    let registry = WorkspaceExecuteCommandHandler::instance();
    let mut registered = REGISTERED.lock().unwrap_or_else(|error| error.into_inner());
    registry.unregister_where(|id| id.starts_with("java-bundle/") && !ids.contains(id));
    for (id, class, commands) in descriptors {
        let descriptor_id = format!("java-bundle/{id}/{class}");
        if registered.contains(&descriptor_id) {
            continue;
        }
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        let native = host.clone();
        registry.register(DelegateCommandHandlerDescriptor::new(
            descriptor_id,
            &commands,
            move || {
                Arc::new(BundleCommandHandler {
                    host: native.clone(),
                    bundle_id: id,
                    class: class.clone(),
                })
            },
        ));
    }
    *registered = ids;
    loaded.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_the_contributed_commands() {
        let elements = serde_json::json!([{"name":"delegateCommandHandler","attributes":{"class":"a.B"},"bundle":{"id":17},"children":[{"name":"command","attributes":{"id":"x.one"}},{"name":"command","attributes":{"id":"x.two"}}]}]);
        assert_eq!(
            vec![(
                17,
                "a.B".to_owned(),
                vec!["x.one".to_owned(), "x.two".to_owned()]
            )],
            contributions(elements.as_array().unwrap())
        );
    }
}
