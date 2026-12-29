//! Exact compilation-scoped memoization for Box-to-Signal propagation.
//!
//! C++ source provenance:
//! - `compiler/propagate/propagate.cpp`, where `propagate(...)` memoizes the
//!   exact tuple `(clockenv, slotenv, path, box, inputs)` and returns the cached signal
//!   list before entering `realPropagate(...)`.
//! - `compiler/tlib/tree.cpp`, whose hash-consed `Tree*` values make slot and
//!   path context identity pointer-sized.
//!
//! The Rust adaptation uses [`SlotEnvId`] and [`UiPathId`] for those canonical
//! context components. Zero-, one-, and two-signal buses are stored directly
//! in the key; larger buses are interned once per propagation run. A probe for
//! the overwhelmingly common small buses therefore neither allocates nor
//! clones an owned `Vec<SigId>`.
//!
//! Clocked wrappers (`ondemand`, upsampling, downsampling) are eligible since
//! 2026-09-18. A wrapper allocates one clock domain per propagation *miss*;
//! a hit replays the outputs of the first propagation, and with them the
//! domain they carry. That is the C++ semantics: `makeClockEnv` names a
//! domain by the tuple `(parent, slotenv, path, box, inputs)`, so the same
//! wrapper box reached again in the same context with the same inputs *is*
//! the same block, and the memo key holds exactly those components (the
//! parent domain through `PropagationModeKey`). Before this the gate refused
//! the whole root of any program mentioning a wrapper, and a box shared
//! between several wrappers was re-propagated once per reference: a
//! `rir.lib` network held by `op.on_change` under twenty `frame_sum`
//! ondemand blocks (one per EDR band) and a `fad` grew from 4 159 to
//! 141 050 signal nodes on its smallest instance, and the 21-tangent
//! program of `faust-diff-rir` took 17 minutes to compile against 39 s now
//! (`porting/journal/2026-09-18.md`).
//!
//! The C++ tuple is a tree of the signal graph: `deBruijn2Sym` converts the
//! `inputs` and `slotenv` it holds with the rest, and two domains are compared
//! once their recursions have names. A Rust domain id is fixed here, on the de
//! Bruijn form, where one block read at two depths of `~` has two spellings
//! and two blocks of sibling recursions can have one. A box that can allocate
//! an identity is therefore keyed on what its inputs *read*: their spelling
//! made independent of the depth, and the recursion they read
//! ([`PropagationModeKey::with_scope`], `engine::recursion_place`). The entry
//! keeps the depth it was made at and the engine shifts a replay by the
//! difference.
//!
//! Forward/reverse AD roots are eligible since 2026-09-16. Their only
//! propagation-time side effect is the pending forward-AD seed vector: a
//! `ForwardAD` box propagated under `suppress_fad` (the `ExpandAfterRec`
//! recursion mode) returns its primal outputs and appends its seeds to
//! `PropagateContext::pending_fad_seeds`, which the enclosing `Rec` drains.
//! Nothing reads that vector during propagation, so the seeds a call appends
//! are a pure function of its exact key; each entry therefore records that
//! delta next to its output bus and a hit replays it. Before this, any
//! program mentioning `fad` lost the memo for its **whole** root and every
//! shared box subtree was re-propagated once per reference: the seed of a
//! `fad` whose expression mentioned a large initial estimate cost seconds per
//! lane of that estimate (the string fixture of
//! `porting/optimizers-nonconvex-search-plan-2026-09-16-en.md`, phase N6).
//!
//! Provenance remains safe for eligible calls: the first miss
//! records every descendant `(signal, box)` derivation, and a later exact-key
//! hit can only replay the same canonical signals for the same Box nodes.
//! A 1,024-call warm-up keeps small DSPs on the allocation-free uncached path;
//! large traversals activate the table only after they have demonstrated enough
//! work to amortize its hashing and retained buses.
//!
//! Every post-warm-up call probes the table, exactly like the C++ wrapper —
//! including calls with an **empty slot environment**. A gate that skipped
//! those (added 2026-08-08 for `parametric_eq` bookkeeping cost) turned out to
//! bar the memo from the case it matters most for: a program written as
//! top-level definitions evaluates to a DAG of shared, slot-free subtrees, and
//! each reference re-propagated the whole subtree. On
//! `examples/SAM/virtualAnalog/virtualAnalog.dsp` (Faust C++ repository) the gate meant 7.5 M
//! propagation calls against ~8 600 for the C++ reference; removing it
//! (2026-08-30) cut the volume to 0.97 M and the propagation stage from
//! 1.49 s to 0.89 s, byte-identical output, with the budget basket flat to
//! slightly faster (`parametric_eq` included) — today's canonical
//! `SlotEnvId`/`UiPathId` keys and the bus interner make an unconditional
//! probe cheap enough that the 2026-08-08 concern no longer holds.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use signals::SigId;
use tlib::{TreeArena, TreeId};

use crate::clock_domain::ClockDomainId;
use crate::context_id::{RecScopeId, SlotEnvId, UiPathId};
use crate::{FlatBoxBuildError, FlatBoxId, FlatNodeKind, flat_node_kind};

pub(crate) const RESULT_MEMO_WARMUP_CALLS: u32 = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BusId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BusKey {
    Empty,
    One(SigId),
    Two(SigId, SigId),
    Many(BusId),
}

struct BusInterner {
    buses: Vec<Arc<[SigId]>>,
    interner: AHashMap<Arc<[SigId]>, BusId>,
}

impl Default for BusInterner {
    fn default() -> Self {
        Self {
            buses: Vec::new(),
            interner: AHashMap::new(),
        }
    }
}

impl BusInterner {
    fn key(&mut self, signals: &[SigId]) -> BusKey {
        match signals {
            [] => BusKey::Empty,
            [signal] => BusKey::One(*signal),
            [first, second] => BusKey::Two(*first, *second),
            many => {
                if let Some(id) = self.interner.get(many).copied() {
                    return BusKey::Many(id);
                }
                let signals: Arc<[SigId]> = Arc::from(many);
                let id = BusId(
                    u32::try_from(self.buses.len())
                        .expect("one propagation cannot intern more than u32::MAX large buses"),
                );
                self.buses.push(Arc::clone(&signals));
                self.interner.insert(signals, id);
                BusKey::Many(id)
            }
        }
    }

    fn materialize(&self, key: BusKey) -> Vec<SigId> {
        match key {
            BusKey::Empty => Vec::new(),
            BusKey::One(signal) => vec![signal],
            BusKey::Two(first, second) => vec![first, second],
            BusKey::Many(id) => self.buses[id.0 as usize].to_vec(),
        }
    }
}

/// Output-affecting mutable propagation state represented in an exact key.
///
/// Clocked roots are currently ineligible, but their fields remain part of
/// the key so enabling a side-effect replay protocol later cannot
/// accidentally alias nested rate contexts. `suppress_fad` is live: the same
/// `ForwardAD` box yields its expanded bundle at the top level and its primal
/// bus (plus a pending-seed delta) inside an `ExpandAfterRec` recursion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PropagationModeKey {
    clock_env: TreeId,
    clock_domain: Option<ClockDomainId>,
    suppress_fad: bool,
    scope: Option<RecScopeId>,
}

impl PropagationModeKey {
    pub(crate) const fn new(
        clock_env: TreeId,
        clock_domain: Option<ClockDomainId>,
        suppress_fad: bool,
    ) -> Self {
        Self {
            clock_env,
            clock_domain,
            suppress_fad,
            scope: None,
        }
    }

    /// The same mode for a box that can allocate a block identity, reached
    /// with inputs or slot bindings that read an enclosing recursion: `scope`
    /// is the innermost one they read. It stands for the ones around it too,
    /// since a recursion is propagated in one place. `None` for a box whose
    /// inputs are closed, or that allocates nothing: the outputs are then a
    /// function of the spelling of its inputs alone.
    pub(crate) const fn with_scope(self, scope: Option<RecScopeId>) -> Self {
        Self { scope, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PropagateResultKey {
    box_tree: FlatBoxId,
    slot_env: SlotEnvId,
    ui_path: UiPathId,
    mode: PropagationModeKey,
    inputs: BusKey,
}

/// Replayable outcome of one propagation call: its output bus and the
/// forward-AD seeds it appended to the pending vector (empty outside the
/// `ExpandAfterRec` recursion mode).
#[derive(Clone, Copy, Debug)]
struct ResultEntry {
    outputs: BusKey,
    pending_fad_seeds: BusKey,
    shift: i64,
}

/// One propagation result materialized from the table.
pub(crate) struct PropagateResultHit {
    pub(crate) outputs: Vec<SigId>,
    /// Seeds to append to `PropagateContext::pending_fad_seeds`, in the order
    /// the original call appended them.
    pub(crate) pending_fad_seeds: Vec<SigId>,
    /// How many de Bruijn levels the recorded call was below the place its
    /// key is written for (`engine::RecursionPlace::shift`).
    pub(crate) shift: i64,
}

/// One-run exact result table adapted from C++ `gGlobal->gResult2Memo`.
pub(crate) struct PropagateResultMemo {
    safe_root: bool,
    eligible_calls: u32,
    buses: BusInterner,
    entries: AHashMap<PropagateResultKey, ResultEntry>,
}

impl Default for PropagateResultMemo {
    fn default() -> Self {
        Self {
            safe_root: false,
            eligible_calls: 0,
            buses: BusInterner::default(),
            entries: AHashMap::new(),
        }
    }
}

impl PropagateResultMemo {
    /// Enables the table only after whole-root side-effect analysis succeeds.
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.safe_root = enabled;
    }

    /// Constructs an exact, allocation-free key for buses of at most two
    /// signals. Larger buses allocate only on their first interning miss.
    ///
    /// `allocates_identity` names the calls the warm-up must not skip: a
    /// clocked wrapper allocates a clock domain and an AD node allocates
    /// the twins of the blocks it augments, so two propagations of one of
    /// them in one context are two *instances* with separate state, not
    /// two spellings of one value. The C++ tuple identity makes them one
    /// whatever the program's size; skipping the memo during the warm-up
    /// made it depend on the size (2026-09-19: a `fad` referenced three
    /// times in a recursion body gave three expansions of one solver
    /// block, and the copies shared the original's state).
    pub(crate) fn key(
        &mut self,
        box_tree: FlatBoxId,
        slot_env: SlotEnvId,
        ui_path: UiPathId,
        mode: PropagationModeKey,
        inputs: &[SigId],
        allocates_identity: bool,
    ) -> Option<PropagateResultKey> {
        if !self.safe_root {
            return None;
        }
        self.eligible_calls = self.eligible_calls.saturating_add(1);
        if self.eligible_calls <= RESULT_MEMO_WARMUP_CALLS && !allocates_identity {
            return None;
        }
        Some(PropagateResultKey {
            box_tree,
            slot_env,
            ui_path,
            mode,
            inputs: self.buses.key(inputs),
        })
    }

    pub(crate) fn get(&self, key: PropagateResultKey) -> Option<PropagateResultHit> {
        self.entries
            .get(&key)
            .copied()
            .map(|entry| PropagateResultHit {
                outputs: self.buses.materialize(entry.outputs),
                pending_fad_seeds: self.buses.materialize(entry.pending_fad_seeds),
                shift: entry.shift,
            })
    }

    /// Records one call's outputs together with the forward-AD seeds it
    /// appended to the pending vector, so a later hit can replay both, and
    /// the `shift` of the place it was made at.
    pub(crate) fn insert(
        &mut self,
        key: PropagateResultKey,
        outputs: &[SigId],
        pending_fad_seeds: &[SigId],
        shift: i64,
    ) {
        let entry = ResultEntry {
            outputs: self.buses.key(outputs),
            pending_fad_seeds: self.buses.key(pending_fad_seeds),
            shift,
        };
        self.entries.insert(key, entry);
    }
}

/// Returns whether exact result replay is side-effect safe for the whole root.
///
/// A visited set makes the analysis linear in the shared flat Box DAG. No
/// node kind disqualifies a root today: forward and reverse AD record their
/// pending-seed delta per entry, and a clocked wrapper's domain is part of
/// the outputs a hit replays (same key, same block; see the module
/// documentation). The scan is kept so that a node kind with a side effect
/// that cannot be replayed has one place to say so, and so that a
/// malformed flat Box is reported before the memo is enabled.
pub(crate) fn result_memo_is_safe_root(
    arena: &TreeArena,
    root: FlatBoxId,
) -> Result<bool, FlatBoxBuildError> {
    let mut pending = vec![root];
    let mut visited = AHashSet::new();
    while let Some(node) = pending.pop() {
        if !visited.insert(node) {
            continue;
        }
        match flat_node_kind(arena, node)? {
            // A hit replays the clock domain allocated by the miss: the same
            // wrapper in the same context with the same inputs is the same
            // block, as in C++ (module documentation).
            FlatNodeKind::Ondemand(body)
            | FlatNodeKind::Upsampling(body)
            | FlatNodeKind::Downsampling(body) => pending.push(body),
            FlatNodeKind::ForwardAD { body, seed } => {
                pending.push(body);
                pending.push(seed);
            }
            FlatNodeKind::ReverseAD { body, seeds } => {
                pending.push(body);
                pending.push(seeds);
            }
            FlatNodeKind::Rec(left, right)
            | FlatNodeKind::Seq(left, right)
            | FlatNodeKind::Par(left, right)
            | FlatNodeKind::Split(left, right)
            | FlatNodeKind::Merge(left, right) => {
                pending.push(left);
                pending.push(right);
            }
            FlatNodeKind::Symbolic { body }
            | FlatNodeKind::Metadata { body }
            | FlatNodeKind::VGroup { body }
            | FlatNodeKind::HGroup { body }
            | FlatNodeKind::TGroup { body } => pending.push(body),
            _ => {}
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_id::{SlotEnv, UiPathContext};
    use boxes::BoxBuilder;
    use ui::{UiGroupKind, UiGroupPathSegment};

    #[test]
    fn small_bus_keys_are_exact_and_materialize_in_order() {
        let mut arena = TreeArena::new();
        let first = arena.int(1);
        let second = arena.int(2);
        let mut buses = BusInterner::default();

        let empty = buses.key(&[]);
        let one = buses.key(&[first]);
        let two = buses.key(&[first, second]);

        assert_eq!(buses.materialize(empty), Vec::<SigId>::new());
        assert_eq!(buses.materialize(one), vec![first]);
        assert_eq!(buses.materialize(two), vec![first, second]);
        assert!(buses.buses.is_empty());
    }

    #[test]
    fn large_equal_buses_receive_one_canonical_id() {
        let mut arena = TreeArena::new();
        let signals = [arena.int(1), arena.int(2), arena.int(3)];
        let mut buses = BusInterner::default();

        let first = buses.key(&signals);
        let second = buses.key(&signals);

        assert_eq!(first, second);
        assert_eq!(buses.materialize(first), signals);
        assert_eq!(buses.buses.len(), 1);
    }

    #[test]
    fn exact_key_distinguishes_slot_and_ui_contexts() {
        let mut arena = TreeArena::new();
        let raw_box = BoxBuilder::new(&mut arena).int(1);
        let box_tree = crate::try_build_flat_box(&arena, raw_box).expect("flat integer box");
        let signal = arena.int(2);
        let mut slots = SlotEnv::new();
        slots.push(arena.int(3), signal);
        let bound_slot = slots.id();
        slots.push(arena.int(4), signal);
        let nested_slot = slots.id();
        let mut ui = UiPathContext::new();
        let root_ui = ui.id();
        let saved_ui = ui.replace(vec![UiGroupPathSegment {
            kind: UiGroupKind::Horizontal,
            raw_label: "group".to_owned(),
        }]);
        let grouped_ui = ui.id();
        ui.restore(saved_ui);
        let mode = PropagationModeKey::new(arena.nil(), None, false);
        let mut memo = PropagateResultMemo::default();
        memo.set_enabled(true);

        for _ in 0..RESULT_MEMO_WARMUP_CALLS {
            assert!(
                memo.key(box_tree, bound_slot, root_ui, mode, &[signal], false)
                    .is_none()
            );
        }

        let root = memo
            .key(box_tree, bound_slot, root_ui, mode, &[signal], false)
            .expect("enabled key");
        let bound = memo
            .key(box_tree, nested_slot, root_ui, mode, &[signal], false)
            .expect("enabled key");
        let grouped = memo
            .key(box_tree, nested_slot, grouped_ui, mode, &[signal], false)
            .expect("enabled key");

        assert_ne!(root, bound);
        assert_ne!(root, grouped);
    }

    #[test]
    fn warmup_keeps_small_propagations_out_of_the_hash_table() {
        let mut arena = TreeArena::new();
        let raw_box = BoxBuilder::new(&mut arena).int(1);
        let box_tree = crate::try_build_flat_box(&arena, raw_box).expect("flat integer box");
        let mut slots = SlotEnv::new();
        let output = arena.int(42);
        slots.push(arena.int(3), output);
        let ui = UiPathContext::new();
        let mode = PropagationModeKey::new(arena.nil(), None, false);
        let mut memo = PropagateResultMemo::default();
        memo.set_enabled(true);

        for _ in 0..RESULT_MEMO_WARMUP_CALLS {
            assert!(
                memo.key(box_tree, slots.id(), ui.id(), mode, &[], false)
                    .is_none()
            );
        }
        assert!(memo.entries.is_empty());
        assert!(memo.buses.buses.is_empty());
        assert!(
            memo.key(box_tree, slots.id(), ui.id(), mode, &[], false)
                .is_some()
        );
    }

    #[test]
    fn root_safety_gate_admits_ad_and_clocked_wrappers() {
        let mut arena = TreeArena::new();
        let (plain, fad, rad, clocked, fad_over_clocked) = {
            let mut boxes = BoxBuilder::new(&mut arena);
            let wire = boxes.wire();
            let clocked = boxes.ondemand(wire);
            (
                wire,
                boxes.forward_ad(wire, wire),
                boxes.reverse_ad(wire, wire),
                clocked,
                boxes.forward_ad(clocked, wire),
            )
        };
        let plain = crate::try_build_flat_box(&arena, plain).expect("flat wire");
        let fad = crate::try_build_flat_box(&arena, fad).expect("flat FAD");
        let rad = crate::try_build_flat_box(&arena, rad).expect("flat RAD");
        let clocked = crate::try_build_flat_box(&arena, clocked).expect("flat clocked wrapper");
        let fad_over_clocked =
            crate::try_build_flat_box(&arena, fad_over_clocked).expect("flat FAD over clock");

        assert!(result_memo_is_safe_root(&arena, plain).expect("plain analysis"));
        assert!(result_memo_is_safe_root(&arena, fad).expect("FAD analysis"));
        assert!(result_memo_is_safe_root(&arena, rad).expect("RAD analysis"));
        assert!(
            result_memo_is_safe_root(&arena, clocked).expect("clock analysis"),
            "a clocked wrapper's domain is replayed with its outputs (same key, same block)"
        );
        assert!(
            result_memo_is_safe_root(&arena, fad_over_clocked).expect("FAD over clock analysis"),
            "the scan looks through AD nodes and a wrapper below one is admitted too"
        );
    }

    #[test]
    fn hit_replays_the_pending_fad_seed_delta() {
        let mut arena = TreeArena::new();
        let raw_box = BoxBuilder::new(&mut arena).int(1);
        let box_tree = crate::try_build_flat_box(&arena, raw_box).expect("flat integer box");
        let slots = SlotEnv::new();
        let ui = UiPathContext::new();
        let output = arena.int(42);
        let seed = arena.int(7);
        let suppressed = PropagationModeKey::new(arena.nil(), None, true);
        let expanded = PropagationModeKey::new(arena.nil(), None, false);
        let mut memo = PropagateResultMemo::default();
        memo.set_enabled(true);
        for _ in 0..RESULT_MEMO_WARMUP_CALLS {
            assert!(
                memo.key(box_tree, slots.id(), ui.id(), suppressed, &[], false)
                    .is_none()
            );
        }
        let key_suppressed = memo
            .key(box_tree, slots.id(), ui.id(), suppressed, &[], false)
            .expect("enabled key");
        let key_expanded = memo
            .key(box_tree, slots.id(), ui.id(), expanded, &[], false)
            .expect("enabled key");
        assert_ne!(key_suppressed, key_expanded);

        memo.insert(key_suppressed, &[output], &[seed], 0);
        memo.insert(key_expanded, &[output, seed], &[], 0);

        let hit = memo.get(key_suppressed).expect("suppressed entry");
        assert_eq!(hit.outputs, vec![output]);
        assert_eq!(hit.pending_fad_seeds, vec![seed]);
        let hit = memo.get(key_expanded).expect("expanded entry");
        assert_eq!(hit.outputs, vec![output, seed]);
        assert!(hit.pending_fad_seeds.is_empty());
    }

    #[test]
    fn identity_allocating_calls_are_memoised_during_the_warm_up() {
        let mut arena = TreeArena::new();
        let raw_box = BoxBuilder::new(&mut arena).int(1);
        let box_tree = crate::try_build_flat_box(&arena, raw_box).expect("flat integer box");
        let slots = SlotEnv::new();
        let ui = UiPathContext::new();
        let mode = PropagationModeKey::new(arena.nil(), None, false);
        let mut memo = PropagateResultMemo::default();
        memo.set_enabled(true);
        assert!(
            memo.key(box_tree, slots.id(), ui.id(), mode, &[], false)
                .is_none(),
            "a plain call waits for the warm-up"
        );
        assert!(
            memo.key(box_tree, slots.id(), ui.id(), mode, &[], true)
                .is_some(),
            "a call that allocates an identity is keyed from the first call"
        );
    }
}
