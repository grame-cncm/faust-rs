//! From the signals of one box to signals of the context, and back to those of
//! one program.
//!
//! In C++ a signal is complete: a UI signal holds its label and its groups, a
//! clocked one the environment of its clock. Here both hold a number, in tables
//! that a propagation returns with its signals. The Box and Signal APIs have one
//! table of each in the shared context, so that signals of several origins can
//! be combined: [`adopt_signals`] gives the signals of a box the numbers they
//! have there, and [`program_clocks`] numbers the clock domains that some signals
//! use for their compilation.

use std::collections::{BTreeMap, HashMap, HashSet};

use propagate::{ClockDomain, ClockDomainId, ClockDomainKind, ClockDomainTable, PropagateOutput};
use signals::{SigId, SigMatch, match_sig};
use tlib::TreeId;
use tree_ffi::{FfiClockDomain, FfiClockKind, FfiTreeContext as BoxContext};

use crate::controls::adopt_controls;

/// The output signals of a box, with the controls and the clock domains of the
/// context.
pub(crate) fn adopt_signals(
    ctx: &mut BoxContext,
    box_id: TreeId,
    propagated: PropagateOutput,
) -> Vec<SigId> {
    let controls = adopt_controls(ctx, &propagated.ui);
    let first = ctx.first_clock_domain(box_id);
    let mut copies = HashMap::new();
    let mut adopt = |ctx: &mut BoxContext, signal| {
        copy_signal(ctx, signal, &mut copies, |ctx, id, children| {
            if let SigMatch::ClockEnvToken(domain) = match_sig(&ctx.arena, id) {
                children[0] = ctx.arena.int(i64::from(first + domain));
            }
            controls.renumber(ctx, id, children);
        })
    };
    let signals = propagated
        .signals
        .iter()
        .map(|signal| adopt(ctx, *signal))
        .collect();
    let domains = propagated
        .clock_domains
        .iter()
        .map(|(_, domain)| FfiClockDomain {
            parent: domain.parent.map(|parent| first + parent.as_u32()),
            kind: match domain.kind {
                ClockDomainKind::OnDemand => FfiClockKind::OnDemand,
                ClockDomainKind::Upsampling => FfiClockKind::Upsampling,
                ClockDomainKind::Downsampling => FfiClockKind::Downsampling,
            },
            clock: adopt(ctx, domain.clock),
            wrapper: domain.wrapper_box,
            inputs: domain.inputs.iter().map(|x| adopt(ctx, *x)).collect(),
        })
        .collect();
    ctx.add_clock_domains(box_id, domains);
    signals
}

/// The clock domains that `signals` use, and the signals with the numbers they
/// have in that table. The lowering to FIR wants no other domain in it.
pub(crate) fn program_clocks(
    ctx: &mut BoxContext,
    signals: Vec<SigId>,
) -> (Vec<SigId>, ClockDomainTable) {
    let mut used = BTreeMap::new();
    let (mut stack, mut seen) = (signals.clone(), HashSet::new());
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let SigMatch::ClockEnvToken(domain) = match_sig(&ctx.arena, id) {
            let mut domain = Some(domain);
            while let Some((number, known)) = domain.and_then(|n| Some((n, ctx.clock_domain(n)?))) {
                domain = known.parent;
                used.insert(number, known.clone());
            }
        }
        stack.extend(ctx.arena.children(id).unwrap_or_default());
    }
    let mut table = ClockDomainTable::new();
    if used.is_empty() {
        return (signals, table);
    }
    // A domain comes after its parent in both tables.
    let numbers: HashMap<u32, u32> = used.keys().copied().zip(0..).collect();
    let mut copies = HashMap::new();
    let mut renumber = |ctx: &mut BoxContext, signal| {
        copy_signal(ctx, signal, &mut copies, |ctx, id, children| {
            if let SigMatch::ClockEnvToken(domain) = match_sig(&ctx.arena, id)
                && let Some(number) = numbers.get(&domain)
            {
                children[0] = ctx.arena.int(i64::from(*number));
            }
        })
    };
    let mut ids: Vec<ClockDomainId> = Vec::with_capacity(used.len());
    for domain in used.into_values() {
        let parent = domain.parent.and_then(|parent| numbers.get(&parent));
        let id = table.alloc(ClockDomain {
            parent: parent.map(|parent| ids[*parent as usize]),
            kind: match domain.kind {
                FfiClockKind::OnDemand => ClockDomainKind::OnDemand,
                FfiClockKind::Upsampling => ClockDomainKind::Upsampling,
                FfiClockKind::Downsampling => ClockDomainKind::Downsampling,
            },
            clock: renumber(ctx, domain.clock),
            wrapper_box: domain.wrapper,
            inputs: domain.inputs.iter().map(|x| renumber(ctx, *x)).collect(),
        });
        ids.push(id);
    }
    let signals = signals
        .into_iter()
        .map(|signal| renumber(ctx, signal))
        .collect();
    (signals, table)
}

/// Copies a signal, whose nodes `change` may give other children. The traversal
/// keeps its own stack: signals may be thousands of nodes deep.
fn copy_signal(
    ctx: &mut BoxContext,
    root: SigId,
    done: &mut HashMap<SigId, SigId>,
    change: impl Fn(&mut BoxContext, SigId, &mut [SigId]),
) -> SigId {
    let mut stack = vec![root];
    let mut open = HashSet::new();
    while let Some(&id) = stack.last() {
        if done.contains_key(&id) {
            stack.pop();
            continue;
        }
        let Some(node) = ctx.arena.node(id).cloned() else {
            done.insert(id, id);
            continue;
        };
        let children = node.children.as_slice();
        if open.insert(id) {
            stack.extend(children.iter().filter(|child| !done.contains_key(child)));
            continue;
        }
        let mut copies: Vec<SigId> = children.iter().map(|child| done[child]).collect();
        change(ctx, id, &mut copies);
        let copy = if copies == children {
            id
        } else {
            ctx.arena.intern(node.kind, &copies)
        };
        done.insert(id, copy);
        stack.pop();
    }
    done[&root]
}
