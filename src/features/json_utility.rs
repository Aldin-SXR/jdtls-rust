//! `JSONUtility.toModel`: decode a JSON value or JSON-encoded string with a
//! runtime-selected model decoder. A missing decoder is a missing target class.
use serde_json::Value;

pub type ModelDecoder<T> = fn(Value) -> Result<T, serde_json::Error>;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("Class can not be null")]
    NullTarget,
    #[error(transparent)]
    InvalidJson(#[from] serde_json::Error),
}

pub fn to_model<T>(
    object: &Value,
    target: Option<ModelDecoder<T>>,
) -> Result<Option<T>, ModelError> {
    // Upstream checks the object before the target class.
    if object.is_null() {
        return Ok(None);
    }
    let decode = target.ok_or(ModelError::NullTarget)?;
    let value = match object {
        Value::String(json) => serde_json::from_str(json)?,
        value => value.clone(),
    };
    Ok(Some(decode(value)?))
}
