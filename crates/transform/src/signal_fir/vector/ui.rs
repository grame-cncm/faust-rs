//! Shared checked UI lifecycle materialization for scalar and vector modules.
//!
//! # C++ provenance and adaptation
//! This mirrors the zone declarations, `instanceResetUserInterface`, and
//! grouped `buildUserInterface` calls assembled ultimately by C++
//! `CodeContainer`. Both Rust FIR paths use the same zone naming and grouped
//! UI statement builder; the vector path additionally materializes an explicit
//! artifact so final module verification can require exact declaration,
//! reset, and UI statement coverage.

use std::collections::BTreeMap;

use fir::{
    AccessType, BargraphType, ButtonType, FirBuilder, FirId, FirStore, FirType, SliderRange,
    SliderType, UiBoxType,
};
use ui::{ControlId, ControlKind, UiGroupKind, UiMatch, UiProgram, match_ui};

/// One checked UI zone available to vector signal lowering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VectorUiZone {
    pub control: ControlId,
    pub kind: ControlKind,
    pub name: String,
}

/// FIR statements required by the Faust UI lifecycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VectorUiFir {
    pub zones: BTreeMap<ControlId, VectorUiZone>,
    pub struct_declarations: Vec<FirId>,
    pub reset_statements: Vec<FirId>,
    pub build_statements: Vec<FirId>,
}

/// Stable zone name shared by vector UI lifecycle and signal lowering.
pub(crate) fn zone_name(kind: ControlKind, control: ControlId) -> String {
    let prefix = match kind {
        ControlKind::Button => "fButton",
        ControlKind::Checkbox => "fCheckbox",
        ControlKind::VSlider => "fVslider",
        ControlKind::HSlider => "fHslider",
        ControlKind::NumEntry => "fEntry",
        ControlKind::VBargraph => "fVbargraph",
        ControlKind::HBargraph => "fHbargraph",
        ControlKind::Soundfile => "fSoundfile",
    };
    format!("{prefix}{control}")
}

/// Looks up and validates one dense `UiProgram` control entry.
pub(crate) fn control_zone(
    program: &UiProgram,
    control: ControlId,
) -> Result<VectorUiZone, String> {
    let spec = program
        .control(control)
        .ok_or_else(|| format!("missing UiProgram control spec for control id {control}"))?;
    if spec.id != control {
        return Err(format!(
            "UiProgram control slot {control} contains mismatched id {}",
            spec.id
        ));
    }
    Ok(VectorUiZone {
        control,
        kind: spec.kind,
        name: zone_name(spec.kind, control),
    })
}

/// Builds the complete grouped UI lifecycle artifact in `store`.
pub(crate) fn build_vector_ui_fir(
    program: &UiProgram,
    real_type: &FirType,
    store: &mut FirStore,
) -> Result<VectorUiFir, String> {
    let mut zones = BTreeMap::new();
    let mut struct_declarations = Vec::new();
    let mut reset_statements = Vec::new();

    let shown = program.controls_in_tree();
    for spec in program
        .controls
        .iter()
        .filter(|spec| shown.contains(&spec.id))
    {
        let zone = control_zone(program, spec.id)?;
        let typ = if spec.kind == ControlKind::Soundfile {
            FirType::Sound
        } else {
            FirType::FaustFloat
        };
        struct_declarations.push(FirBuilder::new(store).declare_var(
            zone.name.clone(),
            typ,
            AccessType::Struct,
            None,
        ));
        if spec.kind != ControlKind::Soundfile {
            let initial = match spec.kind {
                ControlKind::VSlider | ControlKind::HSlider | ControlKind::NumEntry => {
                    spec.range
                        .ok_or_else(|| format!("control {} has no slider range", spec.id))?
                        .init
                }
                _ => 0.0,
            };
            let initial = match real_type {
                FirType::Float32 => FirBuilder::new(store).float32(initial as f32),
                FirType::Float64 => FirBuilder::new(store).float64(initial),
                other => return Err(format!("invalid vector UI real type {other:?}")),
            };
            reset_statements.push(FirBuilder::new(store).store_var(
                zone.name.clone(),
                AccessType::Struct,
                initial,
            ));
        }
        if zones.insert(spec.id, zone).is_some() {
            return Err(format!("duplicate UiProgram control id {}", spec.id));
        }
    }

    let build_statements = build_ui_statements(program, &zones, store)?;
    Ok(VectorUiFir {
        zones,
        struct_declarations,
        reset_statements,
        build_statements,
    })
}

/// Builds the canonical grouped `buildUserInterface` statement sequence used
/// by both scalar and checked-vector FIR assembly.
pub(crate) fn build_ui_statements(
    program: &UiProgram,
    zones: &BTreeMap<ControlId, VectorUiZone>,
    store: &mut FirStore,
) -> Result<Vec<FirId>, String> {
    let mut statements = Vec::new();
    if program.emit_ui {
        let mut names = ui::AnonymousWidgetNames::default();
        emit_ui_node(
            program,
            program.root,
            true,
            &mut names,
            zones,
            store,
            &mut statements,
        )?;
    }
    Ok(statements)
}

fn emit_metadata(
    store: &mut FirStore,
    out: &mut Vec<FirId>,
    target: &str,
    entries: &[(String, String)],
) {
    for (key, value) in entries {
        out.push(FirBuilder::new(store).add_meta_declare(
            target.to_owned(),
            key.clone(),
            value.clone(),
        ));
    }
}

/// The soundfile URL handed to `addSoundfile`: C++ `prepareURL`
/// (`compiler/generator/Text.hh`), applied by
/// `InstructionsCompiler::generateWidgetCode` to the `url` metadata or, when
/// there is none, to the label.
///
/// Newlines, tabs and carriage returns are dropped, spaces outside `'...'`
/// too, and a single file is wrapped in a list: `foo` gives `{'foo'}`, which
/// `SoundUI::addSoundfile` resolves to the file `foo`. An empty URL (faust-rs
/// before 2026-12-04, for a soundfile without `url` metadata) made
/// `SoundUI` fall back to the silent `defaultsound`.
pub(crate) fn prepare_url(url: &str) -> String {
    let mut in_str = false;
    let mut res = String::with_capacity(url.len() + 4);
    for c in url.chars() {
        match c {
            '\n' | '\t' | '\r' => {}
            '\'' => {
                in_str = !in_str;
                res.push(c);
            }
            ' ' if !in_str => {}
            _ => res.push(c),
        }
    }
    if res.starts_with('{') {
        res
    } else {
        format!("{{'{res}'}}")
    }
}

/// Emits one UI node, naming the unlabelled groups and widgets as the C++
/// compiler does ([`ui::group_ui_label`], [`ui::AnonymousWidgetNames`], in
/// declaration order), for every backend and lane.
fn emit_ui_node(
    program: &UiProgram,
    node: ui::UiId,
    root: bool,
    names: &mut ui::AnonymousWidgetNames,
    zones: &BTreeMap<ControlId, VectorUiZone>,
    store: &mut FirStore,
    out: &mut Vec<FirId>,
) -> Result<(), String> {
    match match_ui(&program.arena, node) {
        UiMatch::Group {
            kind,
            label,
            metadata,
            children,
            ..
        } => {
            emit_metadata(store, out, "0", &metadata);
            let typ = match kind {
                UiGroupKind::Vertical => UiBoxType::Vertical,
                UiGroupKind::Horizontal => UiBoxType::Horizontal,
                UiGroupKind::Tab => UiBoxType::Tab,
            };
            out.push(FirBuilder::new(store).open_box(typ, ui::group_ui_label(label, root)));
            for child in children {
                emit_ui_node(program, child, false, names, zones, store, out)?;
            }
            out.push(FirBuilder::new(store).close_box());
            Ok(())
        }
        UiMatch::InputControl(control) | UiMatch::OutputControl(control) => {
            let spec = program.control(control).ok_or_else(|| {
                format!("missing UiProgram control spec for control id {control}")
            })?;
            let zone = zones
                .get(&control)
                .ok_or_else(|| format!("missing vector UI zone for control id {control}"))?;
            emit_metadata(store, out, &zone.name, &spec.metadata);
            let label = names.label(spec.kind, &spec.label).into_owned();
            let statement = match spec.kind {
                ControlKind::Button | ControlKind::Checkbox => FirBuilder::new(store).add_button(
                    if spec.kind == ControlKind::Button {
                        ButtonType::Button
                    } else {
                        ButtonType::Checkbox
                    },
                    label,
                    zone.name.clone(),
                ),
                ControlKind::VSlider | ControlKind::HSlider | ControlKind::NumEntry => {
                    let range = spec
                        .range
                        .ok_or_else(|| format!("control {control} has no slider range"))?;
                    let typ = match spec.kind {
                        ControlKind::VSlider => SliderType::Vertical,
                        ControlKind::HSlider => SliderType::Horizontal,
                        ControlKind::NumEntry => SliderType::NumEntry,
                        _ => unreachable!(),
                    };
                    FirBuilder::new(store).add_slider(
                        typ,
                        label,
                        zone.name.clone(),
                        SliderRange {
                            init: range.init,
                            lo: range.min,
                            hi: range.max,
                            step: range.step,
                        },
                    )
                }
                ControlKind::VBargraph | ControlKind::HBargraph => {
                    let range = spec
                        .range
                        .ok_or_else(|| format!("control {control} has no bargraph range"))?;
                    FirBuilder::new(store).add_bargraph(
                        if spec.kind == ControlKind::VBargraph {
                            BargraphType::Vertical
                        } else {
                            BargraphType::Horizontal
                        },
                        label,
                        zone.name.clone(),
                        range.min,
                        range.max,
                    )
                }
                ControlKind::Soundfile => {
                    return Err(format!(
                        "soundfile control {control} appears as a numeric UI leaf"
                    ));
                }
            };
            out.push(statement);
            Ok(())
        }
        UiMatch::Soundfile(control) => {
            let spec = program
                .control(control)
                .ok_or_else(|| format!("missing UiProgram soundfile control {control}"))?;
            let zone = zones
                .get(&control)
                .ok_or_else(|| format!("missing vector soundfile zone {control}"))?;
            // C++ keeps the metadata in a `set`, so the last `url` assigned is
            // the greatest value; without one, the label names the file.
            let url = spec
                .metadata
                .iter()
                .filter(|(key, _)| key == "url")
                .map(|(_, value)| value.as_str())
                .max()
                .map_or_else(|| prepare_url(&spec.label), prepare_url);
            out.push(FirBuilder::new(store).add_soundfile_with_url(
                names.label(spec.kind, &spec.label).into_owned(),
                url,
                zone.name.clone(),
            ));
            Ok(())
        }
        UiMatch::Unknown => Err("malformed UiProgram node".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::prepare_url;

    /// C++ `prepareURL` (`compiler/generator/Text.hh`) on the label and
    /// `url` metadata spellings it receives.
    #[test]
    fn prepare_url_follows_cpp() {
        assert_eq!(prepare_url("foo"), "{'foo'}");
        assert_eq!(prepare_url("{'a.wav'}"), "{'a.wav'}");
        assert_eq!(
            prepare_url("{ 'a b.wav' ;\n\t'c.wav' }"),
            "{'a b.wav';'c.wav'}"
        );
        assert_eq!(prepare_url("my sound"), "{'mysound'}");
        assert_eq!(prepare_url(""), "{''}");
    }
}
