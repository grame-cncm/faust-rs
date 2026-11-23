//! The widgets of a program, read from FIR `buildUserInterface`.
//!
//! `buildUserInterface` is not compiled (it calls a host `UI` object): its
//! widgets are collected here, each with the `dsp` field its zone is. Phase
//! L2 needs them to drive buttons and install soundfiles; the L3 C API will
//! replay them through `UIGlue` callbacks, groups and `declare`s included
//! (the Cranelift counterpart is `cranelift-ffi/src/runtime.rs`).

use fir::{BargraphType, ButtonType, FirId, FirMatch, FirStore, SliderType, match_fir};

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

/// The widgets of `module`'s `buildUserInterface`, in declaration order.
pub(crate) fn collect_controls(store: &FirStore, module: FirId) -> Vec<Control> {
    let FirMatch::Module { functions, .. } = match_fir(store, module) else {
        return Vec::new();
    };
    let FirMatch::Block(functions) = match_fir(store, functions) else {
        return Vec::new();
    };
    let mut controls = Vec::new();
    for function in functions {
        if let FirMatch::DeclareFun {
            name,
            body: Some(body),
            ..
        } = match_fir(store, function)
            && name == "buildUserInterface"
        {
            walk(store, body, &mut controls);
        }
    }
    controls
}

fn walk(store: &FirStore, id: FirId, controls: &mut Vec<Control>) {
    let control = match match_fir(store, id) {
        FirMatch::Block(items) => {
            for item in items {
                walk(store, item, controls);
            }
            return;
        }
        FirMatch::AddButton { typ, label, var } => Control {
            kind: match typ {
                ButtonType::Button => ControlKind::Button,
                ButtonType::Checkbox => ControlKind::CheckButton,
            },
            label,
            field: var,
        },
        FirMatch::AddSlider {
            typ: SliderType::Horizontal | SliderType::Vertical | SliderType::NumEntry,
            label,
            var,
            init,
            lo,
            hi,
            step,
        } => Control {
            kind: ControlKind::Slider {
                init,
                min: lo,
                max: hi,
                step,
            },
            label,
            field: var,
        },
        FirMatch::AddBargraph {
            typ: BargraphType::Horizontal | BargraphType::Vertical,
            label,
            var,
            lo,
            hi,
        } => Control {
            kind: ControlKind::Bargraph { min: lo, max: hi },
            label,
            field: var,
        },
        FirMatch::AddSoundfile { label, url, var } => Control {
            kind: ControlKind::Soundfile { url },
            label,
            field: var,
        },
        _ => return,
    };
    controls.push(control);
}
