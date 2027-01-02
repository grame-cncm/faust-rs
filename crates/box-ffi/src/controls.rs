//! The interface of signals: from the controls of the context to a
//! [`UiProgram`], and from the program of a box to controls of the context.
//!
//! In C++ a UI signal holds its label, the path of its groups and its range
//! (`sigHSlider(normalizePath(cons(label, path)), ...)`,
//! `compiler/propagate/propagate.cpp`). Here it holds the number of a control,
//! whose description a box compiled alone keeps in its own UI program. The
//! Signal API has one table of controls instead, in the shared context, so that
//! signals of several origins can be combined: the signals made from a box take
//! numbers of that table.

use std::collections::HashMap;

use signals::{SigBuilder, SigId, SigMatch, match_sig};
use tlib::{NodeKind, TreeArena, TreeId, list_to_vec, tree_to_double, tree_to_str, vec_to_list};
use tree_ffi::{FfiSignalControl, FfiSignalControlKind, FfiTreeContext as BoxContext};
use ui::{
    ControlKind, ControlRange, ControlSpec, UiBuilder, UiGroupKind, UiGroupPathSegment, UiId,
    UiMatch, UiNormalizedWidgetPath, UiProgram, UiProgramBuilder, UiRootOrigin,
    canonicalize_group_spec, match_ui, normalize_widget_label_path, split_label_metadata,
};

/// The value of a constant signal, integer or real (C++ `tree2double`).
fn constant(arena: &TreeArena, id: TreeId) -> Option<f64> {
    tree_to_double(arena, id).or_else(|| match match_sig(arena, id) {
        SigMatch::Int(value) => Some(f64::from(value)),
        _ => None,
    })
}

fn control_range(ctx: &BoxContext, control: &FfiSignalControl) -> Option<ControlRange> {
    let range_for = |id: Option<TreeId>, fallback| {
        id.and_then(|id| constant(&ctx.arena, id))
            .unwrap_or(fallback)
    };
    match control.kind {
        FfiSignalControlKind::VSlider
        | FfiSignalControlKind::HSlider
        | FfiSignalControlKind::NumEntry => Some(ControlRange {
            init: range_for(control.init, 0.0),
            min: range_for(control.min, 0.0),
            max: range_for(control.max, 1.0),
            step: range_for(control.step, 0.0),
        }),
        FfiSignalControlKind::VBargraph | FfiSignalControlKind::HBargraph => Some(ControlRange {
            init: 0.0,
            min: range_for(control.min, 0.0),
            max: range_for(control.max, 1.0),
            step: 0.0,
        }),
        FfiSignalControlKind::Button
        | FfiSignalControlKind::Checkbox
        | FfiSignalControlKind::Soundfile => None,
    }
}

fn control_kind(kind: FfiSignalControlKind) -> ControlKind {
    match kind {
        FfiSignalControlKind::Button => ControlKind::Button,
        FfiSignalControlKind::Checkbox => ControlKind::Checkbox,
        FfiSignalControlKind::VSlider => ControlKind::VSlider,
        FfiSignalControlKind::HSlider => ControlKind::HSlider,
        FfiSignalControlKind::NumEntry => ControlKind::NumEntry,
        FfiSignalControlKind::VBargraph => ControlKind::VBargraph,
        FfiSignalControlKind::HBargraph => ControlKind::HBargraph,
        FfiSignalControlKind::Soundfile => ControlKind::Soundfile,
    }
}

fn ffi_control_kind(kind: ControlKind) -> FfiSignalControlKind {
    match kind {
        ControlKind::Button => FfiSignalControlKind::Button,
        ControlKind::Checkbox => FfiSignalControlKind::Checkbox,
        ControlKind::VSlider => FfiSignalControlKind::VSlider,
        ControlKind::HSlider => FfiSignalControlKind::HSlider,
        ControlKind::NumEntry => FfiSignalControlKind::NumEntry,
        ControlKind::VBargraph => FfiSignalControlKind::VBargraph,
        ControlKind::HBargraph => FfiSignalControlKind::HBargraph,
        ControlKind::Soundfile => FfiSignalControlKind::Soundfile,
    }
}

/// Encodes a group path as the C++ one: a list of `(kind, label)` pairs, the
/// outermost group first.
fn groups_to_tree(arena: &mut TreeArena, groups: &[UiGroupPathSegment]) -> TreeId {
    let pairs: Vec<TreeId> = groups
        .iter()
        .map(|group| {
            let kind = arena.int(group.kind as i64);
            let label = arena.symbol(&group.raw_label);
            arena.cons(kind, label)
        })
        .collect();
    vec_to_list(arena, &pairs)
}

fn groups_from_tree(arena: &TreeArena, groups: TreeId) -> Vec<UiGroupPathSegment> {
    let pair = |pair| {
        let kind = match arena.kind(arena.hd(pair)?)? {
            NodeKind::Int(kind) => *kind,
            _ => return None,
        };
        Some(UiGroupPathSegment {
            kind: UiGroupKind::from_raw(kind)?,
            raw_label: tree_to_str(arena, arena.tl(pair)?)?.to_owned(),
        })
    };
    list_to_vec(arena, groups)
        .unwrap_or_default()
        .into_iter()
        .filter_map(pair)
        .collect()
}

/// The label of a control and the groups around it. A label may name groups
/// itself (`"h:Filter/freq"`), within those of the control, as C++
/// `normalizePath` reads it.
pub(crate) fn control_path(ctx: &BoxContext, control: &FfiSignalControl) -> UiNormalizedWidgetPath {
    normalize_widget_label_path(
        tree_to_str(&ctx.arena, control.label).unwrap_or_default(),
        &groups_from_tree(&ctx.arena, control.groups),
    )
}

/// Builds the UI program of signals: the controls of the context, in their
/// groups.
///
/// Every control of the context is in it, whatever program it was made for:
/// the lowering to FIR drops those that the signals do not read.
pub fn signal_only_root_ui(ctx: &BoxContext, module_name: &str) -> UiProgram {
    let mut controls = Vec::with_capacity(ctx.signal_controls().len());
    let mut builder = UiProgramBuilder::new();
    for control in ctx.signal_controls() {
        let normalized = control_path(ctx, control);
        let path: Vec<_> = normalized
            .groups
            .iter()
            .map(canonicalize_group_spec)
            .collect();
        let (label, metadata) = split_label_metadata(&normalized.raw_label);
        controls.push(ControlSpec {
            id: control.id,
            kind: control_kind(control.kind),
            label,
            metadata,
            range: control_range(ctx, control),
            // The signal FFI builds controls from caller-supplied descriptors,
            // not from a parsed Faust declaration.
            source_node: None,
        });
        let order_key = normalized.raw_label;
        match control.kind {
            FfiSignalControlKind::Button
            | FfiSignalControlKind::Checkbox
            | FfiSignalControlKind::VSlider
            | FfiSignalControlKind::HSlider
            | FfiSignalControlKind::NumEntry => {
                builder.insert_input_control(&path, control.id, order_key);
            }
            FfiSignalControlKind::VBargraph | FfiSignalControlKind::HBargraph => {
                builder.insert_output_control(&path, control.id, order_key);
            }
            FfiSignalControlKind::Soundfile => {
                builder.insert_soundfile(&path, control.id, order_key);
            }
        }
    }

    let (mut arena, roots) = builder.finish();
    let root = UiBuilder::new(&mut arena).vgroup(module_name, &roots);
    UiProgram {
        arena,
        root,
        controls,
        root_origin: UiRootOrigin::Synthesized,
        emit_ui: true,
        pinned: Default::default(),
    }
}

/// The control of the context that a control of the program becomes.
enum Adopted {
    Registered(u32),
    /// A bargraph, registered where a signal displays something with it.
    Bargraph(FfiSignalControl),
}

/// The numbers in the context of the controls of a program made from a box.
pub(crate) struct AdoptedControls(HashMap<u32, Adopted>);

/// Registers in the context the controls of a program made from a box.
pub(crate) fn adopt_controls(ctx: &mut BoxContext, program: &UiProgram) -> AdoptedControls {
    let mut adopted = HashMap::new();
    let skip_root = program.root_origin == UiRootOrigin::Synthesized;
    adopt_node(
        ctx,
        program,
        program.root,
        skip_root,
        &mut Vec::new(),
        &mut adopted,
    );
    AdoptedControls(adopted)
}

impl AdoptedControls {
    /// Gives a UI signal the number of its control in the context. `children`
    /// are those of its copy.
    pub(crate) fn renumber(&self, ctx: &mut BoxContext, id: SigId, children: &mut [SigId]) {
        // The control is the first child of every UI signal, and the signal
        // that a bargraph displays the second one.
        if let SigMatch::Button(old)
        | SigMatch::Checkbox(old)
        | SigMatch::VSlider(old)
        | SigMatch::HSlider(old)
        | SigMatch::NumEntry(old)
        | SigMatch::Soundfile(old)
        | SigMatch::VBargraph(old, _)
        | SigMatch::HBargraph(old, _) = match_sig(&ctx.arena, id)
            && let Some(control) = self.0.get(&old)
        {
            let number = match control {
                Adopted::Registered(number) => *number,
                Adopted::Bargraph(control) => ctx.intern_signal_control(FfiSignalControl {
                    displayed: Some(children[1]),
                    ..control.clone()
                }),
            };
            children[0] = ctx.arena.int(i64::from(number));
        }
    }
}

/// Walks one node of the interface, registering its leaves under `groups`.
fn adopt_node(
    ctx: &mut BoxContext,
    program: &UiProgram,
    node: UiId,
    skip_group: bool,
    groups: &mut Vec<UiGroupPathSegment>,
    adopted: &mut HashMap<u32, Adopted>,
) {
    match match_ui(&program.arena, node) {
        UiMatch::Group {
            kind,
            raw_label,
            children,
            ..
        } => {
            if !skip_group {
                groups.push(UiGroupPathSegment {
                    kind,
                    raw_label: raw_label.to_owned(),
                });
            }
            for child in children {
                adopt_node(ctx, program, child, false, groups, adopted);
            }
            if !skip_group {
                groups.pop();
            }
        }
        UiMatch::InputControl(id) | UiMatch::OutputControl(id) | UiMatch::Soundfile(id) => {
            if let Some(spec) = program.control(id) {
                let control = describe_control(ctx, spec, groups);
                let control = match spec.kind {
                    ControlKind::VBargraph | ControlKind::HBargraph => Adopted::Bargraph(control),
                    _ => Adopted::Registered(ctx.intern_signal_control(control)),
                };
                adopted.insert(id, control);
            }
        }
        UiMatch::Unknown => {}
    }
}

/// Describes one control of a program as a control of the context.
fn describe_control(
    ctx: &mut BoxContext,
    spec: &ControlSpec,
    groups: &[UiGroupPathSegment],
) -> FfiSignalControl {
    let label = ctx.arena.symbol(raw_label(ctx, spec));
    let groups = groups_to_tree(&mut ctx.arena, groups);
    let bargraph = matches!(spec.kind, ControlKind::VBargraph | ControlKind::HBargraph);
    let mut bound = |value: fn(&ControlRange) -> f64, used: bool| {
        let range = spec.range.as_ref().filter(|_| used)?;
        Some(SigBuilder::new(&mut ctx.arena).real(value(range)))
    };
    FfiSignalControl {
        id: 0,
        kind: ffi_control_kind(spec.kind),
        label,
        groups,
        init: bound(|range| range.init, !bargraph),
        min: bound(|range| range.min, true),
        max: bound(|range| range.max, true),
        step: bound(|range| range.step, !bargraph),
        displayed: None,
    }
}

/// The label of a control as its box spells it, metadata included and the
/// groups it names left out: those are in the path of the control.
fn raw_label(ctx: &BoxContext, spec: &ControlSpec) -> String {
    spec.source_node
        .and_then(|widget| ctx.arena.children(widget)?.first().copied())
        .and_then(|label| ctx.text(label))
        .map_or_else(
            || spec.label.clone(),
            |label| normalize_widget_label_path(label, &[]).raw_label,
        )
}
