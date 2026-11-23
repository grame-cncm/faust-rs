//! The widgets of a program, from the FIR-derived runtime descriptor.
//!
//! `buildUserInterface` and `metadata` are not compiled (they call host
//! objects). The shared descriptor
//! (`codegen::backends::runtime_descriptor`, also used by the Cranelift FFI)
//! records what they declare; the C API replays its full callback stream,
//! and [`controls`] gives the Rust API the widgets alone.

use codegen::backends::runtime_descriptor::{RuntimeDescriptor, RuntimeUiItem};

/// The kind of a widget.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlKind {
    /// A momentary button.
    Button,
    /// A toggle.
    CheckButton,
    /// A horizontal or vertical slider, or a numeric entry.
    Slider {
        /// Initial value.
        init: f64,
        /// Minimum.
        min: f64,
        /// Maximum.
        max: f64,
        /// Step.
        step: f64,
    },
    /// A horizontal or vertical bargraph (an output).
    Bargraph {
        /// Minimum.
        min: f64,
        /// Maximum.
        max: f64,
    },
    /// A soundfile: its zone holds a `Soundfile*` the host provides.
    Soundfile {
        /// The URL list of the declaration.
        url: String,
    },
}

/// One widget and the `dsp` field it controls.
#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    /// What it is.
    pub kind: ControlKind,
    /// Its label.
    pub label: String,
    /// The `dsp` struct field of its zone (see
    /// [`crate::LlvmDspInstance::set_field`]).
    pub field: String,
}

/// The widgets of `runtime`, in declaration order.
pub(crate) fn controls(runtime: &RuntimeDescriptor) -> Vec<Control> {
    runtime
        .ui_items
        .iter()
        .filter_map(|item| {
            let (kind, label, zone) = match item {
                RuntimeUiItem::Button { label, zone } => (ControlKind::Button, label, zone),
                RuntimeUiItem::CheckButton { label, zone } => {
                    (ControlKind::CheckButton, label, zone)
                }
                RuntimeUiItem::VerticalSlider {
                    label,
                    zone,
                    init,
                    lo,
                    hi,
                    step,
                }
                | RuntimeUiItem::HorizontalSlider {
                    label,
                    zone,
                    init,
                    lo,
                    hi,
                    step,
                }
                | RuntimeUiItem::NumEntry {
                    label,
                    zone,
                    init,
                    lo,
                    hi,
                    step,
                } => (
                    ControlKind::Slider {
                        init: *init,
                        min: *lo,
                        max: *hi,
                        step: *step,
                    },
                    label,
                    zone,
                ),
                RuntimeUiItem::HorizontalBargraph {
                    label,
                    zone,
                    lo,
                    hi,
                }
                | RuntimeUiItem::VerticalBargraph {
                    label,
                    zone,
                    lo,
                    hi,
                } => (ControlKind::Bargraph { min: *lo, max: *hi }, label, zone),
                RuntimeUiItem::Soundfile { label, url, zone } => {
                    (ControlKind::Soundfile { url: url.clone() }, label, zone)
                }
                _ => return None,
            };
            Some(Control {
                kind,
                label: label.clone(),
                field: zone.clone(),
            })
        })
        .collect()
}
