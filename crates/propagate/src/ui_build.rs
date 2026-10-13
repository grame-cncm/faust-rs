//! Grouped UI collection for propagation.
//!
//! This module walks validated flat box DAGs, registers control widgets, and
//! builds the canonical `UiProgram` owned by propagation output. It deduplicates
//! shared source nodes while preserving distinct group-path contexts.
//!
//! A widget referenced from a `fad(…)` / `rad(…)` seed is a differentiation
//! parameter: every reference to it, in any group context, resolves to one
//! control, and that control owns exactly one UI leaf, the one of its body
//! occurrence (a seed the body never reads is placed at the root, where the
//! context-free seed walk meets it). Aliasing a re-reference without placing
//! it again is what keeps one path per parameter for hosts.

use super::*;

/// Internal grouped-UI collector used while traversing a validated flat box.
///
/// This keeps UI ownership local to propagation:
/// - the UI tree is built in its own arena,
/// - controls are registered exactly once and assigned dense [`ControlId`]s,
/// - source widget/group labels are decoded before FIR/backend stages.
///
/// The `visited` cache deduplicates DAG traversal: the flat box tree after
/// `eval` is a **DAG** (the same `FlatBoxId` may be reachable via multiple
/// composition paths when the same variable/slider is used in several
/// positions).  Without deduplication each occurrence would create a ghost
/// `ControlSpec` entry while overwriting the `control_ids` mapping — producing
/// spurious slider fields in `buildUserInterface` that are never referenced
/// in the compute loop.  The cache is indexed by `FlatBoxId` so that any
/// subtree (not just widget leaves) is processed at most once.
struct UiCollector {
    builder: UiProgramBuilder,
    controls: Vec<ControlSpec>,
    control_ids: ControlIds,
    /// Secondary index mapping a bare `BoxId` to the first `ControlId` registered for it.
    /// Used to detect that the same source node has already been registered under a
    /// different group-path context (e.g. a slider that appears in both the body and the
    /// seed of a `fad(…)` call) and to create a cross-context alias rather than a second
    /// `ControlSpec` entry.
    /// Memoisation table for the DAG walk — keyed by `(FlatBoxId, group_path_hash)` to allow
    /// the same structural widget to be registered once per distinct group context.
    visited: AHashMap<(FlatBoxId, u64), UiCollectSummary>,
    /// First ControlId registered for each widget box, used to alias
    /// AD-seed re-references (see `register_control`).
    node_primary_id: AHashMap<BoxId, ControlId>,
    /// Widget boxes referenced from an AD seed: differentiation parameters.
    /// Every reference to such a box denotes the same control regardless of
    /// group context.
    ad_seed_parameters: AHashSet<BoxId>,
    /// Group path and order key of every bargraph leaf, so that a control
    /// split at propagation ([`BargraphSplits`]) gets its leaf beside it.
    output_leaves: AHashMap<ControlId, (Vec<UiGroupSpec>, String)>,
    /// The control of every `(widget box, normalized group path)`: two
    /// occurrences of one widget box whose paths normalize alike are one
    /// control, whatever group context reached them (see `register_control`).
    by_normalized_path: AHashMap<(BoxId, u64), ControlId>,
}

impl UiCollector {
    fn new() -> Self {
        Self {
            builder: UiProgramBuilder::new(),
            controls: Vec::new(),
            control_ids: ControlIds::new(),
            visited: AHashMap::new(),
            node_primary_id: AHashMap::new(),
            ad_seed_parameters: AHashSet::new(),
            output_leaves: AHashMap::new(),
            by_normalized_path: AHashMap::new(),
        }
    }

    fn finish(mut self, options: &PropagateUiOptions, splits: &BargraphSplits) -> UiBuildOutput {
        for &(original, split) in &splits.added {
            let mut spec = self.controls[original as usize].clone();
            assert_eq!(
                split as usize,
                self.controls.len(),
                "split bargraph ids follow the registry densely"
            );
            spec.id = split;
            self.controls.push(spec);
            let (path, order_key) = self.output_leaves[&original].clone();
            self.builder.insert_output_control(&path, split, order_key);
        }
        let (mut arena, roots) = self.builder.finish();
        let keep_existing_root = matches!(roots.as_slice(), [only] if matches!(match_ui(&arena, *only), UiMatch::Group { .. }));
        let (root, root_origin) = if keep_existing_root {
            (
                rewrite_root_group_label(&mut arena, roots[0], options),
                UiRootOrigin::Explicit,
            )
        } else {
            (
                synthesize_ui_root_group(&mut arena, &options.synthesized_root_label, &roots),
                UiRootOrigin::Synthesized,
            )
        };
        let pinned = self
            .controls
            .iter()
            .filter(|spec| {
                spec.source_node
                    .is_some_and(|node| self.ad_seed_parameters.contains(&node))
            })
            .map(|spec| spec.id)
            .collect();
        UiBuildOutput {
            program: UiProgram {
                arena,
                root,
                controls: self.controls,
                root_origin,
                emit_ui: true,
                pinned,
            },
            control_ids: self.control_ids,
        }
    }

    /// Registers one widget occurrence and returns its control together with
    /// `true` when this call created the control. An existing control (the same
    /// widget in the same group context, or an AD-seed re-reference aliased to
    /// its primary control) already owns its UI leaf: the caller must not
    /// insert a second one for it.
    #[allow(clippy::too_many_arguments)]
    fn register_control(
        &mut self,
        source_node: BoxId,
        context_hash: u64,
        path_hash: u64,
        in_ad_seed: bool,
        kind: ControlKind,
        label: String,
        metadata: UiMetadata,
        range: Option<ControlRange>,
    ) -> (ControlId, bool) {
        let key = (source_node, context_hash);
        // Deduplicate: the same widget in the same group context must not be registered twice
        // (e.g. a slider variable referenced from two branches of the signal DAG).
        if let Some(&existing_id) = self.control_ids.get(&key) {
            return (existing_id, false);
        }
        // The same widget box reached under different group contexts whose
        // paths normalize to the same path is one control: C++ builds the
        // widget signal from `normalizePath(cons(label, path))`
        // (`compiler/propagate/propagate.cpp`, `labels.cpp`), so an absolute
        // label such as `hslider("/Filter", ...)` in each voice of
        // `par(n, 2, vgroup("v%n", ...))` gives one hash-consed signal and one
        // widget. Distinct widget boxes on one path stay distinct controls,
        // which the duplicate-path check then reports, as C++ does.
        if let Some(&existing_id) = self.by_normalized_path.get(&(source_node, path_hash)) {
            self.control_ids.insert(key, existing_id);
            return (existing_id, false);
        }
        // Cross-context aliasing applies ONLY inside AD seed subtrees: there
        // the seed re-references a widget the compiler repositioned outside
        // its original group wrapper (e.g. `fad(*(g), g)` differentiates with
        // respect to the SAME `g` the body reads), so it must resolve to the
        // already-registered control.
        //
        // Everywhere else the same widget box reached under DIFFERENT explicit
        // group paths denotes DISTINCT controls — C++ propagation threads the
        // group path into widget signals, so `par(i, N, vgroup("Op %i",
        // hslider("g", ...)))` yields N separate controls (each with its own
        // DSP field), not N aliases of one.
        if in_ad_seed {
            self.ad_seed_parameters.insert(source_node);
        }
        if (in_ad_seed || self.ad_seed_parameters.contains(&source_node))
            && let Some(&primary_id) = self.node_primary_id.get(&source_node)
        {
            self.control_ids.insert(key, primary_id);
            return (primary_id, false);
        }
        let id =
            ControlId::try_from(self.controls.len()).expect("control registry index fits in u32");
        self.controls.push(ControlSpec {
            id,
            kind,
            label,
            metadata,
            range,
            source_node: Some(source_node),
        });
        self.control_ids.insert(key, id);
        self.by_normalized_path.insert((source_node, path_hash), id);
        self.node_primary_id.entry(source_node).or_insert(id);
        (id, true)
    }

    /// Registers an input widget and places its UI leaf under `path` when the
    /// control is new. Returns whether a leaf was placed.
    #[allow(clippy::too_many_arguments)]
    fn input_control(
        &mut self,
        source_node: BoxId,
        path: &[UiGroupSpec],
        context_hash: u64,
        path_hash: u64,
        in_ad_seed: bool,
        kind: ControlKind,
        raw_label: &str,
        range: Option<ControlRange>,
    ) -> bool {
        let (label, metadata) = split_label_metadata(raw_label);
        let (id, created) = self.register_control(
            source_node,
            context_hash,
            path_hash,
            in_ad_seed,
            kind,
            label,
            metadata,
            range,
        );
        if created {
            self.builder
                .insert_input_control(path, id, raw_label.to_owned());
        }
        created
    }

    /// Registers an output widget (bargraph) and places its UI leaf under
    /// `path` when the control is new. Returns whether a leaf was placed.
    #[allow(clippy::too_many_arguments)]
    fn output_control(
        &mut self,
        source_node: BoxId,
        path: &[UiGroupSpec],
        context_hash: u64,
        path_hash: u64,
        in_ad_seed: bool,
        kind: ControlKind,
        raw_label: &str,
        range: Option<ControlRange>,
    ) -> bool {
        let (label, metadata) = split_label_metadata(raw_label);
        let (id, created) = self.register_control(
            source_node,
            context_hash,
            path_hash,
            in_ad_seed,
            kind,
            label,
            metadata,
            range,
        );
        if created {
            self.output_leaves
                .insert(id, (path.to_vec(), raw_label.to_owned()));
            self.builder
                .insert_output_control(path, id, raw_label.to_owned());
        }
        created
    }

    /// Registers a soundfile control and places its UI leaf under `path` when
    /// the control is new. Returns whether a leaf was placed.
    fn soundfile(
        &mut self,
        source_node: BoxId,
        path: &[UiGroupSpec],
        context_hash: u64,
        path_hash: u64,
        in_ad_seed: bool,
        raw_label: &str,
    ) -> bool {
        let (label, metadata) = split_label_metadata(raw_label);
        let (id, created) = self.register_control(
            source_node,
            context_hash,
            path_hash,
            in_ad_seed,
            ControlKind::Soundfile,
            label,
            metadata,
            None,
        );
        if created {
            self.builder
                .insert_soundfile(path, id, raw_label.to_owned());
        }
        created
    }
}

/// The root wrapped around several top-level items. Its raw label is empty:
/// the C++ compiler's root folder has no name of its own, so its `-uim` macro
/// paths start below it.
fn synthesize_ui_root_group(arena: &mut TreeArena, label: &str, children: &[TreeId]) -> TreeId {
    ui::UiBuilder::new(arena).group_with_raw_label(
        UiGroupKind::Vertical,
        label,
        "",
        &UiMetadata::new(),
        children,
    )
}

fn rewrite_root_group_label(
    arena: &mut TreeArena,
    root: TreeId,
    options: &PropagateUiOptions,
) -> TreeId {
    match match_ui(arena, root) {
        UiMatch::Group {
            kind,
            label,
            metadata,
            children,
            raw_label,
        } if label.is_empty() && !options.synthesized_root_label.is_empty() => {
            let raw_label = raw_label.to_owned();
            ui::UiBuilder::new(arena).group_with_raw_label(
                kind,
                &options.synthesized_root_label,
                &raw_label,
                &metadata,
                &children,
            )
        }
        _ => root,
    }
}

/// Final products of grouped-UI extraction before signal lowering resumes.
///
/// `control_ids` is the bridge from source widget box nodes to stable
/// [`ControlId`]s embedded later in signal UI leaves.
pub(crate) struct UiBuildOutput {
    pub(crate) program: UiProgram,
    pub(crate) control_ids: ControlIds,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UiCollectSummary {
    has_ui: bool,
    preserve_ancestor_chain: bool,
}

/// Builds the canonical grouped-UI artifact for one validated flat box tree.
///
/// The returned [`UiProgram`] is already normalized for later phases:
/// - widget pathname labels have been rebased against the explicit group stack
///   like C++ `normalizePath(...)`,
/// - inline label metadata has been extracted,
/// - the root group has been synthesized or renamed according to
///   [`PropagateUiOptions`],
/// - every referenced control has a stable dense [`ControlId`].
pub(crate) fn build_ui_program(
    source_arena: &TreeArena,
    box_tree: FlatBoxId,
    options: &PropagateUiOptions,
) -> UiBuildOutput {
    collect_ui_program(source_arena, box_tree).finish(options, &BargraphSplits::default())
}

/// The UI of `box_tree` before its bargraphs are known: the control ids a
/// propagation reads, and the program [`UiDraft::finish`] completes with the
/// bargraph controls that propagation split.
pub(crate) fn collect_ui_program(source_arena: &TreeArena, box_tree: FlatBoxId) -> UiDraft {
    let mut collector = UiCollector::new();
    let _ = collect_ui_nodes(source_arena, box_tree, &[], false, &mut collector);
    UiDraft { collector }
}

/// A grouped UI collected from the box, not yet finished.
pub(crate) struct UiDraft {
    collector: UiCollector,
}

impl UiDraft {
    /// The control id of every widget occurrence, by `(widget box, group
    /// context)`.
    pub(crate) fn control_ids(&self) -> &ControlIds {
        &self.collector.control_ids
    }

    /// A [`BargraphSplits`] allocating after the controls collected.
    pub(crate) fn bargraph_splits(&self) -> BargraphSplits {
        BargraphSplits::starting_at(
            ControlId::try_from(self.collector.controls.len())
                .expect("control registry index fits in u32"),
        )
    }

    /// The finished program, with one more control per split bargraph.
    pub(crate) fn finish(
        self,
        options: &PropagateUiOptions,
        splits: &BargraphSplits,
    ) -> UiBuildOutput {
        self.collector.finish(options, splits)
    }
}

/// The bargraph controls of one propagation, one per bargraph signal.
///
/// A bargraph box is a function of its input, so the same box can display
/// several signals: `process = hmeter, hmeter;` applies one `hbargraph` box
/// to each channel. The UI collected from the box has one control for it (a
/// widget box in one group context is one control), and both signals would
/// write the same zone, the second channel's level overwriting the first.
///
/// # Source provenance (C++)
/// A C++ bargraph signal, `sigHBargraph(path, min, max, x)`
/// (`compiler/signals/signals.cpp`), carries its input, and the interface
/// gets one widget per bargraph signal compiled
/// (`InstructionsCompiler::generateHBargraph` calls `fUITree.addUIWidget`,
/// `compiler/generator/instructions_compiler.cpp`): two inputs, two widgets,
/// two zones. Here the first input a bargraph control is propagated with
/// keeps the control; each other input gets a control of its own, a copy of
/// it allocated after the collected ones, whose leaf is placed with the
/// original's path and order key, after it.
///
/// Inputs are compared as propagated (De Bruijn recursion, before
/// simplification), C++ compares them after simplification: two inputs that
/// only simplification makes equal stay two bargraphs here.
#[derive(Debug)]
pub(crate) struct BargraphSplits {
    next: ControlId,
    /// The input the control was first propagated with.
    first_input: AHashMap<ControlId, SigId>,
    /// The control each other input got.
    split: AHashMap<(ControlId, SigId), ControlId>,
    /// `(original, split)` in allocation order.
    added: Vec<(ControlId, ControlId)>,
}

impl Default for BargraphSplits {
    fn default() -> Self {
        Self::starting_at(0)
    }
}

impl BargraphSplits {
    fn starting_at(next: ControlId) -> Self {
        Self {
            next,
            first_input: AHashMap::new(),
            split: AHashMap::new(),
            added: Vec::new(),
        }
    }

    /// The control of the bargraph `control` displaying `input`.
    pub(crate) fn control_for(&mut self, control: ControlId, input: SigId) -> ControlId {
        let first = *self.first_input.entry(control).or_insert(input);
        if first == input {
            return control;
        }
        *self.split.entry((control, input)).or_insert_with(|| {
            let id = self.next;
            self.next = id
                .checked_add(1)
                .expect("control registry index fits in u32");
            self.added.push((control, id));
            id
        })
    }
}

/// Collects grouped UI nodes reachable from one validated flat box subtree.
///
/// Traversal follows the same semantic source tree used for DSP propagation,
/// but only UI-bearing families contribute concrete UI nodes:
/// widgets, bargraphs, soundfiles, and grouping wrappers. Composition-only DSP
/// nodes recurse structurally in deterministic source order.
///
/// Parity/adaptation note:
/// - widget labels still follow current C++ pathname rebasing,
/// - Rust additionally allows relative navigation on explicit group labels,
/// - placeholder explicit groups are kept only when their subtree contributes
///   UI or when a rebased explicit descendant needs the ancestor chain to stay
///   visible.
fn collect_ui_nodes(
    source_arena: &TreeArena,
    box_tree: FlatBoxId,
    current_groups: &[UiGroupPathSegment],
    in_ad_seed: bool,
    collector: &mut UiCollector,
) -> UiCollectSummary {
    // DAG deduplication: the flat box tree after `eval` is a structural DAG —
    // the same arena node (e.g. a slider passed as a function argument) can be
    // reached from multiple composition paths.  The cache key includes the
    // group-path hash so that the same structural widget appearing under different
    // UI group contexts is processed once per context rather than only once total.
    let context_hash = group_path_hash(current_groups);
    if let Some(&cached) = collector.visited.get(&(box_tree, context_hash)) {
        return cached;
    }

    let kind = flat_node_kind(source_arena, box_tree).expect("validated flat box must decode");
    let result = match kind {
        FlatNodeKind::Button => {
            let BoxMatch::Button(label) = match_box(source_arena, box_tree.as_tree_id()) else {
                unreachable!("flat button node must decode to BoxMatch::Button")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.input_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::Button,
                &normalized.raw_label,
                None,
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::Checkbox => {
            let BoxMatch::Checkbox(label) = match_box(source_arena, box_tree.as_tree_id()) else {
                unreachable!("flat checkbox node must decode to BoxMatch::Checkbox")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.input_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::Checkbox,
                &normalized.raw_label,
                None,
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::VSlider => {
            let BoxMatch::VSlider(label, init, min, max, step) =
                match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat vslider node must decode to BoxMatch::VSlider")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.input_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::VSlider,
                &normalized.raw_label,
                Some(ControlRange {
                    init: decode_box_scalar(source_arena, init),
                    min: decode_box_scalar(source_arena, min),
                    max: decode_box_scalar(source_arena, max),
                    step: decode_box_scalar(source_arena, step),
                }),
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::HSlider => {
            let BoxMatch::HSlider(label, init, min, max, step) =
                match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat hslider node must decode to BoxMatch::HSlider")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.input_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::HSlider,
                &normalized.raw_label,
                Some(ControlRange {
                    init: decode_box_scalar(source_arena, init),
                    min: decode_box_scalar(source_arena, min),
                    max: decode_box_scalar(source_arena, max),
                    step: decode_box_scalar(source_arena, step),
                }),
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::NumEntry => {
            let BoxMatch::NumEntry(label, init, min, max, step) =
                match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat numentry node must decode to BoxMatch::NumEntry")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.input_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::NumEntry,
                &normalized.raw_label,
                Some(ControlRange {
                    init: decode_box_scalar(source_arena, init),
                    min: decode_box_scalar(source_arena, min),
                    max: decode_box_scalar(source_arena, max),
                    step: decode_box_scalar(source_arena, step),
                }),
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::VBargraph => {
            let BoxMatch::VBargraph(label, min, max) =
                match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat vbargraph node must decode to BoxMatch::VBargraph")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.output_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::VBargraph,
                &normalized.raw_label,
                Some(ControlRange {
                    init: 0.0,
                    min: decode_box_scalar(source_arena, min),
                    max: decode_box_scalar(source_arena, max),
                    step: 0.0,
                }),
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::HBargraph => {
            let BoxMatch::HBargraph(label, min, max) =
                match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat hbargraph node must decode to BoxMatch::HBargraph")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.output_control(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                ControlKind::HBargraph,
                &normalized.raw_label,
                Some(ControlRange {
                    init: 0.0,
                    min: decode_box_scalar(source_arena, min),
                    max: decode_box_scalar(source_arena, max),
                    step: 0.0,
                }),
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::Soundfile => {
            let BoxMatch::Soundfile(label, _) = match_box(source_arena, box_tree.as_tree_id())
            else {
                unreachable!("flat soundfile node must decode to BoxMatch::Soundfile")
            };
            let normalized =
                normalize_widget_label_path(&decode_box_label(source_arena, label), current_groups);
            let path = canonical_group_path(&normalized.groups);
            let placed = collector.soundfile(
                box_tree.as_tree_id(),
                &path,
                context_hash,
                group_path_hash(&normalized.groups),
                in_ad_seed,
                &normalized.raw_label,
            );
            UiCollectSummary {
                has_ui: placed,
                preserve_ancestor_chain: false,
            }
        }
        FlatNodeKind::VGroup { body } => collect_group_ui(
            source_arena,
            body,
            current_groups,
            in_ad_seed,
            collector,
            UiGroupKind::Vertical,
            box_tree.as_tree_id(),
        ),
        FlatNodeKind::HGroup { body } => collect_group_ui(
            source_arena,
            body,
            current_groups,
            in_ad_seed,
            collector,
            UiGroupKind::Horizontal,
            box_tree.as_tree_id(),
        ),
        FlatNodeKind::TGroup { body } => collect_group_ui(
            source_arena,
            body,
            current_groups,
            in_ad_seed,
            collector,
            UiGroupKind::Tab,
            box_tree.as_tree_id(),
        ),
        FlatNodeKind::ForwardAD { body, seed } => {
            let body_s =
                collect_ui_nodes(source_arena, body, current_groups, in_ad_seed, collector);
            // Differentiation seeds are global parameters whose UI position is
            // independent of any group that wraps the surrounding `fad(…)` call.
            // Visiting with an empty context ensures that subsequent references to
            // the same seed node (e.g. in the Rec feedback branch) hit the cache
            // rather than being registered as duplicate controls. The seed flag
            // lets re-references of body widgets alias to their primary control,
            // whose single UI leaf stays where the body placed it (see
            // `register_control`); only a seed the body never reads is placed
            // here, at the root.
            let seed_s = collect_ui_nodes(source_arena, seed, &[], true, collector);
            UiCollectSummary {
                has_ui: body_s.has_ui || seed_s.has_ui,
                preserve_ancestor_chain: body_s.preserve_ancestor_chain
                    || seed_s.preserve_ancestor_chain,
            }
        }
        FlatNodeKind::ReverseAD { body, seeds } => {
            let body_s =
                collect_ui_nodes(source_arena, body, current_groups, in_ad_seed, collector);
            // Same rationale as ForwardAD: seed parameters are registered without
            // the surrounding group context so later references can find them.
            let seeds_s = collect_ui_nodes(source_arena, seeds, &[], true, collector);
            UiCollectSummary {
                has_ui: body_s.has_ui || seeds_s.has_ui,
                preserve_ancestor_chain: body_s.preserve_ancestor_chain
                    || seeds_s.preserve_ancestor_chain,
            }
        }
        FlatNodeKind::Symbolic { body }
        | FlatNodeKind::Metadata { body }
        | FlatNodeKind::Ondemand(body)
        | FlatNodeKind::Upsampling(body)
        | FlatNodeKind::Downsampling(body) => {
            collect_ui_nodes(source_arena, body, current_groups, in_ad_seed, collector)
        }
        FlatNodeKind::Seq(left, right)
        | FlatNodeKind::Par(left, right)
        | FlatNodeKind::Split(left, right)
        | FlatNodeKind::Merge(left, right)
        | FlatNodeKind::Rec(left, right) => {
            let left_summary =
                collect_ui_nodes(source_arena, left, current_groups, in_ad_seed, collector);
            let right_summary =
                collect_ui_nodes(source_arena, right, current_groups, in_ad_seed, collector);
            UiCollectSummary {
                has_ui: left_summary.has_ui || right_summary.has_ui,
                preserve_ancestor_chain: left_summary.preserve_ancestor_chain
                    || right_summary.preserve_ancestor_chain,
            }
        }
        FlatNodeKind::Int
        | FlatNodeKind::Real
        | FlatNodeKind::Wire
        | FlatNodeKind::Cut
        | FlatNodeKind::Slot
        | FlatNodeKind::Prim1
        | FlatNodeKind::Prim2
        | FlatNodeKind::Prim3
        | FlatNodeKind::Prim4
        | FlatNodeKind::Prim5
        | FlatNodeKind::SerializeOut
        | FlatNodeKind::FFun
        | FlatNodeKind::NFFun
        | FlatNodeKind::FConst
        | FlatNodeKind::FVar
        | FlatNodeKind::Waveform
        | FlatNodeKind::Environment
        | FlatNodeKind::Route
        | FlatNodeKind::Inputs
        | FlatNodeKind::Outputs => UiCollectSummary::default(),
    };
    collector.visited.insert((box_tree, context_hash), result);
    result
}

fn collect_group_ui(
    source_arena: &TreeArena,
    body: FlatBoxId,
    current_groups: &[UiGroupPathSegment],
    in_ad_seed: bool,
    collector: &mut UiCollector,
    kind: UiGroupKind,
    group_node: BoxId,
) -> UiCollectSummary {
    let label = match match_box(source_arena, group_node) {
        BoxMatch::VGroup(label, _) | BoxMatch::HGroup(label, _) | BoxMatch::TGroup(label, _) => {
            decode_box_label(source_arena, label)
        }
        _ => unreachable!("flat group node must decode to a group box"),
    };
    let normalized = normalize_group_label_navigation(&label, current_groups, kind);
    let mut nested_groups = normalized.parent_groups;
    nested_groups.push(normalized.group);

    let path = canonical_group_path(&nested_groups);
    let terminal_preexisting = collector.builder.find_group_path(&path);
    let terminal = collector
        .builder
        .ensure_group_path(&path)
        .expect("explicit group path must yield a terminal group");

    let summary = collect_ui_nodes(source_arena, body, &nested_groups, in_ad_seed, collector);
    let keep_group =
        collector.builder.group_has_children(terminal) || summary.preserve_ancestor_chain;
    if !keep_group && terminal_preexisting.is_none() {
        let removed = collector.builder.remove_group_if_empty(terminal);
        debug_assert!(
            removed,
            "fresh explicit group placeholder should be removable"
        );
    }

    UiCollectSummary {
        has_ui: summary.has_ui,
        preserve_ancestor_chain: keep_group,
    }
}

/// Converts one raw explicit-group stack into its canonical stored UI path.
///
/// Metadata extraction happens after pathname normalization so segments such as
/// `../gain [style:knob]` first rebase to the correct group and only then split
/// the final widget label and group metadata.
fn canonical_group_path(path: &[UiGroupPathSegment]) -> Vec<UiGroupSpec> {
    path.iter().map(canonicalize_group_spec).collect()
}

pub(crate) fn decode_box_label(arena: &TreeArena, node: BoxId) -> String {
    if let BoxMatch::Ident(value) = match_box(arena, node) {
        return value.to_string();
    }
    match arena.kind(node) {
        Some(NodeKind::StringLiteral(value)) | Some(NodeKind::Symbol(value)) => value.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn decode_box_scalar(arena: &TreeArena, node: BoxId) -> f64 {
    match match_box(arena, node) {
        BoxMatch::Int(value) => f64::from(value),
        BoxMatch::Real(value) => value,
        _ => 0.0,
    }
}
