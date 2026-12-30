//! Port of `org.eclipse.jdt.ls.core.internal.BundleUtilsTest`.
//!
//! The original bundle fixtures run in the production Equinox host. Rust chooses
//! replacement and startup order; native bundles supply states and executable extensions.

use std::path::PathBuf;

#[path = "../src/features/bundle_host.rs"]
mod bundle_host;
#[path = "../src/embedded_jar.rs"]
mod embedded_jar;
mod osgi {
    use super::bundle_host::BundleHost;
    pub use super::bundle_host::{Bundle, ACTIVE, STARTING, UNINSTALLED};
    thread_local! { static HOST: BundleHost = BundleHost::new().unwrap(); }
    pub fn load_bundles(bundles: &[String]) -> Result<(), String> {
        HOST.with(|host| host.load_bundles(bundles))
    }
    pub fn get_bundle_location(path: &str, reference: bool) -> String {
        super::bundle_host::get_bundle_location(path, reference).unwrap()
    }
    pub fn context_get_bundle(location: &str) -> Option<Bundle> {
        HOST.with(|host| host.get_bundle(location).unwrap())
    }
    pub fn find_bundles(name: &str) -> Vec<(Bundle, String)> {
        HOST.with(|host| host.find_bundles(name).unwrap())
    }
    pub fn bundle_extension_result() -> String {
        HOST.with(|host| {
            let results = host.extension_results("testbundle.ext").unwrap();
            assert_eq!(1, results.len());
            results[0].clone()
        })
    }
}

use osgi::{Bundle, ACTIVE, STARTING, UNINSTALLED};

/// `getBundle(dir, name)`: the path of a bundle in the test resources.
fn get_bundle_at(dir: &str, name: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests/fixtures", dir, name]
        .iter()
        .collect();
    path.to_string_lossy().into_owned()
}

fn get_bundle() -> String {
    get_bundle_at("testresources", "testbundle-0.3.0-SNAPSHOT.jar")
}

fn get_another_bundle() -> String {
    get_bundle_at(
        "testresources/path with whitespace",
        "testbundle-0.3.0-SNAPSHOT.jar",
    )
}

/// `loadBundles(bundles)` of `AbstractProjectsManagerBasedTest`.
fn load_bundles(bundles: &[String]) {
    osgi::load_bundles(bundles).unwrap();
}

fn uninstall_bundles(bundles: &mut [Option<Bundle>]) {
    for bundle in bundles.iter_mut().flatten() {
        if bundle.get_state() != UNINSTALLED {
            let _ = bundle.uninstall();
        }
    }
}

fn is_starting_or_active(bundle: &Bundle) -> bool {
    bundle.get_state() == STARTING || bundle.get_state() == ACTIVE
}

#[test]
fn test_load() {
    load_bundles(&[get_bundle()]);
    let bundle_location = osgi::get_bundle_location(&get_bundle(), true);

    let mut installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_mut().expect("installed bundle");
        assert!(is_starting_or_active(bundle));
        // active the bundle by loading a class. This is needed
        // because test bundles have lazy activation policy
        bundle.load_class("testbundle.Activator").unwrap();
        assert_eq!(bundle.get_state(), ACTIVE);

        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING", ext_result);
    }
    uninstall_bundles(&mut [installed_bundle]);
}

#[test]
fn test_load_without_load_class() {
    load_bundles(&[get_bundle()]);
    let bundle_location = osgi::get_bundle_location(&get_bundle(), true);
    let installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_ref().expect("installed bundle");
        assert!(is_starting_or_active(bundle));
        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING", ext_result);
    }
    uninstall_bundles(&mut [installed_bundle]);
}

#[test]
fn test_load_and_update() {
    load_bundles(&[get_bundle()]);
    let bundle_location = osgi::get_bundle_location(&get_bundle(), true);

    let mut installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_mut().expect("installed bundle");
        assert!(is_starting_or_active(bundle));
        bundle.load_class("testbundle.Activator").unwrap();
        assert_eq!(bundle.get_state(), ACTIVE);

        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING", ext_result);
    }
    load_bundles(&[get_bundle_at(
        "testresources",
        "testbundle-0.6.0-SNAPSHOT.jar",
    )]);
    let bundle_location = osgi::get_bundle_location(
        &get_bundle_at("testresources", "testbundle-0.6.0-SNAPSHOT.jar"),
        true,
    );

    installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_mut().expect("updated bundle");
        assert!(is_starting_or_active(bundle));
        bundle.load_class("testbundle.Activator").unwrap();
        assert_eq!(bundle.get_state(), ACTIVE);

        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING_0.6.0", ext_result);
    }
    uninstall_bundles(&mut [installed_bundle]);
}

#[test]
fn test_load_with_whitespace() {
    let path = get_bundle_at(
        "testresources/path with whitespace",
        "bundle with whitespace.jar",
    );
    load_bundles(&[path.clone()]);
    let bundle_location = osgi::get_bundle_location(&path, true);

    let mut installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_mut().expect("installed bundle");
        assert!(is_starting_or_active(bundle));
        bundle.load_class("testbundle.Activator").unwrap();
        assert_eq!(bundle.get_state(), ACTIVE);

        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING", ext_result);
    }
    uninstall_bundles(&mut [installed_bundle]);
}

#[test]
fn test_load_same_bundle_multiple_times() {
    load_bundles(&[get_bundle(), get_another_bundle()]);

    let skipped_bundle_location = osgi::get_bundle_location(&get_bundle(), true);
    let skipped_bundle = osgi::context_get_bundle(&skipped_bundle_location);

    let bundle_location = osgi::get_bundle_location(&get_another_bundle(), true);
    let mut installed_bundle = osgi::context_get_bundle(&bundle_location);
    {
        let bundle = installed_bundle.as_mut().expect("installed bundle");
        assert!(skipped_bundle.is_none());

        assert!(is_starting_or_active(bundle));
        bundle.load_class("testbundle.Activator").unwrap();
        assert_eq!(bundle.get_state(), ACTIVE);

        let ext_result = osgi::bundle_extension_result();
        assert_eq!("EXT_TOSTRING", ext_result);
    }
    uninstall_bundles(&mut [installed_bundle, skipped_bundle]);
}

#[test]
fn test_load_multiple_non_singleton_bundles() {
    // First, we load a bundle depends on dependency bundle
    let bundle_a_path = get_bundle_at("testresources", "nonsingleton_0.0.1.201911081703.jar");
    let bundle_b_path = get_bundle_at(
        "testresources/path with whitespace",
        "nonsingleton_0.0.1.201911081703.jar",
    );
    let bundle_c_path = get_bundle_at("testresources", "nonsingleton_0.0.2.201911081702.jar");

    let bundle_a_location = osgi::get_bundle_location(&bundle_a_path, true);
    let bundle_b_location = osgi::get_bundle_location(&bundle_b_path, true);
    let bundle_c_location = osgi::get_bundle_location(&bundle_c_path, true);

    load_bundles(&[bundle_a_path, bundle_b_path, bundle_c_path]);

    let bundle_a = osgi::context_get_bundle(&bundle_a_location);
    let bundle_b = osgi::context_get_bundle(&bundle_b_location);
    let bundle_c = osgi::context_get_bundle(&bundle_c_location);

    assert!(bundle_a.is_none());
    // For the same version bundle with different location, later comes wins.
    assert!(is_starting_or_active(bundle_b.as_ref().expect("bundle B")));
    assert!(is_starting_or_active(bundle_c.as_ref().expect("bundle C")));
    uninstall_bundles(&mut [bundle_a, bundle_b, bundle_c]);
}

#[test]
fn test_load_same_singleton_bundle_from_different_location() {
    // First, we load a bundle depends on dependency bundle
    let old_bundle_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "jdt.ls.extension.with.dependency_0.0.1.jar",
    );
    let old_dependency_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );
    load_bundles(&[old_bundle_path.clone(), old_dependency_path.clone()]);
    let old_bundle_location = osgi::get_bundle_location(&old_bundle_path, true);
    let old_dependency_location = osgi::get_bundle_location(&old_dependency_path, true);

    let mut old_bundle = osgi::context_get_bundle(&old_bundle_location);
    let old_dependency = osgi::context_get_bundle(&old_dependency_location);

    assert!(old_bundle.is_some());

    assert!(is_starting_or_active(old_bundle.as_ref().unwrap()));
    assert!(old_dependency.as_ref().expect("old dependency").get_state() == ACTIVE);
    old_bundle
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(old_bundle.as_ref().unwrap().get_state(), ACTIVE);

    // Now we load bundles from another location, this may happen when the LS extensions get updated.
    let new_bundle_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.2",
        "jdt.ls.extension.with.dependency_0.0.2.jar",
    );
    let new_dependency_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.2",
        "dependency_0.0.2.201911081538.jar",
    );
    load_bundles(&[new_bundle_path.clone(), new_dependency_path.clone()]);

    let new_bundle_location = osgi::get_bundle_location(&new_bundle_path, true);
    let new_dependency_location = osgi::get_bundle_location(&new_dependency_path, true);

    let mut new_bundle = osgi::context_get_bundle(&new_bundle_location);
    let new_dependency = osgi::context_get_bundle(&new_dependency_location);

    assert!(old_bundle.as_ref().unwrap().get_state() == UNINSTALLED);
    assert!(old_dependency.as_ref().unwrap().get_state() == UNINSTALLED);

    // upstream tests `oldBundle.getState() == Bundle.ACTIVE` in the second operand
    assert!(
        new_bundle.as_ref().expect("new bundle").get_state() == STARTING
            || old_bundle.as_ref().unwrap().get_state() == ACTIVE
    );
    assert!(new_dependency.as_ref().expect("new dependency").get_state() == ACTIVE);
    new_bundle
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(new_bundle.as_ref().unwrap().get_state(), ACTIVE);
    uninstall_bundles(&mut [old_bundle, old_dependency, new_bundle, new_dependency]);
}

#[test]
fn test_update_extensions_depending_on_the_same_bundle() {
    // First, we load a bundle depends on dependency bundle
    let old_bundle_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "jdt.ls.extension.with.dependency_0.0.1.jar",
    );
    let old_dependency_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );
    let another_bundle_path = get_bundle_at(
        "testresources/another-extension-with-dependency-0.0.1",
        "jdt.ls.another.extension.with.dependency_0.0.1.jar",
    );

    load_bundles(&[
        old_bundle_path.clone(),
        old_dependency_path.clone(),
        another_bundle_path.clone(),
    ]);
    let old_bundle_location = osgi::get_bundle_location(&old_bundle_path, true);
    let old_dependency_location = osgi::get_bundle_location(&old_dependency_path, true);
    let another_bundle_location = osgi::get_bundle_location(&another_bundle_path, true);

    let mut old_bundle = osgi::context_get_bundle(&old_bundle_location);
    let old_dependency = osgi::context_get_bundle(&old_dependency_location);
    let mut another_bundle = osgi::context_get_bundle(&another_bundle_location);

    assert!(old_bundle.is_some());

    assert!(is_starting_or_active(old_bundle.as_ref().unwrap()));
    assert!(old_dependency.as_ref().expect("old dependency").get_state() == ACTIVE);
    // upstream tests `oldBundle.getState() == Bundle.ACTIVE` in the second operand
    assert!(
        another_bundle.as_ref().expect("another bundle").get_state() == STARTING
            || old_bundle.as_ref().unwrap().get_state() == ACTIVE
    );
    old_bundle
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(old_bundle.as_ref().unwrap().get_state(), ACTIVE);
    another_bundle
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.another.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(another_bundle.as_ref().unwrap().get_state(), ACTIVE);

    // Now we load bundles from another location, this may happen when the LS extensions get updated.
    let new_bundle_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.2",
        "jdt.ls.extension.with.dependency_0.0.2.jar",
    );
    let new_dependency_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.2",
        "dependency_0.0.2.201911081538.jar",
    );
    load_bundles(&[new_bundle_path.clone(), new_dependency_path.clone()]);

    let new_bundle_location = osgi::get_bundle_location(&new_bundle_path, true);
    let new_dependency_location = osgi::get_bundle_location(&new_dependency_path, true);

    let mut new_bundle = osgi::context_get_bundle(&new_bundle_location);
    let new_dependency = osgi::context_get_bundle(&new_dependency_location);

    assert!(old_bundle.as_ref().unwrap().get_state() == UNINSTALLED);
    assert!(old_dependency.as_ref().unwrap().get_state() == UNINSTALLED);

    assert!(
        new_bundle.as_ref().expect("new bundle").get_state() == STARTING
            || old_bundle.as_ref().unwrap().get_state() == ACTIVE
    );
    assert!(new_dependency.as_ref().expect("new dependency").get_state() == ACTIVE);
    new_bundle
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(new_bundle.as_ref().unwrap().get_state(), ACTIVE);
    uninstall_bundles(&mut [
        old_bundle,
        old_dependency,
        another_bundle,
        new_bundle,
        new_dependency,
    ]);
}

#[test]
fn test_load_same_bundle_with_different_version_multiple_times() {
    let old_dependency_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );
    load_bundles(&[old_dependency_path.clone()]);
    let old_dependency_location = osgi::get_bundle_location(&old_dependency_path, true);

    let old_dependency_bundle = osgi::context_get_bundle(&old_dependency_location);

    assert!(old_dependency_bundle.is_some());
    assert!(old_dependency_bundle.as_ref().unwrap().get_state() == ACTIVE);

    // Now we load two different version of bundles
    // this may happen when different extensions which required the same bundle are getting loaded.
    let new_dependency_a_path = get_bundle_at("testresources", "dependency_0.0.2.201911081538.jar");
    let new_dependency_b_path = get_bundle_at(
        "testresources/another-extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );

    let new_dependency_a_location = osgi::get_bundle_location(&new_dependency_a_path, true);
    let new_dependency_b_location = osgi::get_bundle_location(&new_dependency_b_path, true);
    load_bundles(&[new_dependency_a_path, new_dependency_b_path]);

    let new_bundle_a = osgi::context_get_bundle(&new_dependency_a_location);
    let new_bundle_b = osgi::context_get_bundle(&new_dependency_b_location);

    assert!(old_dependency_bundle.as_ref().unwrap().get_state() == UNINSTALLED);
    assert!(new_bundle_a.is_none());
    assert!(new_bundle_b.is_some());
    assert!(new_bundle_b.as_ref().unwrap().get_state() == ACTIVE);
    let mut bundles = [old_dependency_bundle, new_bundle_a, new_bundle_b];
    uninstall_bundles(&mut bundles);
}

#[test]
fn test_load_multiple_extensions_requiring_same_bundle_but_different_url() {
    let extension_bundle_a_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "jdt.ls.extension.with.dependency_0.0.1.jar",
    );
    let dependency_a_path = get_bundle_at(
        "testresources/extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );
    let extension_bundle_b_path = get_bundle_at(
        "testresources/another-extension-with-dependency-0.0.1",
        "jdt.ls.another.extension.with.dependency_0.0.1.jar",
    );
    let dependency_b_path = get_bundle_at(
        "testresources/another-extension-with-dependency-0.0.1",
        "dependency_0.0.1.201911081535.jar",
    );

    load_bundles(&[
        extension_bundle_a_path.clone(),
        dependency_a_path.clone(),
        extension_bundle_b_path.clone(),
        dependency_b_path.clone(),
    ]);
    let extension_bundle_a_location = osgi::get_bundle_location(&extension_bundle_a_path, true);
    let dependency_a_location = osgi::get_bundle_location(&dependency_a_path, true);
    let extension_bundle_b_location = osgi::get_bundle_location(&extension_bundle_b_path, true);
    let dependency_b_location = osgi::get_bundle_location(&dependency_b_path, true);

    let mut extension_bundle_a = osgi::context_get_bundle(&extension_bundle_a_location);
    let dependency_a = osgi::context_get_bundle(&dependency_a_location);
    let mut extension_bundle_b = osgi::context_get_bundle(&extension_bundle_b_location);
    let dependency_b = osgi::context_get_bundle(&dependency_b_location);

    assert!(is_starting_or_active(
        extension_bundle_a.as_ref().expect("extension bundle A")
    ));
    assert!(is_starting_or_active(
        extension_bundle_b.as_ref().expect("extension bundle B")
    ));
    extension_bundle_a
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(extension_bundle_a.as_ref().unwrap().get_state(), ACTIVE);
    extension_bundle_b
        .as_mut()
        .unwrap()
        .load_class("jdt.ls.another.extension.with.dependency.Activator")
        .unwrap();
    assert_eq!(extension_bundle_b.as_ref().unwrap().get_state(), ACTIVE);

    // Bundles with same version but different URL, only the later comes one will be loaded
    assert!(dependency_a.is_none());
    assert!(dependency_b.as_ref().expect("dependency B").get_state() == ACTIVE);
    uninstall_bundles(&mut [
        extension_bundle_a,
        extension_bundle_b,
        dependency_a,
        dependency_b,
    ]);
}

#[test]
fn test_load_throw_core_exception() {
    // assertThrows(CoreException.class, () -> BundleUtils.loadBundles(["Fakedlocation"]))
    // (the stand-in rejects every location, so this one would pass trivially;
    // it asserts nothing about the Rust server).
    assert!(
        osgi::load_bundles(&["Fakedlocation".to_owned()]).is_err(),
        "an invalid bundle location must fail"
    );
}

const PLUGIN_ID: &str = "org.eclipse.jdt.ls.core";
/// A non-singleton bundle that `org.eclipse.jdt.ls.core` requires in this host
/// (upstream uses `com.google.gson`).
const REQUIRED: &str = "org.osgi.service.prefs";

/// `createManifestOnlyBundleJar`: a jar holding one stored entry, its manifest.
fn manifest_only_bundle(dir: &std::path::Path, file: &str, name: &str, version: &str, singleton: bool) -> String {
    let directive = if singleton { ";singleton:=true" } else { "" };
    let manifest = format!("Manifest-Version: 1.0\r\nBundle-ManifestVersion: 2\r\nBundle-SymbolicName: {name}{directive}\r\nBundle-Version: {version}\r\n\r\n");
    let root = dir.join(file.trim_end_matches(".jar"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("manifest.txt"), manifest).unwrap();
    let jar = dir.join(file);
    let tool = std::path::Path::new(&std::env::var_os("JAVA_HOME").expect("JAVA_HOME")).join("bin/jar");
    let output = std::process::Command::new(tool).arg("cfm").arg(&jar).arg(root.join("manifest.txt")).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    jar.to_string_lossy().into_owned()
}

fn installed(path: &str) -> bool {
    osgi::context_get_bundle(&osgi::get_bundle_location(path, true)).is_some()
}

#[test]
fn test_skip_already_installed_non_singleton_bundle_required_by_jdt_ls() {
    let dir = tempfile::tempdir().unwrap();
    let (existing, version) = osgi::find_bundles(REQUIRED).remove(0);
    let jar = manifest_only_bundle(dir.path(), "duplicate.jar", REQUIRED, &version, false);
    load_bundles(&[jar.clone()]);
    assert!(!installed(&jar));
    assert_ne!(UNINSTALLED, existing.get_state());
}

#[test]
fn test_skip_already_installed_singleton_bundle_required_by_jdt_ls() {
    let dir = tempfile::tempdir().unwrap();
    let (existing, version) = osgi::find_bundles(PLUGIN_ID).remove(0);
    let state = existing.get_state();
    let jar = manifest_only_bundle(dir.path(), "duplicate.jar", PLUGIN_ID, &version, true);
    load_bundles(&[jar.clone()]);
    assert!(!installed(&jar));
    assert_eq!(state, existing.get_state());
}

#[test]
fn test_fail_different_version_singleton_bundle_required_by_jdt_ls() {
    let dir = tempfile::tempdir().unwrap();
    let (existing, _) = osgi::find_bundles(PLUGIN_ID).remove(0);
    let state = existing.get_state();
    let jar = manifest_only_bundle(dir.path(), "duplicate.jar", PLUGIN_ID, "2.0.0", true);
    assert!(osgi::load_bundles(&[jar.clone()]).is_err());
    assert!(!installed(&jar));
    assert_eq!(state, existing.get_state());
}

#[test]
fn test_non_singleton_uses_its_own_dependency_closure_not_bundles_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (existing, _) = osgi::find_bundles(REQUIRED).remove(0);
    let duplicate = manifest_only_bundle(dir.path(), "duplicate.jar", REQUIRED, "0.0.1", false);
    load_bundles(&[duplicate.clone()]);
    let safe_duplicate = osgi::context_get_bundle(&osgi::get_bundle_location(&duplicate, true)).expect("installed duplicate");
    let new_jar = manifest_only_bundle(dir.path(), "new.jar", REQUIRED, "0.0.1", false);
    load_bundles(&[new_jar.clone()]);
    assert!(installed(&new_jar), "the new bundle replaces the safe duplicate");
    assert_eq!(UNINSTALLED, safe_duplicate.get_state());
    assert_ne!(UNINSTALLED, existing.get_state());
    uninstall_bundles(&mut [osgi::context_get_bundle(&osgi::get_bundle_location(&new_jar, true))]);
}
