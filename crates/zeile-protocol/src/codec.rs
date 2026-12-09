//! Explicit, strict conversion between Rust ABI types and Morrow [`HostValue`]s.
//!
//! Every record and enum declared in `editor.mr` crosses the VM boundary with a
//! module-qualified type name (`editor.Action`) and positional fields in declaration order.
//! Decoding checks the type name, the field count, and every field type, and reports the
//! failing location as a path such as `PluginView.lines[3].spans[0].start`.

use std::collections::BTreeMap;
use std::fmt;

use morrow::{HostValue, MapKey};

/// A `HostValue` did not match the shape the ABI expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// Location of the mismatch, for example `PluginView.lines[3].text`.
    pub path: String,
    /// What was expected and what arrived.
    pub message: String,
}

impl DecodeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            path: String::new(),
            message: message.into(),
        }
    }

    /// Prefix the error location with a field name (`name`) or an index segment (`[3]`).
    #[must_use]
    pub fn within(mut self, segment: &str) -> Self {
        self.path = if self.path.is_empty() {
            segment.to_owned()
        } else if self.path.starts_with('[') {
            format!("{segment}{}", self.path)
        } else {
            format!("{segment}.{}", self.path)
        };
        self
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for DecodeError {}

/// Two-way conversion between a Rust ABI type and its Morrow `HostValue` form.
pub trait HostCodec: Sized {
    /// Encode as the exact `HostValue` the Morrow VM expects for this type.
    fn to_host_value(&self) -> HostValue;

    /// Decode strictly; any mismatch in type name, arity, or field type is an error.
    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError>;
}

/// Encode `value` for the VM.
pub fn to_host_value<T: HostCodec>(value: &T) -> HostValue {
    value.to_host_value()
}

/// Decode `value` returned by the VM.
pub fn from_host_value<T: HostCodec>(value: &HostValue) -> Result<T, DecodeError> {
    T::from_host_value(value)
}

pub(crate) fn kind_of(value: &HostValue) -> String {
    match value {
        HostValue::Unit => "Unit".to_owned(),
        HostValue::Bool(_) => "Bool".to_owned(),
        HostValue::Int(_) => "Int".to_owned(),
        HostValue::Float(_) => "Float".to_owned(),
        HostValue::String(_) => "String".to_owned(),
        HostValue::List(_) => "List".to_owned(),
        HostValue::Map(_) => "Map".to_owned(),
        HostValue::Record { type_name, .. } => format!("record `{type_name}`"),
        HostValue::Variant {
            type_name,
            variant_name,
            ..
        } => format!("variant `{type_name}::{variant_name}`"),
    }
}

fn mismatch(expected: &str, found: &HostValue) -> DecodeError {
    DecodeError::new(format!("expected {expected}, found {}", kind_of(found)))
}

/// Check a record's type name and field count and return its positional fields.
pub(crate) fn expect_record<'a>(
    value: &'a HostValue,
    type_name: &str,
    field_names: &[&str],
) -> Result<&'a [HostValue], DecodeError> {
    match value {
        HostValue::Record {
            type_name: found,
            fields,
        } if found == type_name => {
            if fields.len() == field_names.len() {
                Ok(fields)
            } else {
                Err(DecodeError::new(format!(
                    "record `{type_name}` expects {} fields, found {}",
                    field_names.len(),
                    fields.len()
                )))
            }
        }
        other => Err(mismatch(&format!("record `{type_name}`"), other)),
    }
}

/// Decode positional field `idx`, naming it in any error path.
pub(crate) fn field<T: HostCodec>(
    fields: &[HostValue],
    names: &[&str],
    idx: usize,
) -> Result<T, DecodeError> {
    let name = names[idx];
    T::from_host_value(&fields[idx]).map_err(|e| e.within(name))
}

/// Check an enum value's type name and return `(variant, payload)`.
pub(crate) fn expect_variant<'a>(
    value: &'a HostValue,
    type_name: &str,
) -> Result<(&'a str, &'a [HostValue]), DecodeError> {
    match value {
        HostValue::Variant {
            type_name: found,
            variant_name,
            fields,
        } if found == type_name => Ok((variant_name.as_str(), fields.as_slice())),
        other => Err(mismatch(&format!("enum `{type_name}`"), other)),
    }
}

/// Check a variant payload's arity.
pub(crate) fn expect_payload<'a>(
    type_name: &str,
    variant: &str,
    payload: &'a [HostValue],
    arity: usize,
) -> Result<&'a [HostValue], DecodeError> {
    if payload.len() == arity {
        Ok(payload)
    } else {
        Err(DecodeError::new(format!(
            "`{type_name}::{variant}` expects {arity} payload fields, found {}",
            payload.len()
        )))
    }
}

pub(crate) fn record(type_name: &str, fields: Vec<HostValue>) -> HostValue {
    HostValue::Record {
        type_name: type_name.to_owned(),
        fields,
    }
}

pub(crate) fn variant(type_name: &str, variant_name: &str, fields: Vec<HostValue>) -> HostValue {
    HostValue::Variant {
        type_name: type_name.to_owned(),
        variant_name: variant_name.to_owned(),
        fields,
    }
}

/// Encode a count or offset as a Morrow `Int`, saturating at `i64::MAX`.
pub(crate) fn int_from_usize(n: usize) -> HostValue {
    HostValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

impl HostCodec for String {
    fn to_host_value(&self) -> HostValue {
        HostValue::String(self.clone())
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        match value {
            HostValue::String(s) => Ok(s.clone()),
            other => Err(mismatch("String", other)),
        }
    }
}

impl HostCodec for bool {
    fn to_host_value(&self) -> HostValue {
        HostValue::Bool(*self)
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        match value {
            HostValue::Bool(b) => Ok(*b),
            other => Err(mismatch("Bool", other)),
        }
    }
}

impl HostCodec for i64 {
    fn to_host_value(&self) -> HostValue {
        HostValue::Int(*self)
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        match value {
            HostValue::Int(n) => Ok(*n),
            other => Err(mismatch("Int", other)),
        }
    }
}

/// Morrow `Int` restricted to non-negative values (offsets, indices, depths).
impl HostCodec for usize {
    fn to_host_value(&self) -> HostValue {
        int_from_usize(*self)
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        let n = i64::from_host_value(value)?;
        Self::try_from(n)
            .map_err(|_| DecodeError::new(format!("expected a non-negative Int, found {n}")))
    }
}

/// Morrow `Int` restricted to `0..=u32::MAX` (config sizes and percentages).
impl HostCodec for u32 {
    fn to_host_value(&self) -> HostValue {
        HostValue::Int(i64::from(*self))
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        let n = i64::from_host_value(value)?;
        Self::try_from(n)
            .map_err(|_| DecodeError::new(format!("expected an Int in 0..=4294967295, found {n}")))
    }
}

impl<T: HostCodec> HostCodec for Vec<T> {
    fn to_host_value(&self) -> HostValue {
        HostValue::List(self.iter().map(HostCodec::to_host_value).collect())
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        match value {
            HostValue::List(items) => items
                .iter()
                .enumerate()
                .map(|(i, item)| T::from_host_value(item).map_err(|e| e.within(&format!("[{i}]"))))
                .collect(),
            other => Err(mismatch("List", other)),
        }
    }
}

impl<T: HostCodec> HostCodec for Option<T> {
    fn to_host_value(&self) -> HostValue {
        match self {
            Some(v) => variant("Option", "Some", vec![v.to_host_value()]),
            None => variant("Option", "None", Vec::new()),
        }
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        let (name, payload) = expect_variant(value, "Option")?;
        match name {
            "None" => {
                expect_payload("Option", name, payload, 0)?;
                Ok(None)
            }
            "Some" => {
                let payload = expect_payload("Option", name, payload, 1)?;
                T::from_host_value(&payload[0])
                    .map(Some)
                    .map_err(|e| e.within("Some"))
            }
            other => Err(DecodeError::new(format!(
                "unknown variant `Option::{other}`"
            ))),
        }
    }
}

/// `Map<String, T>`: `BTreeMap` iterates in byte order, which matches Morrow's sorted keys.
impl<T: HostCodec> HostCodec for BTreeMap<String, T> {
    fn to_host_value(&self) -> HostValue {
        HostValue::Map(
            self.iter()
                .map(|(k, v)| (MapKey::String(k.clone()), v.to_host_value()))
                .collect(),
        )
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        match value {
            HostValue::Map(entries) => {
                let mut out = Self::new();
                for (key, item) in entries {
                    let MapKey::String(key) = key else {
                        return Err(DecodeError::new(
                            "expected Map<String, _>, found an Int key",
                        ));
                    };
                    let decoded =
                        T::from_host_value(item).map_err(|e| e.within(&format!("[{key:?}]")))?;
                    out.insert(key.clone(), decoded);
                }
                Ok(out)
            }
            other => Err(mismatch("Map", other)),
        }
    }
}
