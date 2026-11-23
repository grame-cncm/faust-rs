//! What a serialized factory carries besides its code (phase L4).
//!
//! A factory read back from bitcode, IR or machine code has no FIR. Every
//! module therefore holds, in an exported constant global, a JSON
//! [`Manifest`]: the class name, the arities, the precision, the target, the
//! `dsp` struct's fields, the compiled lifecycle functions, and the widgets
//! and metadata the C API replays (the runtime descriptor). The C API adds a
//! second global, [`ApiManifest`], when it writes a factory: what its getters
//! return (name, source, options, JSON, metadata); the SHA key of a factory
//! read back is the SHA-1 of what was read, as in C++. Both are read back by looking their
//! symbols up in the JIT, which works the same for the three formats.
//!
//! This plays the part of the C++ backend's `getJSON<class>` function, which
//! `llvm_dsp_factory_aux::initJITAux` decodes with `JSONUIDecoder`; the JSON
//! alone would not give the struct offsets the native instance needs.

use std::collections::HashMap;

use codegen::backends::runtime_descriptor::{RuntimeDescriptor, RuntimeUiItem};
use fir::FirType;
use serde::{Deserialize, Serialize};

use crate::LlvmError;
use crate::lower::Field;

/// The symbol of the runtime manifest global.
pub(crate) const MANIFEST_SYMBOL: &str = "faust_rs_llvm_manifest_v1";
/// The symbol of the C API manifest global.
pub(crate) const API_SYMBOL: &str = "faust_rs_llvm_api_v1";

/// The runtime description of a compiled module.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub(crate) version: u32,
    pub(crate) class: String,
    pub(crate) num_inputs: usize,
    pub(crate) num_outputs: usize,
    pub(crate) double: bool,
    /// Compiled with the experimental fast-math flags.
    #[serde(default)]
    pub(crate) fast_math: bool,
    /// `<triple>:<cpu>` the module was compiled for.
    pub(crate) target: String,
    pub(crate) size: u64,
    pub(crate) align: u32,
    pub(crate) fields: Vec<FieldEntry>,
    pub(crate) functions: Vec<String>,
    /// The `faust.host.<symbol>` declarations, bound again on reload.
    pub(crate) host_symbols: Vec<String>,
    pub(crate) ui: Vec<UiEntry>,
    pub(crate) meta: Vec<(String, String)>,
    pub(crate) sample_rate_fields: Vec<String>,
}

/// One `dsp` field.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FieldEntry {
    pub(crate) name: String,
    pub(crate) index: u32,
    pub(crate) typ: String,
    pub(crate) offset: u64,
    pub(crate) external: bool,
}

/// What the C API reports for a factory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ApiManifest {
    pub(crate) name: String,
    pub(crate) dsp_code: String,
    pub(crate) compile_options: String,
    pub(crate) json: String,
    pub(crate) meta: Vec<(String, String)>,
}

/// A widget of the runtime descriptor, serializable.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum UiEntry {
    OpenTabBox(String),
    OpenHorizontalBox(String),
    OpenVerticalBox(String),
    CloseBox,
    Button(String, String),
    CheckButton(String, String),
    VerticalSlider(String, String, [f64; 4]),
    HorizontalSlider(String, String, [f64; 4]),
    NumEntry(String, String, [f64; 4]),
    HorizontalBargraph(String, String, [f64; 2]),
    VerticalBargraph(String, String, [f64; 2]),
    Soundfile(String, String, String),
    Declare(Option<String>, String, String),
}

impl UiEntry {
    fn of(item: &RuntimeUiItem) -> Self {
        match item.clone() {
            RuntimeUiItem::OpenTabBox { label } => Self::OpenTabBox(label),
            RuntimeUiItem::OpenHorizontalBox { label } => Self::OpenHorizontalBox(label),
            RuntimeUiItem::OpenVerticalBox { label } => Self::OpenVerticalBox(label),
            RuntimeUiItem::CloseBox => Self::CloseBox,
            RuntimeUiItem::Button { label, zone } => Self::Button(label, zone),
            RuntimeUiItem::CheckButton { label, zone } => Self::CheckButton(label, zone),
            RuntimeUiItem::VerticalSlider {
                label,
                zone,
                init,
                lo,
                hi,
                step,
            } => Self::VerticalSlider(label, zone, [init, lo, hi, step]),
            RuntimeUiItem::HorizontalSlider {
                label,
                zone,
                init,
                lo,
                hi,
                step,
            } => Self::HorizontalSlider(label, zone, [init, lo, hi, step]),
            RuntimeUiItem::NumEntry {
                label,
                zone,
                init,
                lo,
                hi,
                step,
            } => Self::NumEntry(label, zone, [init, lo, hi, step]),
            RuntimeUiItem::HorizontalBargraph {
                label,
                zone,
                lo,
                hi,
            } => Self::HorizontalBargraph(label, zone, [lo, hi]),
            RuntimeUiItem::VerticalBargraph {
                label,
                zone,
                lo,
                hi,
            } => Self::VerticalBargraph(label, zone, [lo, hi]),
            RuntimeUiItem::Soundfile { label, url, zone } => Self::Soundfile(label, url, zone),
            RuntimeUiItem::Declare { zone, key, value } => Self::Declare(zone, key, value),
        }
    }

    fn item(self) -> RuntimeUiItem {
        match self {
            Self::OpenTabBox(label) => RuntimeUiItem::OpenTabBox { label },
            Self::OpenHorizontalBox(label) => RuntimeUiItem::OpenHorizontalBox { label },
            Self::OpenVerticalBox(label) => RuntimeUiItem::OpenVerticalBox { label },
            Self::CloseBox => RuntimeUiItem::CloseBox,
            Self::Button(label, zone) => RuntimeUiItem::Button { label, zone },
            Self::CheckButton(label, zone) => RuntimeUiItem::CheckButton { label, zone },
            Self::VerticalSlider(label, zone, [init, lo, hi, step]) => {
                RuntimeUiItem::VerticalSlider {
                    label,
                    zone,
                    init,
                    lo,
                    hi,
                    step,
                }
            }
            Self::HorizontalSlider(label, zone, [init, lo, hi, step]) => {
                RuntimeUiItem::HorizontalSlider {
                    label,
                    zone,
                    init,
                    lo,
                    hi,
                    step,
                }
            }
            Self::NumEntry(label, zone, [init, lo, hi, step]) => RuntimeUiItem::NumEntry {
                label,
                zone,
                init,
                lo,
                hi,
                step,
            },
            Self::HorizontalBargraph(label, zone, [lo, hi]) => RuntimeUiItem::HorizontalBargraph {
                label,
                zone,
                lo,
                hi,
            },
            Self::VerticalBargraph(label, zone, [lo, hi]) => RuntimeUiItem::VerticalBargraph {
                label,
                zone,
                lo,
                hi,
            },
            Self::Soundfile(label, url, zone) => RuntimeUiItem::Soundfile { label, url, zone },
            Self::Declare(zone, key, value) => RuntimeUiItem::Declare { zone, key, value },
        }
    }
}

/// A field type as a short code: `i32`, `i64`, `f32`, `f64`, `ff`
/// (`FaustFloat`), `bool`, `ptr`, `sound`, or `[<elem>;<len>]`.
fn type_code(typ: &FirType) -> Result<String, LlvmError> {
    Ok(match typ {
        FirType::Int32 => "i32".to_owned(),
        FirType::Int64 => "i64".to_owned(),
        FirType::Float32 => "f32".to_owned(),
        FirType::Float64 => "f64".to_owned(),
        FirType::FaustFloat => "ff".to_owned(),
        FirType::Bool => "bool".to_owned(),
        FirType::Sound => "sound".to_owned(),
        FirType::Ptr(_) | FirType::Obj => "ptr".to_owned(),
        FirType::Array(elem, len) => format!("[{};{len}]", type_code(elem)?),
        other => {
            return Err(LlvmError::Unsupported(format!(
                "a field of type {other:?} cannot be serialized"
            )));
        }
    })
}

fn type_of(code: &str) -> Result<FirType, LlvmError> {
    Ok(match code {
        "i32" => FirType::Int32,
        "i64" => FirType::Int64,
        "f32" => FirType::Float32,
        "f64" => FirType::Float64,
        "ff" => FirType::FaustFloat,
        "bool" => FirType::Bool,
        "sound" => FirType::Sound,
        "ptr" => FirType::Ptr(Box::new(FirType::Obj)),
        array => {
            let inner = array
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|rest| rest.rsplit_once(';'))
                .ok_or_else(|| bad(format!("field type `{code}`")))?;
            let len = inner
                .1
                .parse()
                .map_err(|_| bad(format!("field type `{code}`")))?;
            FirType::Array(Box::new(type_of(inner.0)?), len)
        }
    })
}

fn bad(what: String) -> LlvmError {
    LlvmError::Unsupported(format!("invalid factory manifest: {what}"))
}

impl Manifest {
    /// The manifest of a freshly lowered module.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        class: &str,
        num_inputs: usize,
        num_outputs: usize,
        double: bool,
        target: String,
        size: u64,
        align: u32,
        fields: &[(String, Field)],
        functions: &[String],
        host_symbols: &[(String, usize)],
        runtime: &RuntimeDescriptor,
    ) -> Result<Self, LlvmError> {
        let mut functions = functions.to_vec();
        functions.sort();
        let mut host_symbols: Vec<String> =
            host_symbols.iter().map(|(name, _)| name.clone()).collect();
        host_symbols.sort();
        host_symbols.dedup();
        Ok(Self {
            version: 1,
            class: class.to_owned(),
            num_inputs,
            num_outputs,
            double,
            fast_math: false,
            target,
            size,
            align,
            fields: fields
                .iter()
                .map(|(name, field)| {
                    Ok(FieldEntry {
                        name: name.clone(),
                        index: field.index,
                        typ: type_code(&field.typ)?,
                        offset: field.offset,
                        external: field.external,
                    })
                })
                .collect::<Result<_, LlvmError>>()?,
            functions,
            host_symbols,
            ui: runtime.ui_items.iter().map(UiEntry::of).collect(),
            meta: runtime.meta_entries.clone(),
            sample_rate_fields: runtime.sample_rate_fields.clone(),
        })
    }

    pub(crate) fn to_json(&self) -> Result<String, LlvmError> {
        serde_json::to_string(self).map_err(|err| bad(err.to_string()))
    }

    pub(crate) fn from_json(text: &str) -> Result<Self, LlvmError> {
        let manifest: Self = serde_json::from_str(text).map_err(|err| bad(err.to_string()))?;
        if manifest.version != 1 {
            return Err(bad(format!("version {}", manifest.version)));
        }
        Ok(manifest)
    }

    /// The fields, typed again.
    pub(crate) fn fields(&self) -> Result<HashMap<String, Field>, LlvmError> {
        self.fields
            .iter()
            .map(|entry| {
                Ok((
                    entry.name.clone(),
                    Field {
                        index: entry.index,
                        typ: type_of(&entry.typ)?,
                        offset: entry.offset,
                        external: entry.external,
                    },
                ))
            })
            .collect()
    }

    /// The runtime descriptor the C API replays.
    pub(crate) fn runtime(&self) -> RuntimeDescriptor {
        RuntimeDescriptor {
            ui_items: self.ui.iter().cloned().map(UiEntry::item).collect(),
            meta_entries: self.meta.clone(),
            sample_rate_fields: self.sample_rate_fields.clone(),
            ..RuntimeDescriptor::default()
        }
    }
}

impl ApiManifest {
    pub(crate) fn to_json(&self) -> Result<String, LlvmError> {
        serde_json::to_string(self).map_err(|err| bad(err.to_string()))
    }

    pub(crate) fn from_json(text: &str) -> Result<Self, LlvmError> {
        serde_json::from_str(text).map_err(|err| bad(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_types_round_trip() {
        for typ in [
            FirType::Int32,
            FirType::FaustFloat,
            FirType::Bool,
            FirType::Sound,
            FirType::Array(Box::new(FirType::Float64), 4096),
            FirType::Array(Box::new(FirType::Array(Box::new(FirType::Int32), 2)), 3),
        ] {
            assert_eq!(type_of(&type_code(&typ).unwrap()).unwrap(), typ);
        }
        assert!(type_of("[f32;x]").is_err());
    }
}
