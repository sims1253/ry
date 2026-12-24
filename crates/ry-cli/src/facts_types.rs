//! Structured views of checker types. This module does not infer new facts.

use ry_core::RType;
use ry_core::types::{Length, Mode};
use serde_json::{Value, json};

pub(crate) fn export_type(ty: &RType) -> Value {
    let mode = match ty.mode {
        Mode::Logical => "logical",
        Mode::Integer => "integer",
        Mode::Double => "double",
        Mode::Complex => "complex",
        Mode::Character => "character",
        Mode::Raw => "raw",
        Mode::List => "list",
        Mode::Null => "null",
        Mode::Function => "function",
        Mode::Environment => "environment",
        Mode::Language => "language",
        Mode::Opaque => "opaque",
        Mode::Union => "union",
    };
    let length = match ty.length {
        Length::Zero => json!({"kind": "known", "value": 0}),
        Length::One => json!({"kind": "known", "value": 1}),
        Length::Known(value) => json!({"kind": "known", "value": value}),
        Length::Unknown => json!({"kind": "unknown"}),
        Length::Nonempty => json!({"kind": "nonempty"}),
        Length::AtLeast(value) => json!({"kind": "at_least", "value": value}),
    };
    let class_names: Vec<_> = ty
        .class
        .names
        .iter()
        .take(usize::from(ty.class.len))
        .map(|name| name.as_deref())
        .collect();
    let class = json!({
        "kind": if ty.class.export_known() { "known" } else { "unknown" },
        "names": class_names,
        // The checker stores only the first four classes. At capacity it
        // cannot tell us whether the original class vector was longer.
        "capacity": 4,
        "may_be_truncated": ty.class.len >= 4,
    });
    let columns = match &ty.columns {
        None => json!({"kind": "unknown"}),
        Some(schema) => json!({
            "kind": if schema.complete { "complete" } else { "partial" },
            "entries": schema.columns.iter().map(|(name, ty)| {
                json!({"key": name, "type": export_type(ty)})
            }).collect::<Vec<_>>(),
            "locally_constructed": schema.locally_constructed,
        }),
    };
    let members = match &ty.members {
        Some(members) => {
            let mut types: Vec<_> = members.iter().map(export_type).collect();
            // Union order has no meaning. Sort the entire structured value,
            // including nested members, instead of its abbreviated Display.
            types.sort_by_cached_key(Value::to_string);
            json!({"kind": "known", "types": types})
        }
        None if ty.mode == Mode::Union => json!({"kind": "unknown"}),
        None => json!({"kind": "not_applicable"}),
    };
    let function = match &ty.fn_sig {
        Some(signature) => json!({
            "kind": "partial",
            "params": signature.params.iter().map(export_type).collect::<Vec<_>>(),
            "parameters_complete": false,
            "return_type": export_type(&signature.return_type),
        }),
        None if ty.mode.may_be_function() => {
            json!({"kind": "unknown"})
        }
        None => json!({"kind": "not_applicable"}),
    };
    json!({
        "kind": "r_type",
        "mode": mode,
        "length": length,
        "class": class,
        "columns": columns,
        "members": members,
        "function": function,
    })
}
