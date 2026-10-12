//! Port of `org.eclipse.jdt.ls.core.internal.StatusFactoryTest`.
//! Exercises the production error-status constructors used by bridge startup.

#[path = "../src/features/status_factory.rs"]
mod status_factory;

#[test]
fn test_new_error_status_string() {
    let error = status_factory::new_error_status("foo");
    assert_eq!("foo", error.message);
    assert_eq!(status_factory::ERROR, error.severity);
    assert_eq!(status_factory::PLUGIN_ID, error.plugin);
}

#[test]
fn test_new_error_status_string_throwable() {
    let e = "java.lang.Exception";
    let error = status_factory::new_error_status_with("foo", e);
    assert_eq!("foo", error.message);
    assert_eq!(Some(e.to_owned()), error.exception);
}
