//! Conversions between JSON and Rune values.

use rune::Value;
use serde_json::Value as Json;

/// `null` becomes `None` and everything else a plain value, so scripts can write
/// `match x { None => .., v => .. }`.
pub fn json_to_rune(v: Json) -> Result<Value, String> {
    convert(v).map_err(|e| format!("value conversion failed: {e}"))
}

fn convert(v: Json) -> Result<Value, rune::support::Error> {
    Ok(match v {
        Json::Null => rune::to_value(Option::<Value>::None)?,
        Json::Bool(b) => rune::to_value(b)?,
        Json::Number(n) => match n.as_i64() {
            Some(i) => rune::to_value(i)?,
            None => rune::to_value(n.as_f64().unwrap_or(0.0))?,
        },
        Json::String(s) => rune::to_value(s)?,
        Json::Array(a) => {
            let items = a.into_iter().map(convert).collect::<Result<Vec<_>, _>>()?;
            rune::to_value(items)?
        }
        Json::Object(o) => {
            let mut object = rune::runtime::Object::new();
            for (k, x) in o {
                object.insert(rune::alloc::String::try_from(k.as_str())?, convert(x)?)?;
            }
            rune::to_value(object)?
        }
    })
}

pub fn rune_to_json(v: &Value) -> Result<Json, String> {
    serde_json::to_value(v).map_err(|e| {
        format!(
            "a value that is not plain data ({e}); use objects, vectors, strings, numbers, \
             booleans and options"
        )
    })
}

/// `Ok(x)` becomes `x`, `Err(e)` an error text; other values stay as they are.
pub fn unwrap_result(v: Value) -> Result<Value, String> {
    match rune::from_value::<Result<Value, Value>>(v.clone()) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(display(&e)),
        Err(_) => Ok(v),
    }
}

/// Strings as they are, everything else as JSON.
pub fn display(v: &Value) -> String {
    if let Ok(s) = rune::from_value::<String>(v.clone()) {
        return s;
    }
    match serde_json::to_value(v) {
        Ok(j) => j.to_string(),
        Err(_) => format!("{v:?}"),
    }
}
