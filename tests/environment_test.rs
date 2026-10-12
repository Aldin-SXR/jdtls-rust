//! Port of `org.eclipse.jdt.ls.core.internal.EnvironmentTest`.
//! Reads the production environment helper and the actual JVM property data.

#[path = "../src/embedded_jar.rs"]
mod embedded_jar;
#[path = "../src/features/environment.rs"]
mod environment;

#[test]
fn test_environment_vars() {
    assert_eq!(None, environment::get_environment(None));
}

#[test]
fn test_property() {
    assert_eq!(None, environment::get_property(None));
    assert_eq!(None, environment::get_property(Some("madeup.property")));
    assert!(environment::get_property(Some("os.name")).is_some());
}

#[test]
fn test_all() {
    assert_eq!(None, environment::get(None));
    assert_eq!(None, environment::get(Some("madeup.property")));
    assert!(environment::get(Some("os.name")).is_some());
    assert_eq!("defaultValue", environment::get_or("madeup.property", "defaultValue"));
}
