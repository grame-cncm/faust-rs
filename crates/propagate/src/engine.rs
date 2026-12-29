//! Operational box-to-signal propagation engine.
//!
//! The engine lowers validated flat boxes into signal trees while threading
//! slot bindings, recursion context, AD expansion state, and De Bruijn
//! placeholders. Public callers should use the APIs re-exported from `api`
//! rather than entering this module directly.

use super::*;
use crate::context_id::{RecScopeId, SlotEnv, SlotEnvId, UiPathContext};
use crate::forward_ad::min_free_level;
use crate::result_memo::{PropagateResultMemo, PropagationModeKey};

/// Propagates one box tree with an explicit slot environment.
///
/// Source provenance (C++):
/// - `compiler/propagate/propagate.cpp`
/// - `propagate(...)`
///
/// C++ threads a dedicated `slotenv` alongside the normal recursion so
/// `boxSymbolic(slot, body)` can bind the first input bus to `boxSlot(slot)`.
/// Rust keeps the same semantic mechanism in a compilation-scoped persistent
/// environment whose compact identity is canonical for equal binding chains.
///
/// This helper is also the point where Rust enforces the public
/// `propagate(...)` contract: callers may only enter `propagate_inner(...)`
/// through a path that has already checked both input and output bus widths.
pub(crate) fn propagate_in_slot_env(
    arena: &mut TreeArena,
    box_tree: FlatBoxId,
    inputs: &[SigId],
    ctx: &mut PropagateContext<'_>,
) -> Result<Vec<SigId>, PropagateError> {
    let profile_kind = if ctx.memo.profile.is_enabled() {
        Some(crate::profile::PropagateProfileKind::from_flat(
            flat_node_kind(arena, box_tree)?,
        ))
    } else {
        None
    };
    let profile_started = ctx.memo.profile.start();
    let profile_slot_bindings = ctx.slot_env.len();
    let arity = box_arity_typed(arena, box_tree, ctx.cache)?;
    if inputs.len() != arity.inputs {
        return Err(PropagateError::InputArityMismatch {
            node: box_tree.as_tree_id(),
            expected: arity.inputs,
            got: inputs.len(),
        });
    }
    // The pending forward-AD seed vector is write-only during propagation
    // (only the `Rec` arm drains it), so the seeds one call appends depend on
    // nothing but its exact key: each entry records that delta and a hit
    // replays it. See `result_memo` for why AD roots were ineligible before.
    // A call that allocates an identity (a clock domain, the twins of an
    // AD expansion) is memoised from the first call on: see `key`.
    // A recursion that contains a `fad` allocates identities too: its
    // expansion after the group (`RecFadMode::ExpandAfterRec`) runs the
    // forward-AD transform, which gives every clocked block it augments a
    // twin domain, outside the memo of the blocks themselves. Left to the
    // warm-up, a second reference to such a recursion — an output of the
    // descent fed to a clocked block written as `f ~ g`, whose body inlines
    // the descent's box — expanded it again: a second twin of the model and
    // a second step block for one learner (2026-09-21).
    // So does any recursion that contains a clocked block: the recursion is
    // part of the identity of the blocks that read it (`recursion_place`),
    // and a second propagation would be a second recursion.
    let contains_identity = contains_block_identity(arena, box_tree, ctx.cache)?;
    let allocates_identity = contains_identity
        && matches!(
            flat_node_kind(arena, box_tree)?,
            FlatNodeKind::Ondemand(_)
                | FlatNodeKind::Upsampling(_)
                | FlatNodeKind::Downsampling(_)
                | FlatNodeKind::ForwardAD { .. }
                | FlatNodeKind::ReverseAD { .. }
                | FlatNodeKind::Rec(..)
        );
    // A box reads the slot environment through its free slots alone, so its
    // outputs depend on their bindings and on nothing else in it: the key is
    // the environment restricted to them, the empty one for a closed box
    // (`flat::free_slots`, `SlotEnv::restricted_id`). The same definition
    // reached inside a `boxSymbolic` body, under bindings it does not read,
    // is then the propagation it already had outside; a program written as
    // `process(x, t) = ...` mentions its two inputs' slots everywhere and
    // was, on the full key, propagated once per body it was read in.
    let free = free_slots(arena, box_tree, &mut ctx.memo.free_slots)?;
    // `ma.SR` read in the body of an `upsampling` or a `downsampling` is
    // multiplied or divided by the clock of the block: an input that the box
    // does not name, of which the domain in the key says everything but the
    // depth it is read at.
    let rate_level =
        if ctx.clock_domain.is_some() && reads_sampling_rate(arena, box_tree, ctx.cache)? {
            rate_level(arena, ctx)
        } else {
            i64::MAX
        };
    let place = if contains_identity || rate_level != i64::MAX {
        recursion_place(arena, &free, inputs, rate_level, ctx)
    } else {
        None
    };
    let slot_env_key = match &place {
        Some(place) => place.slot_env,
        None if free.is_empty() => SlotEnvId::EMPTY,
        None => ctx
            .slot_env
            .restricted_id(&free)
            .unwrap_or_else(|| ctx.slot_env.id()),
    };
    let place_shift = place.as_ref().map_or(0, |place| place.shift);
    // `suppress_fad` changes the propagation of a `ForwardAD` box alone (its
    // primal outputs and its pending seeds); a box that contains none is the
    // same under either value, so the flag leaves its key. Without this the
    // target a loss reads inside a recursion (propagated under
    // `ExpandAfterRec`, the flag set) and the same target read outside were
    // two propagations, and a clocked target two blocks.
    let suppress_fad_key = ctx.suppress_fad && contains_forward_ad(arena, box_tree, ctx.cache)?;
    let result_key = ctx.memo.results.key(
        box_tree,
        slot_env_key,
        ctx.ui_path.id(),
        PropagationModeKey::new(ctx.clock_env, ctx.clock_domain, suppress_fad_key)
            .with_scope(place.as_ref().and_then(|place| place.scope)),
        place.as_ref().map_or(inputs, |place| &place.inputs),
        allocates_identity,
    );
    if let Some(key) = result_key {
        if let Some(hit) = ctx.memo.results.get(key) {
            // The recorded signals are written at the depth of the first
            // call: read here, their free references are `delta` binders
            // further (or nearer). The block keeps its domain, and the two
            // spellings become one node in `de_bruijn_to_sym`.
            let delta = place_shift - hit.shift;
            let outputs = shift_signals(arena, hit.outputs, delta, ctx.memo);
            let seeds = shift_signals(arena, hit.pending_fad_seeds, delta, ctx.memo);
            ctx.pending_fad_seeds.extend(seeds);
            ctx.memo.profile.record_result_memo_probe(true);
            let origins_started = ctx.memo.profile.start();
            ctx.signal_origins
                .record_derived_forest(arena, &outputs, box_tree.as_tree_id());
            ctx.memo.profile.record_origins(origins_started);
            if let Some(kind) = profile_kind {
                ctx.memo.profile.record_call(
                    kind,
                    inputs.len(),
                    outputs.len(),
                    profile_slot_bindings,
                    profile_started,
                );
            }
            return Ok(outputs);
        }
        ctx.memo.profile.record_result_memo_probe(false);
    }
    let pending_fad_seeds_before = ctx.pending_fad_seeds.len();
    let outputs = propagate_inner(arena, box_tree, inputs, ctx)?;
    // Output arity validation: signal count may be less than box arity in two
    // cases:
    // 1. `suppress_fad` is active (Rec branch propagation): FAD expansion is
    //    deferred, so only primal outputs are produced.
    // 2. `[autodiff:false]` metadata: box-level control counting cannot see
    //    per-control metadata, so the box arity is an upper bound. The actual
    //    signal count may be lower when some controls are excluded.
    //
    // Outputs must never *exceed* the box arity prediction.
    if outputs.len() > arity.outputs {
        return Err(PropagateError::OutputArityMismatch {
            node: box_tree.as_tree_id(),
            expected: arity.outputs,
            got: outputs.len(),
        });
    }
    // When no FAD is involved, outputs must match exactly.
    if outputs.len() != arity.outputs
        && !ctx.suppress_fad
        && !contains_forward_ad(arena, box_tree, ctx.cache)?
    {
        return Err(PropagateError::OutputArityMismatch {
            node: box_tree.as_tree_id(),
            expected: arity.outputs,
            got: outputs.len(),
        });
    }
    if let Some(key) = result_key {
        // A `Rec` restores the vector it found on entry, so the length never
        // drops below the entry mark; the tail is exactly what this call
        // appended.
        let appended_seeds = ctx
            .pending_fad_seeds
            .get(pending_fad_seeds_before..)
            .unwrap_or(&[]);
        ctx.memo
            .results
            .insert(key, &outputs, appended_seeds, place_shift);
    }
    let origins_started = ctx.memo.profile.start();
    ctx.signal_origins
        .record_derived_forest(arena, &outputs, box_tree.as_tree_id());
    ctx.memo.profile.record_origins(origins_started);
    if let Some(kind) = profile_kind {
        ctx.memo.profile.record_call(
            kind,
            inputs.len(),
            outputs.len(),
            profile_slot_bindings,
            profile_started,
        );
    }
    Ok(outputs)
}

/// Where a box is reached, seen from the recursions that its inputs, its slot
/// bindings and its sampling rate read.
struct RecursionPlace {
    /// The innermost enclosing recursion they read.
    scope: Option<RecScopeId>,
    /// The number of binders between that recursion and the call: the levels
    /// taken off the signals below to write them as its body would.
    shift: i64,
    slot_env: SlotEnvId,
    inputs: Vec<SigId>,
}

/// Names what the inputs and the slot bindings of a box read, whatever the
/// depth of `~` it is reached at. It is asked for a box that can allocate a
/// block identity, and for one whose sampling rate reads a recursion, the
/// innermost at `rate_level` (`i64::MAX` when none does).
///
/// A de Bruijn index is relative to the depth, so the spelling of the inputs
/// is not the identity of a block. In
/// `outer(y) = b + (inner ~ _) with { b = block(clock, x + y);
/// inner(z) = 0.5*z + b; }` the block `b` reads `y` as `DEBRUIJNREF(1)` in
/// `outer` and as `DEBRUIJNREF(2)` in `inner`: keyed on the spelling it was
/// two domains, two loops and two states for one block. In
/// `(r1 ~ _), (r2 ~ _)` the inputs of a block of `r1` and of one of `r2` are
/// spelled alike: they were one domain, whose fire counter the long delay
/// lines of the two blocks both advanced.
///
/// The signals are written as in the body of the innermost recursion they
/// read, and that recursion is named by its scope. In C++ the environment is a
/// tree of the signal graph that holds the inputs, so `deBruijn2Sym` names its
/// recursions with the rest; an id that is a leaf has to be right from the
/// start. (The pinned C++ gives no reference samples here: it refuses a block
/// inside a feedback loop with "Incomparable clock environments".)
///
/// Returns `None` when nothing free is read, which leaves the exact key: a
/// closed term means the same everywhere.
fn recursion_place(
    arena: &mut TreeArena,
    free_slots: &[TreeId],
    inputs: &[SigId],
    rate_level: i64,
    ctx: &mut PropagateContext<'_>,
) -> Option<RecursionPlace> {
    if ctx.rec_scopes.is_empty() {
        return None;
    }
    let depth = i64::try_from(ctx.rec_scopes.len()).expect("recursion depth fits i64");
    // An unbound slot makes the propagation of the box fail: any key will do.
    let bindings = ctx.slot_env.restricted_bindings(free_slots)?;
    let innermost = inputs
        .iter()
        .copied()
        .chain(bindings.iter().map(|&(_, signal)| signal))
        .map(|signal| min_free_level(arena, signal, 0, &mut ctx.memo.min_free))
        .chain(std::iter::once(rate_level))
        .min()
        .filter(|&level| level != i64::MAX)?;
    // A level beyond the depth reads a binder outside the root, which only a
    // direct caller of the API can pass: it is written as seen from the root.
    let shift = (innermost - 1).min(depth);
    let scope = usize::try_from(depth - innermost)
        .ok()
        .map(|index| ctx.rec_scopes[index]);
    let bindings: Vec<_> = bindings
        .into_iter()
        .map(|(slot, signal)| (slot, shift_levels(arena, signal, 1, -shift, ctx.memo)))
        .collect();
    Some(RecursionPlace {
        scope,
        shift,
        slot_env: ctx.slot_env.chain_id(&bindings),
        inputs: shift_signals(arena, inputs.to_vec(), -shift, ctx.memo),
    })
}

/// Internal propagation dispatcher once input arity has been validated.
///
/// Unlike [`box_arity_typed`], this function is intentionally operational rather
/// than declarative: it builds actual signal nodes, threads slot bindings, and
/// recursively performs composition rewrites. Unsupported box families here are
/// therefore genuine lowering gaps, not just missing arity metadata.
fn propagate_inner(
    arena: &mut TreeArena,
    box_tree: FlatBoxId,
    inputs: &[SigId],
    ctx: &mut PropagateContext<'_>,
) -> Result<Vec<SigId>, PropagateError> {
    match flat_node_kind(arena, box_tree)? {
        FlatNodeKind::Int => {
            let BoxMatch::Int(value) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat int node must decode to BoxMatch::Int")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.int(value)])
        }
        FlatNodeKind::Real => {
            let BoxMatch::Real(value) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat real node must decode to BoxMatch::Real")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.real(value)])
        }
        FlatNodeKind::Metadata { body } => propagate_inner(arena, body, inputs, ctx),
        FlatNodeKind::Slot => {
            let BoxMatch::Slot(id) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat slot node must decode to BoxMatch::Slot")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            if let Some(sig) = ctx.slot_env.get(&box_tree.as_tree_id()) {
                Ok(vec![read_slot_in_domain(
                    arena,
                    box_tree.as_tree_id(),
                    ctx,
                    sig,
                )?])
            } else {
                let mut b = SigBuilder::new(arena);
                Ok(vec![b.input(id)])
            }
        }
        FlatNodeKind::Wire => {
            expect_input_arity(box_tree.as_tree_id(), inputs, 1)?;
            Ok(vec![inputs[0]])
        }
        FlatNodeKind::Cut => {
            expect_input_arity(box_tree.as_tree_id(), inputs, 1)?;
            Ok(Vec::new())
        }
        FlatNodeKind::Prim2 => {
            let op = match_box(arena, box_tree.as_tree_id());
            match op {
                BoxMatch::Add => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.add(x, y))
                }
                BoxMatch::Sub => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.sub(x, y))
                }
                BoxMatch::Mul => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.mul(x, y))
                }
                BoxMatch::Div => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.div(x, y))
                }
                BoxMatch::Rem => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.rem(x, y))
                }
                BoxMatch::And => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.and(x, y))
                }
                BoxMatch::Or => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.or(x, y))
                }
                BoxMatch::Xor => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.xor(x, y))
                }
                BoxMatch::Lsh => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.lsh(x, y))
                }
                BoxMatch::Rsh => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.arsh(x, y))
                }
                BoxMatch::LRsh => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.lrsh(x, y))
                }
                BoxMatch::Lt => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.lt(x, y))
                }
                BoxMatch::Le => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.le(x, y))
                }
                BoxMatch::Gt => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.gt(x, y))
                }
                BoxMatch::Ge => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.ge(x, y))
                }
                BoxMatch::Eq => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.eq(x, y))
                }
                BoxMatch::Ne => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.ne(x, y))
                }
                BoxMatch::Pow => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.pow(x, y))
                }
                BoxMatch::Atan2 => binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| {
                    b.atan2(x, y)
                }),
                BoxMatch::Fmod => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.fmod(x, y))
                }
                BoxMatch::Remainder => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| {
                        b.remainder(x, y)
                    })
                }
                BoxMatch::Min => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.min(x, y))
                }
                BoxMatch::Max => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| b.max(x, y))
                }
                BoxMatch::Delay => {
                    expect_input_arity(box_tree.as_tree_id(), inputs, 2)?;
                    let delayed = clock_in_domain(arena, ctx, inputs[0]);
                    let mut b = SigBuilder::new(arena);
                    Ok(vec![b.delay(delayed, inputs[1])])
                }
                BoxMatch::Prefix => {
                    expect_input_arity(box_tree.as_tree_id(), inputs, 2)?;
                    let delayed = clock_in_domain(arena, ctx, inputs[1]);
                    let mut b = SigBuilder::new(arena);
                    Ok(vec![b.prefix(inputs[0], delayed)])
                }
                BoxMatch::Attach => binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| {
                    b.attach(x, y)
                }),
                // C++ `propagate.cpp` (prim2 case, `gEnableFlag` on, its
                // default): `enable(X,Y) -> sigControl(X*Y, Y != 0)` and
                // `control(X,Y) -> sigControl(X, Y != 0)`. The product
                // carries the gate's rate into the value (so a constant X
                // gated by a control is not hoisted to init time) and gives
                // X*Y for a gate other than 0/1; the type rules keep
                // `Control(x, _) = x`, as C++ `sigtyperules.cpp` (`isSigControl`).
                BoxMatch::Enable => binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| {
                    let prod = b.mul(x, y);
                    let zero = b.real(0.0);
                    let cond = b.ne(y, zero);
                    b.control(prod, cond)
                }),
                BoxMatch::Control => {
                    binary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y| {
                        let zero = b.real(0.0);
                        let cond = b.ne(y, zero);
                        b.control(x, cond)
                    })
                }
                _ => unreachable!("flat prim2 node must decode to a binary primitive"),
            }
        }
        FlatNodeKind::Prim1 => {
            let op = match_box(arena, box_tree.as_tree_id());
            match op {
                BoxMatch::Delay1 => {
                    expect_input_arity(box_tree.as_tree_id(), inputs, 1)?;
                    let delayed = clock_in_domain(arena, ctx, inputs[0]);
                    let mut b = SigBuilder::new(arena);
                    Ok(vec![b.delay1(delayed)])
                }
                BoxMatch::IntCast => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.int_cast(x))
                }
                BoxMatch::FloatCast => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.float_cast(x))
                }
                BoxMatch::Acos => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.acos(x))
                }
                BoxMatch::Asin => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.asin(x))
                }
                BoxMatch::Atan => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.atan(x))
                }
                BoxMatch::Cos => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.cos(x)),
                BoxMatch::Sin => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.sin(x)),
                BoxMatch::Tan => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.tan(x)),
                BoxMatch::Exp => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.exp(x)),
                BoxMatch::Exp10 => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.exp10(x))
                }
                BoxMatch::Log => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.log(x)),
                BoxMatch::Log10 => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.log10(x))
                }
                BoxMatch::Sqrt => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.sqrt(x))
                }
                BoxMatch::Abs => unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.abs(x)),
                BoxMatch::Floor => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.floor(x))
                }
                BoxMatch::Ceil => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.ceil(x))
                }
                BoxMatch::Rint => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.rint(x))
                }
                BoxMatch::Round => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.round(x))
                }
                BoxMatch::Lowest => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.lowest(x))
                }
                BoxMatch::Highest => {
                    unary_prim(arena, box_tree.as_tree_id(), inputs, |b, x| b.highest(x))
                }
                _ => unreachable!("flat prim1 node must decode to a unary primitive"),
            }
        }
        FlatNodeKind::Prim3 => {
            let op = match_box(arena, box_tree.as_tree_id());
            match op {
                BoxMatch::ReadOnlyTable => {
                    expect_input_arity(box_tree.as_tree_id(), inputs, 3)?;
                    let read_index = clock_in_domain(arena, ctx, inputs[2]);
                    let mut b = SigBuilder::new(arena);
                    Ok(vec![b.read_only_table(inputs[0], inputs[1], read_index)])
                }
                BoxMatch::Select2 => {
                    ternary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y, z| {
                        b.select2(x, y, z)
                    })
                }
                BoxMatch::AssertBounds => {
                    ternary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y, z| {
                        b.assert_bounds(x, y, z)
                    })
                }
                _ => unreachable!("flat prim3 node must decode to a ternary primitive"),
            }
        }
        FlatNodeKind::Prim4 => {
            quaternary_prim(arena, box_tree.as_tree_id(), inputs, |b, x, y, z, w| {
                b.select3(x, y, z, w)
            })
        }
        FlatNodeKind::Prim5 => {
            expect_input_arity(box_tree.as_tree_id(), inputs, 5)?;
            let write_index = clock_in_domain(arena, ctx, inputs[2]);
            let write_value = clock_in_domain(arena, ctx, inputs[3]);
            let read_index = clock_in_domain(arena, ctx, inputs[4]);
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.write_read_table(
                inputs[0],
                inputs[1],
                write_index,
                write_value,
                read_index,
            )])
        }
        FlatNodeKind::FConst => {
            let BoxMatch::FConst(ty, name, file) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat fconst node must decode to BoxMatch::FConst")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let is_sampling_frequency = is_sampling_rate(arena, box_tree);
            let mut b = SigBuilder::new(arena);
            let fconst = b.fconst(ty, name, file);
            if ctx.clock_domain.is_some() && is_sampling_frequency {
                Ok(vec![adapt_sampling_frequency(arena, fconst, ctx)])
            } else {
                Ok(vec![fconst])
            }
        }
        FlatNodeKind::FVar => {
            let BoxMatch::FVar(ty, name, file) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat fvar node must decode to BoxMatch::FVar")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.fvar(ty, name, file)])
        }
        FlatNodeKind::Button => {
            let BoxMatch::Button(_) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat button node must decode to BoxMatch::Button")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "button");
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.button(control)])
        }
        FlatNodeKind::Checkbox => {
            let BoxMatch::Checkbox(_) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat checkbox node must decode to BoxMatch::Checkbox")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "checkbox");
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.checkbox(control)])
        }
        FlatNodeKind::VSlider => {
            let BoxMatch::VSlider(_, _, _, _, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat vslider node must decode to BoxMatch::VSlider")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "vslider");
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.vslider(control)])
        }
        FlatNodeKind::HSlider => {
            let BoxMatch::HSlider(_, _, _, _, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat hslider node must decode to BoxMatch::HSlider")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "hslider");
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.hslider(control)])
        }
        FlatNodeKind::NumEntry => {
            let BoxMatch::NumEntry(_, _, _, _, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat numentry node must decode to BoxMatch::NumEntry")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "numentry");
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.numentry(control)])
        }
        FlatNodeKind::VBargraph => {
            let BoxMatch::VBargraph(_, _, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat vbargraph node must decode to BoxMatch::VBargraph")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 1)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let value = clock_in_domain(arena, ctx, inputs[0]);
            let control =
                ctx.bargraph_control_id(box_tree.as_tree_id(), ctx_hash, "vbargraph", value);
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.vbargraph(control, value)])
        }
        FlatNodeKind::HBargraph => {
            let BoxMatch::HBargraph(_, _, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat hbargraph node must decode to BoxMatch::HBargraph")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 1)?;
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let value = clock_in_domain(arena, ctx, inputs[0]);
            let control =
                ctx.bargraph_control_id(box_tree.as_tree_id(), ctx_hash, "hbargraph", value);
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.hbargraph(control, value)])
        }
        FlatNodeKind::Waveform => {
            let BoxMatch::Waveform(values) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat waveform node must decode to BoxMatch::Waveform")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let mut values = list_to_vec(arena, values).ok_or(PropagateError::UnsupportedBox {
                node: box_tree.as_tree_id(),
                kind: "waveform-list",
            })?;
            // C++ `boxWaveform`: the first element carries the domain
            // annotation so a waveform read inside a clock domain has its own
            // read index, advancing in that domain's time.
            if let Some(first) = values.first_mut() {
                *first = clock_in_domain(arena, ctx, *first);
            }
            let mut b = SigBuilder::new(arena);
            let n = i32_from_usize(values.len(), "waveform size")?;
            let size = b.int(n);
            let waveform = b.waveform(&values);
            Ok(vec![size, waveform])
        }
        FlatNodeKind::VGroup { body } => {
            let label = match match_box(arena, box_tree.as_tree_id()) {
                BoxMatch::VGroup(label, _) => decode_box_label(arena, label),
                _ => unreachable!("flat vgroup node must decode to BoxMatch::VGroup"),
            };
            let UiNormalizedGroupPath {
                mut parent_groups,
                group,
            } = normalize_group_label_navigation(
                &label,
                ctx.ui_path.groups(),
                UiGroupKind::Vertical,
            );
            parent_groups.push(group);
            let saved = ctx.ui_path.replace(parent_groups);
            let result = propagate_in_slot_env(arena, body, inputs, ctx);
            ctx.ui_path.restore(saved);
            result
        }
        FlatNodeKind::HGroup { body } => {
            let label = match match_box(arena, box_tree.as_tree_id()) {
                BoxMatch::HGroup(label, _) => decode_box_label(arena, label),
                _ => unreachable!("flat hgroup node must decode to BoxMatch::HGroup"),
            };
            let UiNormalizedGroupPath {
                mut parent_groups,
                group,
            } = normalize_group_label_navigation(
                &label,
                ctx.ui_path.groups(),
                UiGroupKind::Horizontal,
            );
            parent_groups.push(group);
            let saved = ctx.ui_path.replace(parent_groups);
            let result = propagate_in_slot_env(arena, body, inputs, ctx);
            ctx.ui_path.restore(saved);
            result
        }
        FlatNodeKind::TGroup { body } => {
            let label = match match_box(arena, box_tree.as_tree_id()) {
                BoxMatch::TGroup(label, _) => decode_box_label(arena, label),
                _ => unreachable!("flat tgroup node must decode to BoxMatch::TGroup"),
            };
            let UiNormalizedGroupPath {
                mut parent_groups,
                group,
            } = normalize_group_label_navigation(&label, ctx.ui_path.groups(), UiGroupKind::Tab);
            parent_groups.push(group);
            let saved = ctx.ui_path.replace(parent_groups);
            let result = propagate_in_slot_env(arena, body, inputs, ctx);
            ctx.ui_path.restore(saved);
            result
        }
        FlatNodeKind::Symbolic { body } => {
            let BoxMatch::Symbolic(slot, _) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat symbolic node must decode to BoxMatch::Symbolic")
            };
            if inputs.is_empty() {
                return Err(PropagateError::InputArityMismatch {
                    node: box_tree.as_tree_id(),
                    expected: 1,
                    got: 0,
                });
            }
            // C++ `boxSymbolic`: the bound signal keeps its time reference,
            // read back by `read_slot_in_domain` when the slot is used in a
            // deeper domain.
            let bound = clock_in_domain(arena, ctx, inputs[0]);
            let saved_slot_env = ctx.slot_env.push(slot, bound);
            let result = propagate_in_slot_env(arena, body, &inputs[1..], ctx);
            ctx.slot_env.restore(saved_slot_env);
            result
        }
        FlatNodeKind::Seq(left, right) => {
            let left_arity = box_arity_typed(arena, left, ctx.cache)?;
            let right_arity = box_arity_typed(arena, right, ctx.cache)?;
            if left_arity.outputs != right_arity.inputs {
                return Err(PropagateError::SeqArityMismatch {
                    node: box_tree.as_tree_id(),
                    left_outputs: left_arity.outputs,
                    right_inputs: right_arity.inputs,
                });
            }
            let mid = propagate_in_slot_env(arena, left, inputs, ctx)?;
            propagate_in_slot_env(arena, right, &mid, ctx)
        }
        FlatNodeKind::Par(left, right) => {
            // A nested `par` is one n-ary composition: `par(i, N, _)` is a
            // chain of N `Par` nodes. Each level going through
            // `propagate_in_slot_env` keyed its memo on its own input bus,
            // stored its outputs, recorded their origins and copied them
            // into its parent's vector, all proportional to its width, so
            // the chain cost N² (3.1 s for N = 16 384, 2026-10-10). `Par` is
            // associative: its leaves are propagated on their slices, in
            // order, and the outputs concatenated once. The leaves and this
            // node keep their memo entries and origins; the inner `Par`
            // nodes, which only concatenate, have none.
            let mut leaves = Vec::new();
            let mut stack = vec![right, left];
            while let Some(node) = stack.pop() {
                match flat_node_kind(arena, node)? {
                    FlatNodeKind::Par(l, r) => {
                        stack.push(r);
                        stack.push(l);
                    }
                    _ => leaves.push(node),
                }
            }
            let mut out = Vec::with_capacity(inputs.len());
            let mut offset = 0;
            for leaf in leaves {
                let leaf_inputs = box_arity_typed(arena, leaf, ctx.cache)?.inputs;
                let end = offset + leaf_inputs;
                let Some(slice) = inputs.get(offset..end) else {
                    return Err(PropagateError::InputArityMismatch {
                        node: leaf.as_tree_id(),
                        expected: leaf_inputs,
                        got: inputs.len().saturating_sub(offset),
                    });
                };
                out.extend(propagate_in_slot_env(arena, leaf, slice, ctx)?);
                offset = end;
            }
            Ok(out)
        }
        FlatNodeKind::Split(left, right) => {
            let left_arity = box_arity_typed(arena, left, ctx.cache)?;
            let right_arity = box_arity_typed(arena, right, ctx.cache)?;
            if !split_compatible(left_arity.outputs, right_arity.inputs) {
                return Err(PropagateError::SplitArityMismatch {
                    node: box_tree.as_tree_id(),
                    left_outputs: left_arity.outputs,
                    right_inputs: right_arity.inputs,
                });
            }
            let left_out = propagate_in_slot_env(arena, left, inputs, ctx)?;
            let split_in = split_signals(&left_out, right_arity.inputs);
            propagate_in_slot_env(arena, right, &split_in, ctx)
        }
        FlatNodeKind::Merge(left, right) => {
            let left_arity = box_arity_typed(arena, left, ctx.cache)?;
            let right_arity = box_arity_typed(arena, right, ctx.cache)?;
            if !merge_compatible(left_arity.outputs, right_arity.inputs) {
                return Err(PropagateError::MergeArityMismatch {
                    node: box_tree.as_tree_id(),
                    left_outputs: left_arity.outputs,
                    right_inputs: right_arity.inputs,
                });
            }
            let left_out = propagate_in_slot_env(arena, left, inputs, ctx)?;
            let merge_in = mix_signals(arena, &left_out, right_arity.inputs);
            propagate_in_slot_env(arena, right, &merge_in, ctx)
        }
        FlatNodeKind::Rec(left, right) => {
            let fad_mode = rec_fad_mode(arena, left, right, ctx.cache)?;
            let (left_arity, right_arity) = match fad_mode {
                RecFadMode::None | RecFadMode::ExpandAfterRec => (
                    box_arity_wiring(arena, left, ctx.cache)?,
                    box_arity_wiring(arena, right, ctx.cache)?,
                ),
                RecFadMode::AugmentedState => (
                    box_arity_typed(arena, left, ctx.cache)?,
                    box_arity_typed(arena, right, ctx.cache)?,
                ),
            };
            if right_arity.inputs > left_arity.outputs || right_arity.outputs > left_arity.inputs {
                return Err(PropagateError::RecArityMismatch {
                    node: box_tree.as_tree_id(),
                    left_inputs: left_arity.inputs,
                    left_outputs: left_arity.outputs,
                    right_inputs: right_arity.inputs,
                    right_outputs: right_arity.outputs,
                });
            }

            let saved_suppress = ctx.suppress_fad;
            let saved_pending = std::mem::take(&mut ctx.pending_fad_seeds);
            if matches!(fad_mode, RecFadMode::ExpandAfterRec) {
                ctx.suppress_fad = true;
            }

            // Lift all slot_env values by 1 de Bruijn level before entering this Rec scope.
            // Both `right` (feedback branch) and `left` (main body) are semantically evaluated
            // inside the new Rec binder — their result signals live under a fresh `DEBRUIJNREC`
            // where `DEBRUIJNREF(1)` is the inner group. Any slot lookup that reaches a signal
            // built in the enclosing scope must therefore be shifted by one level so its
            // references still point to the intended outer binder after the new `DEBRUIJNREC`
            // is inserted. This must happen BEFORE propagating `right`, because `right` produces
            // `l1`, which is spliced into the inner body as part of `rec_inputs`.
            let saved_slot_env = ctx.slot_env.id();
            let lift_key = (saved_slot_env, 1);
            let lifted_slot_env = if let Some(id) = ctx.memo.slot_env_lift.get(&lift_key).copied() {
                id
            } else {
                let slot_bindings = ctx.slot_env.binding_chain();
                let lifted_slot_bindings: Vec<_> = slot_bindings
                    .into_iter()
                    .map(|(slot, signal)| (slot, liftn(arena, signal, 1, ctx.memo)))
                    .collect();
                ctx.slot_env.replace_with_chain(&lifted_slot_bindings);
                let id = ctx.slot_env.id();
                ctx.memo.slot_env_lift.insert(lift_key, id);
                id
            };
            ctx.slot_env.restore(lifted_slot_env);
            let scope = ctx.memo.next_rec_scope();
            ctx.rec_scopes.push(scope);

            let l0 = make_mem_sig_proj_list(arena, ctx, right_arity.inputs)?;
            let l1 = propagate_in_slot_env(arena, right, &l0, ctx)?;

            let mut rec_inputs = l1;
            rec_inputs.extend(lift_signals(arena, inputs, ctx.memo));

            let l2 = propagate_in_slot_env(arena, left, &rec_inputs, ctx)?;

            ctx.rec_scopes.pop();
            ctx.slot_env.restore(saved_slot_env);
            ctx.suppress_fad = saved_suppress;
            let seeds = std::mem::replace(&mut ctx.pending_fad_seeds, saved_pending);

            let group_body = vec_to_list(arena, &l2);
            let group = debruijn_rec(arena, group_body);

            let mut outputs = Vec::with_capacity(l2.len());
            for (index, expr) in l2.iter().copied().enumerate() {
                let ap = de_bruijn_aperture_with_memo(arena, expr, &mut ctx.memo.aperture);
                if ap > 0 {
                    let idx = i32_from_usize(index, "rec projection index")?;
                    let proj = SigBuilder::new(arena).proj(idx, group);
                    outputs.push(clock_in_domain(arena, ctx, proj));
                } else {
                    outputs.push(expr);
                }
            }

            if matches!(fad_mode, RecFadMode::ExpandAfterRec) {
                forward_ad::generate_fad_signals_multi(arena, ctx.clock_domains, &outputs, &seeds)
                    .map_err(|e| e.at_fad_box(box_tree.as_tree_id()))
            } else {
                Ok(outputs)
            }
        }
        FlatNodeKind::Inputs => {
            let BoxMatch::Inputs(expr) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat inputs node must decode to BoxMatch::Inputs")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let flat_expr = try_build_flat_box(arena, expr)?;
            let arity = box_arity_typed(arena, flat_expr, ctx.cache)?;
            let value = i32_from_usize(arity.inputs, "inputs")?;
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.int(value)])
        }
        FlatNodeKind::Outputs => {
            let BoxMatch::Outputs(expr) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat outputs node must decode to BoxMatch::Outputs")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            let flat_expr = try_build_flat_box(arena, expr)?;
            let arity = box_arity_typed(arena, flat_expr, ctx.cache)?;
            let value = i32_from_usize(arity.outputs, "outputs")?;
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.int(value)])
        }
        FlatNodeKind::ForwardAD { body, seed } => {
            let body_arity = box_arity_typed(arena, body, ctx.cache)?;
            let seed_arity = box_arity_typed(arena, seed, ctx.cache)?;
            if seed_arity.outputs == 0 {
                return Err(PropagateError::FadSeedArity {
                    node: box_tree.as_tree_id(),
                    outputs: 0,
                });
            }
            let seed_inputs: Vec<SigId> = inputs.iter().copied().take(seed_arity.inputs).collect();
            // Seeds are registered without group context in collect_ui_nodes; reset the
            // group stack so that widget lookups here use the same (empty-context) key.
            let saved_groups = ctx.ui_path.clear();
            let seed_sigs = propagate_in_slot_env(arena, seed, &seed_inputs, ctx)?;
            ctx.ui_path.restore(saved_groups);
            if seed_sigs.len() != seed_arity.outputs {
                return Err(PropagateError::FadSeedArity {
                    node: box_tree.as_tree_id(),
                    outputs: seed_sigs.len(),
                });
            }
            crate::dependent_seeds::check_dependent_seeds(
                arena,
                &seed_sigs,
                box_tree.as_tree_id(),
                "fad",
            )?;
            let body_inputs: Vec<SigId> = inputs.iter().copied().take(body_arity.inputs).collect();
            let body_sigs = propagate_in_slot_env(arena, body, &body_inputs, ctx)?;
            if ctx.suppress_fad {
                ctx.pending_fad_seeds.extend(seed_sigs.iter().copied());
                Ok(body_sigs)
            } else {
                forward_ad::generate_fad_signals_multi(
                    arena,
                    ctx.clock_domains,
                    &body_sigs,
                    &seed_sigs,
                )
                .map_err(|e| e.at_fad_box(box_tree.as_tree_id()))
            }
        }
        FlatNodeKind::ReverseAD { body, seeds } => {
            let body_arity = box_arity_typed(arena, body, ctx.cache)?;
            if body_arity.outputs == 0 {
                return Err(PropagateError::RadBodyArity {
                    node: box_tree.as_tree_id(),
                    outputs: 0,
                });
            }
            let seeds_arity = box_arity_typed(arena, seeds, ctx.cache)?;
            if seeds_arity.outputs == 0 {
                return Err(PropagateError::RadSeedArity {
                    node: box_tree.as_tree_id(),
                    outputs: 0,
                });
            }
            // Both children observe the same upstream input bus (mirrors the
            // FAD wiring contract).
            let seed_inputs: Vec<SigId> = inputs.iter().copied().take(seeds_arity.inputs).collect();
            // Same rationale as ForwardAD: seeds are registered without group context.
            let saved_groups = ctx.ui_path.clear();
            let seed_sigs = propagate_in_slot_env(arena, seeds, &seed_inputs, ctx)?;
            ctx.ui_path.restore(saved_groups);
            if seed_sigs.len() != seeds_arity.outputs {
                return Err(PropagateError::RadSeedArity {
                    node: box_tree.as_tree_id(),
                    outputs: seed_sigs.len(),
                });
            }
            crate::dependent_seeds::check_dependent_seeds(
                arena,
                &seed_sigs,
                box_tree.as_tree_id(),
                "rad",
            )?;
            let body_inputs: Vec<SigId> = inputs.iter().copied().take(body_arity.inputs).collect();
            let body_sigs = propagate_in_slot_env(arena, body, &body_inputs, ctx)?;
            if body_sigs.len() != body_arity.outputs {
                return Err(PropagateError::RadBodyArity {
                    node: box_tree.as_tree_id(),
                    outputs: body_sigs.len(),
                });
            }
            reverse_ad::generate_rad_signals(arena, &body_sigs, &seed_sigs)
        }
        FlatNodeKind::Environment => {
            expect_input_arity(box_tree.as_tree_id(), inputs, 0)?;
            Ok(Vec::new())
        }
        FlatNodeKind::Route => {
            let BoxMatch::Route(ins, outs, route_spec) = match_box(arena, box_tree.as_tree_id())
            else {
                unreachable!("flat route node must decode to BoxMatch::Route")
            };
            let input_count = usize_from_int_node(arena, ins, "route inputs")?;
            let output_count = usize_from_int_node(arena, outs, "route outputs")?;
            expect_input_arity(box_tree.as_tree_id(), inputs, input_count)?;

            let route = flatten_route_ints(arena, route_spec)?;
            let mut b = SigBuilder::new(arena);
            let mut outputs: Vec<Option<SigId>> = vec![None; output_count];

            // Validate index helper
            fn to_valid_index(channel: i64, len: usize) -> Option<usize> {
                let index = usize::try_from(channel.checked_sub(1)?).ok()?;
                (index < len).then_some(index)
            }

            // route propagation
            for &[src_channel, dst_channel] in route.as_chunks::<2>().0 {
                let Some(src_index) = to_valid_index(src_channel, input_count) else {
                    continue;
                };
                let Some(dst_index) = to_valid_index(dst_channel, output_count) else {
                    continue;
                };

                // valid source and destination
                let src_signal = inputs[src_index];
                let dst_signal = outputs[dst_index];

                outputs[dst_index] = Some(match dst_signal {
                    Some(existing) => b.add(existing, src_signal),
                    None => src_signal,
                });
            }

            let zero = b.int(0);
            Ok(outputs.into_iter().map(|sig| sig.unwrap_or(zero)).collect())
        }
        FlatNodeKind::FFun => {
            let BoxMatch::FFun(ff) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat ffun node must decode to BoxMatch::FFun")
            };
            let expected = ffunction_arity(arena, ff)?;
            expect_input_arity(box_tree.as_tree_id(), inputs, expected)?;
            let args = vec_to_list(arena, inputs);
            let mut b = SigBuilder::new(arena);
            Ok(vec![b.ffun(ff, args)])
        }
        FlatNodeKind::Soundfile => {
            let BoxMatch::Soundfile(_, chan) = match_box(arena, box_tree.as_tree_id()) else {
                unreachable!("flat soundfile node must decode to BoxMatch::Soundfile")
            };
            expect_input_arity(box_tree.as_tree_id(), inputs, 2)?;
            let chan_count = usize_from_int_node(arena, chan, "soundfile channels")?;
            let mut b = SigBuilder::new(arena);
            let ctx_hash = group_path_hash(ctx.ui_path.groups());
            let control = ctx.control_id(box_tree.as_tree_id(), ctx_hash, "soundfile");
            let soundfile = b.soundfile(control);
            let part = inputs[0];
            let length = b.soundfile_length(soundfile, part);
            let rate = b.soundfile_rate(soundfile, part);
            let one = b.int(1);
            let zero = b.int(0);
            let upper = b.sub(length, one);
            let limited = b.min(inputs[1], upper);
            let clamped = b.max(zero, limited);

            let mut outputs = Vec::with_capacity(chan_count + 2);
            outputs.push(length);
            outputs.push(rate);
            for chan_index in 0..chan_count {
                let chan_sig = b.int(i32_from_usize(chan_index, "soundfile buffer channel")?);
                outputs.push(b.soundfile_buffer(soundfile, chan_sig, part, clamped));
            }
            Ok(outputs)
        }
        FlatNodeKind::Ondemand(body) => propagate_clocked_wrapper(
            arena,
            box_tree,
            body,
            inputs,
            ctx,
            ClockedWrapperKind::Ondemand,
        ),
        FlatNodeKind::Upsampling(body) => propagate_clocked_wrapper(
            arena,
            box_tree,
            body,
            inputs,
            ctx,
            ClockedWrapperKind::Upsampling,
        ),
        FlatNodeKind::Downsampling(body) => propagate_clocked_wrapper(
            arena,
            box_tree,
            body,
            inputs,
            ctx,
            ClockedWrapperKind::Downsampling,
        ),
    }
}

/// Adapts `ma.SR` to the active multirate clock-domain stack.
///
/// Mirrors C++ `propagate.cpp`'s `BoxFConst` case: starting at the innermost
/// domain, multiply by every upsampling clock and divide by every downsampling
/// clock. `ondemand` changes when a body runs, but not its sampling rate.
/// Parent links make nested factors compose without embedding the clock
/// environment's structural representation in the signal graph.
fn adapt_sampling_frequency(
    arena: &mut TreeArena,
    mut sample_rate: SigId,
    ctx: &mut PropagateContext<'_>,
) -> SigId {
    for (kind, clock) in rate_clocks(arena, ctx) {
        let mut b = SigBuilder::new(arena);
        sample_rate = match kind {
            ClockDomainKind::OnDemand => sample_rate,
            ClockDomainKind::Upsampling => b.mul(sample_rate, clock),
            ClockDomainKind::Downsampling => b.div(sample_rate, clock),
        };
    }
    sample_rate
}

/// The clocks that change the sampling rate here, innermost domain first.
///
/// A domain keeps its clock as written where its wrapper is. The body can read
/// the rate inside recursions of its own: their binders are between the two, so
/// the clock is lifted over them. Written as it is, `DEBRUIJNREF(1)` would read
/// the recursion of the body in the place of the one the clock comes from.
fn rate_clocks(
    arena: &mut TreeArena,
    ctx: &mut PropagateContext<'_>,
) -> Vec<(ClockDomainKind, SigId)> {
    let mut clocks = Vec::new();
    let mut domain_id = ctx.clock_domain;
    for &wrapper_depth in ctx.domain_depths.iter().rev() {
        let id = domain_id.expect("every active domain has a recorded depth");
        let domain = ctx
            .clock_domains
            .get(id)
            .expect("active clock-domain id must exist in its side table");
        let (kind, clock) = (domain.kind, domain.clock);
        domain_id = domain.parent;
        if kind != ClockDomainKind::OnDemand {
            let crossed = i64::try_from(ctx.rec_scopes.len() - wrapper_depth)
                .expect("recursion depth fits i64");
            clocks.push((kind, shift_levels(arena, clock, 1, crossed, ctx.memo)));
        }
    }
    clocks
}

/// The innermost binder that the sampling rate reads here, as a de Bruijn
/// level, or `i64::MAX` when it reads none.
fn rate_level(arena: &mut TreeArena, ctx: &mut PropagateContext<'_>) -> i64 {
    rate_clocks(arena, ctx)
        .into_iter()
        .map(|(_, clock)| min_free_level(arena, clock, 0, &mut ctx.memo.min_free))
        .min()
        .unwrap_or(i64::MAX)
}

#[derive(Clone, Copy)]
/// Clocked-wrapper categories recognized during propagation.
enum ClockedWrapperKind {
    Ondemand,
    Upsampling,
    Downsampling,
}

fn propagate_clocked_wrapper(
    arena: &mut TreeArena,
    wrapper_node: FlatBoxId,
    body: FlatBoxId,
    inputs: &[SigId],
    ctx: &mut PropagateContext<'_>,
    kind: ClockedWrapperKind,
) -> Result<Vec<SigId>, PropagateError> {
    let Some((&clock, tail)) = inputs.split_first() else {
        return Err(PropagateError::InputArityMismatch {
            node: wrapper_node.as_tree_id(),
            expected: 1,
            got: 0,
        });
    };

    let body_arity = box_arity_typed(arena, body, ctx.cache)?;
    if is_const_zero(arena, clock) {
        let mut b = SigBuilder::new(arena);
        let zero = b.int(0);
        return Ok(vec![zero; body_arity.outputs]);
    }
    if is_const_one(arena, clock) {
        return propagate_in_slot_env(arena, body, tail, ctx);
    }

    let clock_env = ctx.clock_env;
    let domain_kind = match kind {
        ClockedWrapperKind::Ondemand => ClockDomainKind::OnDemand,
        ClockedWrapperKind::Upsampling => ClockDomainKind::Upsampling,
        ClockedWrapperKind::Downsampling => ClockDomainKind::Downsampling,
    };
    let (domain_id, clock_env2) = make_clock_env(
        arena,
        ctx,
        domain_kind,
        wrapper_node.as_tree_id(),
        clock,
        tail,
    );
    let x1: Vec<_> = {
        let mut b = SigBuilder::new(arena);
        tail.iter().copied().map(|sig| b.temp_var(sig)).collect()
    };
    let x2: Vec<_> = {
        let mut b = SigBuilder::new(arena);
        x1.iter()
            .copied()
            .map(|sig| {
                let clocked = b.double_clocked(clock_env2, clock_env, sig);
                match kind {
                    ClockedWrapperKind::Ondemand | ClockedWrapperKind::Downsampling => clocked,
                    ClockedWrapperKind::Upsampling => b.zero_pad(clocked, clock),
                }
            })
            .collect()
    };
    let parent_clock_env = ctx.clock_env;
    let parent_clock_domain = ctx.clock_domain;
    ctx.clock_env = clock_env2;
    ctx.clock_domain = Some(domain_id);
    ctx.domain_depths.push(ctx.rec_scopes.len());
    let y0 = propagate_in_slot_env(arena, body, &x2, ctx)?;
    ctx.domain_depths.pop();
    ctx.clock_env = parent_clock_env;
    ctx.clock_domain = parent_clock_domain;

    let y1: Vec<_> = {
        let mut b = SigBuilder::new(arena);
        y0.iter()
            .copied()
            .map(|sig| {
                let clocked_sig = b.clocked(clock_env2, sig);
                b.perm_var(clocked_sig)
            })
            .collect()
    };
    let wrapper = {
        let mut b = SigBuilder::new(arena);
        let clocked_clock = b.clocked(clock_env2, clock);
        let mut wrapper_payload = Vec::with_capacity(y1.len() + 1);
        wrapper_payload.push(clocked_clock);
        wrapper_payload.extend(y1.iter().copied());
        match kind {
            ClockedWrapperKind::Ondemand => b.on_demand(&wrapper_payload),
            ClockedWrapperKind::Upsampling => b.upsampling(&wrapper_payload),
            ClockedWrapperKind::Downsampling => b.downsampling(&wrapper_payload),
        }
    };

    let mut b = SigBuilder::new(arena);
    Ok(y1.into_iter().map(|sig| b.seq(wrapper, sig)).collect())
}

fn is_const_zero(arena: &TreeArena, sig: SigId) -> bool {
    match match_sig(arena, sig) {
        SigMatch::Int(value) => value == 0,
        SigMatch::Real(value) => value == 0.0,
        _ => false,
    }
}

fn is_const_one(arena: &TreeArena, sig: SigId) -> bool {
    match match_sig(arena, sig) {
        SigMatch::Int(value) => value == 1,
        SigMatch::Real(value) => value == 1.0,
        _ => false,
    }
}

/// Validates that a primitive receives exactly the expected number of inputs.
fn expect_input_arity(
    node: TreeId,
    inputs: &[SigId],
    expected: usize,
) -> Result<(), PropagateError> {
    if inputs.len() == expected {
        Ok(())
    } else {
        Err(PropagateError::InputArityMismatch {
            node,
            expected,
            got: inputs.len(),
        })
    }
}

/// Lowers one unary primitive and returns a single output signal.
fn unary_prim(
    arena: &mut TreeArena,
    node: TreeId,
    inputs: &[SigId],
    f: impl FnOnce(&mut SigBuilder<'_>, SigId) -> SigId,
) -> Result<Vec<SigId>, PropagateError> {
    expect_input_arity(node, inputs, 1)?;
    let mut b = SigBuilder::new(arena);
    Ok(vec![f(&mut b, inputs[0])])
}

/// Lowers one binary primitive and returns a single output signal.
fn binary_prim(
    arena: &mut TreeArena,
    node: TreeId,
    inputs: &[SigId],
    f: impl FnOnce(&mut SigBuilder<'_>, SigId, SigId) -> SigId,
) -> Result<Vec<SigId>, PropagateError> {
    expect_input_arity(node, inputs, 2)?;
    let mut b = SigBuilder::new(arena);
    Ok(vec![f(&mut b, inputs[0], inputs[1])])
}

/// Lowers one ternary primitive and returns a single output signal.
fn ternary_prim(
    arena: &mut TreeArena,
    node: TreeId,
    inputs: &[SigId],
    f: impl FnOnce(&mut SigBuilder<'_>, SigId, SigId, SigId) -> SigId,
) -> Result<Vec<SigId>, PropagateError> {
    expect_input_arity(node, inputs, 3)?;
    let mut b = SigBuilder::new(arena);
    Ok(vec![f(&mut b, inputs[0], inputs[1], inputs[2])])
}

/// Lowers one quaternary primitive and returns a single output signal.
fn quaternary_prim(
    arena: &mut TreeArena,
    node: TreeId,
    inputs: &[SigId],
    f: impl FnOnce(&mut SigBuilder<'_>, SigId, SigId, SigId, SigId) -> SigId,
) -> Result<Vec<SigId>, PropagateError> {
    expect_input_arity(node, inputs, 4)?;
    let mut b = SigBuilder::new(arena);
    Ok(vec![f(&mut b, inputs[0], inputs[1], inputs[2], inputs[3])])
}

/// Returns whether `split` wiring law is satisfied.
///
/// C++ parity rule:
/// - exact match, or
/// - right inputs is an integer multiple of left outputs.
pub(crate) fn split_compatible(left_outputs: usize, right_inputs: usize) -> bool {
    (left_outputs == right_inputs)
        || (left_outputs != 0 && right_inputs.is_multiple_of(left_outputs))
}

/// Returns whether `merge` wiring law is satisfied.
///
/// C++ parity rule:
/// - exact match, or
/// - left outputs is an integer multiple of right inputs.
pub(crate) fn merge_compatible(left_outputs: usize, right_inputs: usize) -> bool {
    (left_outputs == right_inputs)
        || (right_inputs != 0 && left_outputs.is_multiple_of(right_inputs))
}

/// Replicates input buses cyclically to feed `split` right-side arity.
fn split_signals(inputs: &[SigId], nbus: usize) -> Vec<SigId> {
    if nbus == 0 || inputs.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(nbus);
    for b in 0..nbus {
        out.push(inputs[b % inputs.len()]);
    }
    out
}

/// Mixes grouped buses by summing channels modulo `nbus` (merge semantics).
fn mix_signals(arena: &mut TreeArena, inputs: &[SigId], nbus: usize) -> Vec<SigId> {
    if nbus == 0 {
        return Vec::new();
    }

    let mut b = SigBuilder::new(arena);
    let mut out = Vec::with_capacity(nbus);

    for bus in 0..nbus {
        let mut acc = if bus < inputs.len() {
            inputs[bus]
        } else {
            b.int(0)
        };
        let mut idx = bus + nbus;
        while idx < inputs.len() {
            acc = b.add(acc, inputs[idx]);
            idx += nbus;
        }
        out.push(acc);
    }

    out
}

/// Returns list length for a `cons`/`nil` encoded list.
pub(crate) fn list_length(arena: &TreeArena, mut list: TreeId) -> Option<usize> {
    let mut len = 0usize;
    while !arena.is_nil(list) {
        let _ = arena.hd(list)?;
        list = arena.tl(list)?;
        len = len.checked_add(1)?;
    }
    Some(len)
}

/// Allocates one fresh clock-domain instance and returns its opaque in-graph token.
///
/// C++ stores `(parent, slotenv, path, box, inputs...)` as a tree list, where
/// `slotenv` + `path` provide instance uniqueness. Rust replaces that cons
/// tuple with a [`ClockDomainTable`] side arena (roadmap P0.2, plan §5.3):
/// each call allocates a fresh [`ClockDomain`] entry — the id is the
/// uniqueness token — and only the `SIGCLOCKENV` leaf carrying that id is
/// embedded in the signal graph. Two structurally identical wrapper instances
/// therefore always get distinct domains, closing the C++ de Bruijn collision
/// class (plan §3.4). The propagation result memo does not reach this function
/// on a hit: the same wrapper box in the same context with the same inputs
/// replays the domain of its first propagation, as the C++ tuple would name
/// the same domain (`result_memo` module doc). "The same inputs" is decided by
/// [`recursion_place`], on the recursions they read and not on their indices.
fn make_clock_env(
    arena: &mut TreeArena,
    ctx: &mut PropagateContext<'_>,
    kind: ClockDomainKind,
    box_node: TreeId,
    clock: SigId,
    inputs: &[SigId],
) -> (ClockDomainId, SigId) {
    let domain_id = ctx.clock_domains.alloc(ClockDomain {
        parent: ctx.clock_domain,
        kind,
        clock,
        wrapper_box: box_node,
        inputs: inputs.to_vec(),
    });
    let token = SigBuilder::new(arena).clock_env_token(domain_id.as_u32());
    (domain_id, token)
}

/// Flattens a route specification encoded as nested `par(...)` pairs into integer endpoints.
///
/// This mirrors the C++ `flattenRouteList(...)` helper used before `route`
/// propagation. The function only validates the already-built structural
/// payload; it does not normalize or evaluate the route expression.
fn flatten_route_ints(arena: &TreeArena, route_spec: TreeId) -> Result<Vec<i64>, PropagateError> {
    let mut out = Vec::new();
    flatten_route_ints_into(arena, route_spec, &mut out)?;
    Ok(out)
}

fn flatten_route_ints_into(
    arena: &TreeArena,
    node: TreeId,
    out: &mut Vec<i64>,
) -> Result<(), PropagateError> {
    match match_box(arena, node) {
        BoxMatch::Par(left, right) => {
            flatten_route_ints_into(arena, left, out)?;
            flatten_route_ints_into(arena, right, out)?;
            Ok(())
        }
        _ => {
            let Some(value) = tree_to_int(arena, node) else {
                return Err(PropagateError::UnsupportedBox {
                    node,
                    kind: "route-spec",
                });
            };
            out.push(value);
            Ok(())
        }
    }
}

/// Reads a non-negative integer node and converts it to `usize`.
pub(crate) fn usize_from_int_node(
    arena: &TreeArena,
    node: TreeId,
    field: &'static str,
) -> Result<usize, PropagateError> {
    let Some(value) = tree_to_int(arena, node) else {
        return Err(PropagateError::InvalidIntegerValue { node, field });
    };
    if value < 0 {
        return Err(PropagateError::NegativeIntegerValue { field, value });
    }
    usize::try_from(value).map_err(|_| PropagateError::InvalidIntegerValue { node, field })
}

/// Returns the C++ `ffarity(...)` for one wrapped foreign function descriptor.
pub(crate) fn ffunction_arity(arena: &TreeArena, ff: TreeId) -> Result<usize, PropagateError> {
    let BoxMatch::Ffunction(signature, _, _) = match_box(arena, ff) else {
        return Err(PropagateError::UnsupportedBox {
            node: ff,
            kind: "ffunction",
        });
    };
    let signature_len = list_length(arena, signature).ok_or(PropagateError::UnsupportedBox {
        node: signature,
        kind: "ffunction-signature",
    })?;
    signature_len
        .checked_sub(2)
        .ok_or(PropagateError::UnsupportedBox {
            node: signature,
            kind: "ffunction-signature",
        })
}

/// Fallible `usize -> i32` conversion used for stable signal-index nodes.
pub(crate) fn i32_from_usize(value: usize, field: &'static str) -> Result<i32, PropagateError> {
    i32::try_from(value).map_err(|_| PropagateError::IntegerTooLarge { field, value })
}

/// Seeds recursive feedback inputs with `delay1(proj(i, DEBRUIJNREF(1)))`,
/// the projection annotated with the current clock domain (C++
/// `makeMemSigProjList`).
pub(crate) fn make_mem_sig_proj_list(
    arena: &mut TreeArena,
    ctx: &PropagateContext<'_>,
    n: usize,
) -> Result<Vec<SigId>, PropagateError> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let idx = i32_from_usize(i, "rec projection seed index")?;
        let rg = debruijn_ref(arena, 1);
        let proj = SigBuilder::new(arena).proj(idx, rg);
        let clocked = clock_in_domain(arena, ctx, proj);
        out.push(SigBuilder::new(arena).delay1(clocked));
    }
    Ok(out)
}

/// C++ `sigClocked(clockenv, x)` at the stateful-primitive sites of
/// `propagate.cpp` (`makeMemSigProjList`, `sigDelay1`, `sigDelay`,
/// `sigPrefix`, the tables, the waveform, the bargraphs, the `boxRec`
/// outputs and the `boxSymbolic` bindings).
///
/// Inside a clock domain the annotation gives the primitive's state the
/// domain's time reference and makes its tree distinct from the same
/// primitive built outside: a `mem`, a delay line or a recursion written in
/// the body of an `ondemand` counts in fire time and is never shared with
/// the enclosing domain through hash-consing, whatever else the program
/// computes with the same expression outside. At the top-level rate the
/// annotation carries nothing (there is no shallower domain), so it is not
/// emitted and the trees of unclocked programs stay unchanged.
fn clock_in_domain(arena: &mut TreeArena, ctx: &PropagateContext<'_>, sig: SigId) -> SigId {
    if ctx.clock_domain.is_none() {
        return sig;
    }
    SigBuilder::new(arena).clocked(ctx.clock_env, sig)
}

/// C++ `recTempVar(useEnv, defEnv, sig)` at a slot read (`boxSlot`): a slot
/// bound in an enclosing domain and read in a deeper one holds a signal of
/// the enclosing domain, so its value is sampled at the firing through one
/// `TempVar` per domain level crossed,
/// `Clocked(use, TempVar(Clocked(parent(use), TempVar(... sig))))`. The
/// binding domain is the annotation the binding site left on the signal
/// (none at the top-level rate). A slot read in the domain that bound it is
/// returned as it is.
fn read_slot_in_domain(
    arena: &mut TreeArena,
    node: TreeId,
    ctx: &PropagateContext<'_>,
    sig: SigId,
) -> Result<SigId, PropagateError> {
    let binding_domain = match match_sig(arena, sig) {
        SigMatch::Clocked(env, _) => match match_sig(arena, env) {
            SigMatch::ClockEnvToken(id) => Some(ClockDomainId::from_u32(id)),
            _ => None,
        },
        _ => None,
    };
    let mut crossed = Vec::new();
    let mut domain = ctx.clock_domain;
    while domain != binding_domain {
        let Some(id) = domain else {
            // Reached the top-level rate without meeting the binding domain:
            // the slot was bound in a domain that does not enclose this one.
            return Err(PropagateError::UnsupportedBox {
                node,
                kind: "slot bound in a clock domain that does not enclose its use",
            });
        };
        crossed.push(id);
        domain = ctx
            .clock_domains
            .get(id)
            .expect("clock domain ids allocated by this propagation are valid")
            .parent;
    }
    let mut current = sig;
    for &id in crossed.iter().rev() {
        let token = SigBuilder::new(arena).clock_env_token(id.as_u32());
        let temp = SigBuilder::new(arena).temp_var(current);
        current = SigBuilder::new(arena).clocked(token, temp);
    }
    Ok(current)
}

/// Local memoization reused across one propagation traversal.
///
/// The post-`eval/a2sb` signal trees are DAGs, so recursive helpers that walk
/// De Bruijn wrappers can revisit the same subtree many times from different
/// composition paths. Caching by `(TreeId, threshold)` and `TreeId` keeps the
/// operational lowering stable while avoiding repeated full-subtree rebuilds.
pub(crate) struct PropagateMemo {
    /// Results of `shift_levels`, by `(term, threshold, delta)`.
    pub(crate) liftn: AHashMap<(TreeId, i64, i64), TreeId>,
    pub(crate) aperture: AHashMap<TreeId, i64>,
    /// Innermost binder a term reads, for `recursion_place` (`min_free_level`).
    pub(crate) min_free: AHashMap<(TreeId, i64), i64>,
    /// Number of recursions propagated so far, the next [`RecScopeId`].
    pub(crate) rec_scopes: u32,
    /// Canonical environment counterpart of C++'s synthesized lifted tree:
    /// repeated entry into the same recursion scope reuses one `SlotEnvId`.
    pub(crate) slot_env_lift: AHashMap<(SlotEnvId, i64), SlotEnvId>,
    /// Exact C++-style propagation result memo, enabled unless the root
    /// contains a clocked wrapper. Each entry carries the pending forward-AD
    /// seeds its call appended, so a hit replays that one side effect.
    pub(crate) results: PropagateResultMemo,
    /// The free slots of a flat box, per box (`flat::free_slots`): a box
    /// with none is keyed in `results` on the empty slot environment.
    pub(crate) free_slots: AHashMap<FlatBoxId, std::sync::Arc<[TreeId]>>,
    /// Opt-in C++-comparable propagation attribution. It is dormant unless
    /// `FAUST_PROPAGATE_PROFILE` was present when this traversal was created.
    pub(crate) profile: crate::profile::PropagateProfile,
}

impl Default for PropagateMemo {
    fn default() -> Self {
        Self {
            liftn: AHashMap::new(),
            aperture: AHashMap::new(),
            min_free: AHashMap::new(),
            rec_scopes: 0,
            slot_env_lift: AHashMap::new(),
            results: PropagateResultMemo::default(),
            free_slots: AHashMap::new(),
            profile: crate::profile::PropagateProfile::default(),
        }
    }
}

impl PropagateMemo {
    /// A fresh identity for the recursion about to be propagated. The count
    /// lives with the result memo, whose keys hold these identities.
    fn next_rec_scope(&mut self) -> RecScopeId {
        let id = RecScopeId(self.rec_scopes);
        self.rec_scopes = self
            .rec_scopes
            .checked_add(1)
            .expect("one propagation cannot enter more than u32::MAX recursions");
        id
    }
}

/// Internal mutable context threaded through one propagation traversal.
///
/// This keeps analysis cache ownership (`ArityCache`) separate from local
/// traversal memoization (`PropagateMemo`) while avoiding wide internal helper
/// signatures.
pub(crate) struct PropagateContext<'a> {
    pub(crate) cache: &'a mut ArityCache,
    pub(crate) control_ids: ControlIdSource<'a>,
    pub(crate) slot_env: &'a mut SlotEnv,
    pub(crate) memo: &'a mut PropagateMemo,
    /// Side table of clock-domain instances allocated by clocked wrappers
    /// during this propagation run (roadmap P0.2).
    pub(crate) clock_domains: &'a mut ClockDomainTable,
    /// Current clock environment as an in-graph value: `nil` at the top-level
    /// rate, otherwise the opaque `SIGCLOCKENV` token of `clock_domain`.
    pub(crate) clock_env: TreeId,
    /// Current clock-domain id (`None` at the top-level rate). Mirrors
    /// `clock_env`; kept separately so allocation can record the parent
    /// without re-decoding the token.
    pub(crate) clock_domain: Option<ClockDomainId>,
    /// The enclosing recursions, outermost first: `DEBRUIJNREF(1)` reads the
    /// last one.
    pub(crate) rec_scopes: Vec<RecScopeId>,
    /// For `clock_domain` and the domains around it, outermost first, the
    /// number of recursions around the wrapper: the depth its clock is written
    /// at (`rate_clocks`).
    pub(crate) domain_depths: Vec<usize>,
    /// When `true`, `ForwardAD` nodes act as transparent wrappers (no signal
    /// expansion).  Set while propagating Rec branches so that FAD expansion
    /// is deferred until after the recursive group is fully built.
    pub(crate) suppress_fad: bool,
    /// Seeds collected from `ForwardAD` nodes suppressed during Rec branch
    /// propagation. Drained by the Rec arm after the recursive group is built.
    pub(crate) pending_fad_seeds: Vec<SigId>,
    /// Accumulated normalized UI group path and its canonical identity.
    /// The path mirrors UI collection; its id is reserved for the exact
    /// propagation memo key introduced after context validation.
    pub(crate) ui_path: UiPathContext,
    /// Source-neutral Box derivations for every Signal output observed at a
    /// validated propagation boundary.
    pub(crate) signal_origins: &'a mut SignalOrigins,
}

/// Where a propagation takes the control id of a widget.
pub(crate) enum ControlIdSource<'a> {
    /// The ids registered during UI extraction, and the bargraph controls
    /// split from them, one per bargraph input.
    Ui {
        ids: &'a ControlIds,
        bargraphs: &'a mut BargraphSplits,
    },
    /// Constant folding (`api::propagate_fold`): there is no UI program, and
    /// a widget gets a placeholder id, allocated the first time the fold
    /// session meets it (box node and group path) and kept for the session.
    ///
    /// A widget's signal is never a number, but simplification compares
    /// signals: two widgets sharing one id would be one signal, and `b - a`
    /// would fold to `0`, `b / a` to `1`. Each widget therefore gets its own
    /// id, as each C++ widget signal carries its own label path.
    Fold(&'a mut ControlIds),
}

/// The first placeholder control id of a constant fold; the next ones count
/// down from it, away from the ids UI extraction allocates from 0.
pub(crate) const FOLD_CONTROL_ID: ui::ControlId = ui::ControlId::MAX;

impl PropagateContext<'_> {
    /// The control id registered for a widget during UI extraction, or its
    /// placeholder in a constant fold, which extracts no UI.
    pub(crate) fn control_id(
        &mut self,
        node: tlib::TreeId,
        group_path: u64,
        widget: &str,
    ) -> ui::ControlId {
        match &mut self.control_ids {
            ControlIdSource::Ui { ids, .. } => match ids.get(&(node, group_path)) {
                Some(&id) => id,
                None => panic!("{widget} control id must be registered during UI extraction"),
            },
            ControlIdSource::Fold(ids) => {
                let next = ui::ControlId::try_from(ids.len())
                    .ok()
                    .and_then(|n| FOLD_CONTROL_ID.checked_sub(n))
                    .expect("one fold session cannot meet more than u32::MAX widgets");
                *ids.entry((node, group_path)).or_insert(next)
            }
        }
    }
}

impl PropagateContext<'_> {
    /// The control id of a bargraph displaying `input`: its widget's id for
    /// the first input it displays, a control split from it for each other
    /// (see [`BargraphSplits`]). A constant fold keeps the placeholder: two
    /// bargraph signals there differ by their inputs anyway.
    pub(crate) fn bargraph_control_id(
        &mut self,
        node: tlib::TreeId,
        group_path: u64,
        widget: &str,
        input: SigId,
    ) -> ui::ControlId {
        let control = self.control_id(node, group_path, widget);
        match &mut self.control_ids {
            ControlIdSource::Ui { bargraphs, .. } => bargraphs.control_for(control, input),
            ControlIdSource::Fold(_) => control,
        }
    }
}

/// Lifts De Bruijn references of input signals by one recursion level.
pub(crate) fn lift_signals(
    arena: &mut TreeArena,
    inputs: &[SigId],
    memo: &mut PropagateMemo,
) -> Vec<SigId> {
    let mut out = Vec::with_capacity(inputs.len());
    for sig in inputs.iter().copied() {
        out.push(liftn(arena, sig, 1, memo));
    }
    out
}

/// Builds one recursive signal group wrapper (`DEBRUIJNREC(body)`).
pub(crate) fn debruijn_rec(arena: &mut TreeArena, body: TreeId) -> TreeId {
    intern_tag(arena, DEBRUIJNREC_TAG, &[body])
}

/// Builds one De Bruijn reference node (`DEBRUIJNREF(level)`).
pub(crate) fn debruijn_ref(arena: &mut TreeArena, level: i64) -> TreeId {
    let lvl = arena.int(level);
    intern_tag(arena, DEBRUIJNREF_TAG, &[lvl])
}

/// Shifts the free De Bruijn references of `signals` by `delta` levels.
fn shift_signals(
    arena: &mut TreeArena,
    mut signals: Vec<SigId>,
    delta: i64,
    memo: &mut PropagateMemo,
) -> Vec<SigId> {
    if delta != 0 {
        for signal in &mut signals {
            *signal = shift_levels(arena, *signal, 1, delta, memo);
        }
    }
    signals
}

/// Recursively lifts De Bruijn reference levels starting at `threshold`.
pub(crate) fn liftn(
    arena: &mut TreeArena,
    root: TreeId,
    threshold: i64,
    memo: &mut PropagateMemo,
) -> TreeId {
    shift_levels(arena, root, threshold, 1, memo)
}

/// Adds `delta` to the De Bruijn reference levels from `threshold` on; the
/// references below it are bound inside the term and unchanged. A negative
/// `delta` moves the term out of binders it does not read.
pub(crate) fn shift_levels(
    arena: &mut TreeArena,
    root: TreeId,
    threshold: i64,
    delta: i64,
    memo: &mut PropagateMemo,
) -> TreeId {
    let key = (root, threshold, delta);
    if let Some(lifted) = memo.liftn.get(&key).copied() {
        memo.profile.record_liftn_call(true);
        return lifted;
    }
    memo.profile.record_liftn_call(false);

    if let Some(level) = debruijn_ref_level(arena, root) {
        let lifted = if level < threshold {
            root
        } else {
            debug_assert!(
                level + delta >= threshold,
                "a term cannot leave a recursion it reads"
            );
            debruijn_ref(arena, level + delta)
        };
        memo.liftn.insert(key, lifted);
        return lifted;
    }

    if let Some(body) = debruijn_body(arena, root) {
        let lifted_body = shift_levels(arena, body, threshold + 1, delta, memo);
        let lifted = debruijn_rec(arena, lifted_body);
        memo.liftn.insert(key, lifted);
        return lifted;
    }

    let Some(node) = arena.node(root).cloned() else {
        memo.liftn.insert(key, root);
        return root;
    };
    if node.children.is_empty() {
        memo.liftn.insert(key, root);
        return root;
    }

    let original_children = node.children.as_slice();
    let mut rebuilt = Vec::with_capacity(original_children.len());
    let mut changed = false;
    for child in original_children.iter().copied() {
        let lifted = shift_levels(arena, child, threshold, delta, memo);
        if lifted != child {
            changed = true;
        }
        rebuilt.push(lifted);
    }
    let lifted = if changed {
        arena.intern(node.kind, &rebuilt)
    } else {
        root
    };
    memo.liftn.insert(key, lifted);
    lifted
}

// Aperture computation is delegated to `tlib::de_bruijn_aperture_with_memo`.
// The `PropagateMemo::aperture` cache is passed through so that aperture
// results are amortized across the full propagation traversal.

/// Returns De Bruijn level for a reference node, if `root` is `DEBRUIJNREF`.
pub(crate) fn debruijn_ref_level(arena: &TreeArena, root: TreeId) -> Option<i64> {
    let (tag, children) = tag_and_children(arena, root)?;
    if tag != DEBRUIJNREF_TAG {
        return None;
    }
    let [level_node] = children else {
        return None;
    };
    tree_to_int(arena, *level_node)
}

/// Returns recursive group body when `root` is a `DEBRUIJNREC` node.
pub(crate) fn debruijn_body(arena: &TreeArena, root: TreeId) -> Option<TreeId> {
    let (tag, children) = tag_and_children(arena, root)?;
    if tag != DEBRUIJNREC_TAG {
        return None;
    }
    let [body] = children else {
        return None;
    };
    Some(*body)
}

/// Helper to decode `(tag_name, children)` from one tagged node.
fn tag_and_children(arena: &TreeArena, root: TreeId) -> Option<(&str, &[TreeId])> {
    let node = arena.node(root)?;
    let NodeKind::Tag(tag_id) = &node.kind else {
        return None;
    };
    let tag = arena.tag_name(*tag_id)?;
    Some((tag, node.children.as_slice()))
}

/// Interns one tag node with children in the arena.
fn intern_tag(arena: &mut TreeArena, tag: &str, children: &[TreeId]) -> TreeId {
    let tag_id = arena.intern_tag(tag);
    arena.intern(NodeKind::Tag(tag_id), children)
}
