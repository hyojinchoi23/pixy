#![forbid(unsafe_code)]

use pixy_schema::{Value, annotations};

pub fn new_annotations() -> Result<serde_json::Value, String> {
    serde_json::to_value(annotations::new_annotations()).map_err(|err| err.to_string())
}

pub fn annotating_true() -> Result<bool, String> {
    Ok(annotations::ANNOTATING_TRUE.test(&Value::Undefined, &mut annotations::new_annotations()))
}

pub fn annotating_false() -> Result<bool, String> {
    Ok(annotations::ANNOTATING_FALSE.test(&Value::Undefined, &mut annotations::new_annotations()))
}
