//! `setupModularProject` of OrganizeImportsCommandTest, AdvancedOrganizeImportsHandlerTest
//! and CleanUpsTest: a named module with other modules on its module path.
use super::jdtls::Workspace;
use std::collections::BTreeMap;
use std::path::Path;

pub fn java9(mut options: BTreeMap<String, String>) -> BTreeMap<String, String> {
    for key in ["source", "compliance", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "9".into());
    }
    options
}

/// Creates `module-info.java` with `descriptor` in `root` and returns its uri.
pub fn setup_modular_project(ws: &mut Workspace, root: &Path, options: &BTreeMap<String, String>, with_alternative: bool, descriptor: &str) -> String {
    ws.set_project_options(root, options);
    add_module_project(ws, root, "dependency", "dep", "One", options);
    if with_alternative {
        add_module_project(ws, root, "alternative", "alternative", "Two", options);
    }
    ws.create_cu(root, "src", "", "module-info.java", descriptor)
}

fn add_module_project(ws: &mut Workspace, root: &Path, module: &str, package: &str, type_name: &str, options: &BTreeMap<String, String>) {
    let dependency = ws.new_project(module, options);
    ws.create_cu(&dependency, "src", "", "module-info.java", &format!("module {module} {{ exports {package}; }}"));
    ws.create_cu(&dependency, "src", package, &format!("{type_name}.java"), &format!("package {package}; public class {type_name} {{}}"));
    ws.add_project_dependency(root, module, true);
}
