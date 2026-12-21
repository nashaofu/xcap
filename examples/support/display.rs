use std::fmt::Display;
use xcap::XCapResult;

pub fn show<T: Display>(value: XCapResult<T>) -> String {
    match value {
        Ok(value) => value.to_string(),
        Err(error) => format!("unavailable ({error})"),
    }
}
