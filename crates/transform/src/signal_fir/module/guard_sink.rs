//! Stateless sample-rate inputs of a guarded block, computed in the block.
//!
//! A `TempVar` source belongs to an ancestor clock domain, so the schedule
//! lowers it in that domain's region. A single-use source stays an inline
//! expression, evaluated where the guard reads it; a *shared* one is
//! materialized at its schedule position (`materialize_scheduled_sample`),
//! before the guard, and is then computed at every tick of the outer domain
//! although only the block reads it. C++ `generateOD` has the same behaviour:
//! the shared input is a cached `fTemp` of the enclosing loop.
//!
//! This pass finds the pure sample-rate signals whose every use is inside one
//! guarded block and gives them that block's domain. The schedule skips them
//! ([`SignalToFirLower::is_sunk_in_guard`]) and their first use in the block
//! lowers them there, in the block's region and cache scope
//! ([`SignalToFirLower::sunk_guard_depth`]).
//!
//! # Why the value is the same
//! - Only pure operations move ([`is_pure_operation`]). Delays, recursions,
//!   tables, foreign calls, bargraphs and clocked nodes keep their position,
//!   so all state advances at the same ticks as before.
//! - What a moved expression reads is unchanged between its schedule position
//!   and the guard: delay, recursion and waveform state advances in the
//!   `post_output` and `sample_end` phases, after every guard of the region,
//!   and a table read lowers its table write before itself.
//! - A foreign call has no declared purity (`hgraph`, "Effect orientation").
//!   One that a shared moved signal reads inline would follow it into the
//!   guard and be called less often; it is materialized at its own position
//!   instead ([`GuardSinks::pinned_calls`]).
//!
//! A placement that turns out not to be usable (the block is not open) falls
//! back to the ordinary lowering; a pure value lowered in two regions costs
//! time, not correctness.
//!
//! # Scope
//! A move only crosses `if`-shaped guards (boolean `ondemand`,
//! `downsampling`). A counted block (integer `ondemand`, `upsampling`) can run
//! several times per outer tick, so a value is never moved into one. Scalar
//! scheduled lowering only: vector mode and programs with reverse-time outputs
//! are unchanged.

use std::collections::{HashMap, HashSet};

use ahash::AHashMap;
use propagate::{ClockDomainId, ClockDomainTable};
use signals::{SigId, SigMatch, match_sig};
use sigtype::Variability;

use super::SignalToFirLower;
use super::clocked::GuardShape;
use crate::clk_env::{ClkEnv, is_ancestor_clk_env};

/// Placement decisions of this pass (empty when nothing moves).
#[derive(Default)]
pub(super) struct GuardSinks {
    /// Pure signal → domain of the guarded block that computes it.
    domains: HashMap<SigId, ClockDomainId>,
    /// Foreign calls read by a moved shared signal, materialized at their own
    /// schedule position so that they are called as often as before.
    pinned_calls: HashSet<SigId>,
}

/// How a node is reached: as code of a guarded payload, which is lowered in
/// the block whatever its own domain, or as an ordinary signal, which is
/// lowered in the region of its own domain.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    Payload,
    Ordinary,
}

/// What is known of the uses of one node; every field only grows (or moves
/// towards the root of the domain tree), so the traversal terminates.
struct Uses {
    /// Innermost domain that encloses every use.
    enclosing: ClkEnv,
    payload: bool,
    ordinary: bool,
}

/// `true` for the operations whose value depends on their operands only and
/// whose evaluation has no effect. `TempVar` and `Clocked` pass their operand
/// through; those of an outer block's input can feed a nested block.
fn is_pure_operation(node: &SigMatch<'_>) -> bool {
    matches!(
        node,
        SigMatch::TempVar(_)
            | SigMatch::Clocked(..)
            | SigMatch::IntCast(_)
            | SigMatch::BitCast(_)
            | SigMatch::FloatCast(_)
            | SigMatch::Select2(..)
            | SigMatch::BinOp(..)
            | SigMatch::Pow(..)
            | SigMatch::Min(..)
            | SigMatch::Max(..)
            | SigMatch::Acos(_)
            | SigMatch::Asin(_)
            | SigMatch::Atan(_)
            | SigMatch::Atan2(..)
            | SigMatch::Cos(_)
            | SigMatch::Sin(_)
            | SigMatch::Tan(_)
            | SigMatch::Exp(_)
            | SigMatch::Exp10(_)
            | SigMatch::Log(_)
            | SigMatch::Log10(_)
            | SigMatch::Sqrt(_)
            | SigMatch::Abs(_)
            | SigMatch::Fmod(..)
            | SigMatch::Remainder(..)
            | SigMatch::Floor(_)
            | SigMatch::Ceil(_)
            | SigMatch::Rint(_)
            | SigMatch::Round(_)
    )
}

/// Innermost domain that encloses both `a` and `b`.
fn common_enclosing(domains: &ClockDomainTable, a: ClkEnv, b: ClkEnv) -> ClkEnv {
    let mut cursor = a;
    while !is_ancestor_clk_env(domains, cursor, b) {
        cursor = cursor
            .and_then(|id| domains.get(id))
            .and_then(|domain| domain.parent);
    }
    cursor
}

impl SignalToFirLower<'_> {
    /// Computes [`GuardSinks`] for the program rooted at `roots`. Requires
    /// `clocked` and `scalar_schedule`; called once, before any lowering.
    pub(super) fn prepare_guard_sinks(&mut self, roots: &[SigId]) {
        let Some(clocked) = self.clocked.as_ref() else {
            return;
        };
        let domains = clocked.domains;
        let mut uses: AHashMap<SigId, Uses> = AHashMap::new();
        let mut counted: HashSet<ClockDomainId> = HashSet::new();
        let mut pending: Vec<(SigId, ClkEnv, Reach)> =
            roots.iter().map(|&r| (r, None, Reach::Ordinary)).collect();

        while let Some((sig, region, reach)) = pending.pop() {
            let entry = uses.entry(sig);
            let first = matches!(entry, std::collections::hash_map::Entry::Vacant(_));
            let state = entry.or_insert(Uses {
                enclosing: region,
                payload: false,
                ordinary: false,
            });
            let enclosing = common_enclosing(domains, state.enclosing, region);
            let flag = match reach {
                Reach::Payload => &mut state.payload,
                Reach::Ordinary => &mut state.ordinary,
            };
            let new_reach = !std::mem::replace(flag, true);
            if !first && !new_reach && enclosing == state.enclosing {
                continue;
            }
            state.enclosing = enclosing;
            let (payload, ordinary) = (state.payload, state.ordinary);
            let reaches = [(payload, Reach::Payload), (ordinary, Reach::Ordinary)]
                .into_iter()
                .filter_map(|(reached, reach)| reached.then_some(reach));

            let node = match_sig(self.arena, sig);
            // Region that evaluates the operands of `sig`: the block of its
            // uses, and the region of its own domain when the schedule lowers
            // it there. It does so for every node but the ones this pass moves
            // and the payload code of the top-level graph
            // (`lower_scheduled_graph`).
            let movable =
                is_pure_operation(&node) && self.variability_of(sig) == Some(Variability::Samp);
            let at = match clocked.envs.env(sig) {
                Some(env) if !movable && (ordinary || env.is_some()) => {
                    common_enclosing(domains, enclosing, env)
                }
                _ => enclosing,
            };

            match node {
                SigMatch::OnDemand(_) | SigMatch::Upsampling(_) | SigMatch::Downsampling(_) => {
                    // A malformed wrapper is reported by its own lowering.
                    let Ok((holds, clock, domain, kind)) = self.decode_clocked_wrapper(sig) else {
                        return;
                    };
                    let clock_is_int = self.is_int_signal(clock);
                    if !matches!(
                        self.select_guard_shape(kind, clock, clock_is_int),
                        Ok(GuardShape::BoolIf | GuardShape::DsModulo)
                    ) {
                        counted.insert(domain);
                    }
                    let parent = domains.get(domain).and_then(|d| d.parent);
                    let clock_region = common_enclosing(domains, at, parent);
                    pending.extend(reaches.map(|reach| (clock, clock_region, reach)));
                    for hold in holds {
                        let value = match match_sig(self.arena, hold) {
                            SigMatch::PermVar(value) => value,
                            _ => hold,
                        };
                        let value = match match_sig(self.arena, value) {
                            SigMatch::Clocked(_, value) => value,
                            _ => value,
                        };
                        pending.push((value, Some(domain), Reach::Payload));
                    }
                }
                // The read of a hold field: its value is reached through the
                // wrapper that writes it.
                SigMatch::PermVar(_) => {}
                SigMatch::TempVar(source) => pending.push((source, at, Reach::Ordinary)),
                // The reverse sweep uses forward subexpressions that have no
                // edge in the signal graph: nothing below moves.
                SigMatch::BlockReverseAD { .. } | SigMatch::ReverseTimeRec(_) => {
                    for &child in self.arena.children(sig).unwrap_or(&[]) {
                        pending.push((child, None, Reach::Payload));
                    }
                }
                _ => {
                    for &child in self.arena.children(sig).unwrap_or(&[]) {
                        pending.extend(reaches.clone().map(|reach| (child, at, reach)));
                    }
                }
            }
        }

        let mut sinks = GuardSinks::default();
        for (&sig, state) in &uses {
            // Payload code of the top-level domain is not scheduled there.
            if (!state.ordinary && clocked.envs.env(sig) == Some(None))
                || self.variability_of(sig) != Some(Variability::Samp)
                || !is_pure_operation(&match_sig(self.arena, sig))
            {
                continue;
            }
            let Some(own) = clocked.envs.env(sig) else {
                continue;
            };
            if let Some(domain) = sink_domain(domains, &counted, own, state.enclosing) {
                sinks.domains.insert(sig, domain);
            }
        }
        // An unshared source is evaluated inline by its only reader, in the
        // guard already: without a shared one there is nothing to move.
        let shared: Vec<SigId> = sinks
            .domains
            .keys()
            .copied()
            .filter(|&sig| self.is_shared_signal(sig))
            .collect();
        if shared.is_empty() {
            return;
        }
        sinks.pinned_calls = self.foreign_calls_read_inline(shared);
        self.guard_sinks = sinks;
    }

    /// Foreign calls that the inline expressions of `roots` may contain. The
    /// walk stops at the nodes whose value is read back from storage.
    fn foreign_calls_read_inline(&self, roots: Vec<SigId>) -> HashSet<SigId> {
        let mut calls = HashSet::new();
        let mut visited = HashSet::new();
        let mut pending = roots;
        while let Some(sig) = pending.pop() {
            if !visited.insert(sig) {
                continue;
            }
            match match_sig(self.arena, sig) {
                SigMatch::Delay1(_)
                | SigMatch::Delay(..)
                | SigMatch::Prefix(..)
                | SigMatch::Proj(..)
                | SigMatch::Seq(..)
                | SigMatch::PermVar(_) => {}
                node => {
                    if matches!(node, SigMatch::FFun(..)) {
                        calls.insert(sig);
                    }
                    pending.extend_from_slice(self.arena.children(sig).unwrap_or(&[]));
                }
            }
        }
        calls
    }

    /// Whether the schedule leaves `sig` to the guarded block that reads it.
    pub(super) fn is_sunk_in_guard(&self, sig: SigId) -> bool {
        self.guard_sinks.domains.contains_key(&sig)
    }

    /// Whether `sig` is a foreign call that must be stored at its own position.
    pub(super) fn is_pinned_call(&self, sig: SigId) -> bool {
        self.guard_sinks.pinned_calls.contains(&sig)
    }

    /// Depth of the open guarded block that computes the moved signal `sig`,
    /// when the append surface is in that block or in one nested in it.
    pub(super) fn sunk_guard_depth(&self, sig: SigId) -> Option<usize> {
        let domain = *self.guard_sinks.domains.get(&sig)?;
        let open = &self.clocked.as_ref()?.open_domains;
        let depth = open.iter().rposition(|&d| d == domain)? + 1;
        (depth <= self.regions.effective_depth()).then_some(depth)
    }
}

/// Deepest domain on the path from `own` (exclusive) to `enclosing`
/// (inclusive) that is reached through `if`-shaped guards only.
fn sink_domain(
    domains: &ClockDomainTable,
    counted: &HashSet<ClockDomainId>,
    own: ClkEnv,
    enclosing: ClkEnv,
) -> Option<ClockDomainId> {
    let mut target = None;
    let mut cursor = enclosing;
    while cursor != own {
        // The root is reached without meeting `own`: `own` does not enclose
        // the uses, and the ordinary lowering applies.
        let id = cursor?;
        if counted.contains(&id) {
            target = None;
        } else if target.is_none() {
            target = Some(id);
        }
        cursor = domains.get(id).and_then(|domain| domain.parent);
    }
    target
}
