//! Flush-to-zero wrapping of recursive definitions (`-ftz 1` / `-ftz 2`).
//!
//! Port of the C++ `FTZPromotionAlgebra` (`compiler/transform/sigPromotion.cpp`),
//! invoked from `simplifyToNormalForm` (`compiler/normalize/normalform.cpp`)
//! when `gGlobal->gFTZMode > 0`, right after the first type annotation and
//! before `signalPromote`. The option is meant for CPUs without a hardware
//! flush-to-zero mode: a decaying recursion otherwise spends its tail in
//! subnormal numbers, which many CPUs compute far more slowly.
//!
//! Every real-typed definition `x` of a recursive group becomes
//!
//! ```text
//! -ftz 1:  select2(abs(x) > MIN_NORMAL, 0.0, x)
//! -ftz 2:  select2(bitcast(x) & EXP_MASK, 0.0, x)
//! ```
//!
//! where `MIN_NORMAL` is the smallest positive normal number of the internal
//! precision (`FLT_MIN` / `DBL_MIN`) and `EXP_MASK` the IEEE-754 exponent
//! field, `0x7F800000` (`Int`) in single precision and
//! `0x7FF0000000000000` (`Int64`) in double precision. An all-zero exponent
//! denotes a zero or a subnormal, replaced by `+0.0`; normal numbers,
//! infinities and NaNs keep a nonzero exponent and pass unchanged. Integer
//! definitions are never wrapped.
//!
//! # Pipeline position
//!
//! `transform::signal_prepare` runs this pass on the symbolic recursion form
//! (`SYMREC(var, defs)`), after its first re-typing and before the first
//! promotion, with the `SigId → SigType` map of that re-typing: a definition
//! is wrapped when its type there is real. The traversal descends into every
//! node, table generators included, as the C++ `signalTransform` does.
//!
//! # API mapping status
//! - `adapted`: one function over a `SigId` forest instead of a
//!   `TransformAlgebra` subclass; the C++ mode/precision globals
//!   (`gFTZMode`, `gFloatSize`) are explicit [`FtzMode`] / [`FtzPrecision`]
//!   arguments.

use std::collections::HashMap;

use signals::{BinOp, SigBuilder, SigId};
use sigtype::{Nature, SigType};
use tlib::{TreeArena, list_to_vec, match_sym_rec, sym_rec, vec_to_list};

use crate::normalform::NormalFormError;

/// The `-ftz` option (C++ `gGlobal->gFTZMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FtzMode {
    /// `-ftz 0` (default): recursive definitions are left as they are.
    #[default]
    Off,
    /// `-ftz 1`: flush a definition whose magnitude is not above the
    /// smallest normal number.
    Magnitude,
    /// `-ftz 2`: flush a definition whose IEEE-754 exponent field is zero,
    /// read through a real-to-integer bitcast (the fastest form, but each
    /// backend must implement the bitcast).
    ExponentMask,
}

impl FtzMode {
    /// Decodes the `-ftz N` value: `0`, `1` or `2`.
    #[must_use]
    pub fn from_level(level: u8) -> Option<Self> {
        match level {
            0 => Some(Self::Off),
            1 => Some(Self::Magnitude),
            2 => Some(Self::ExponentMask),
            _ => None,
        }
    }

    /// The `-ftz N` value of this mode.
    #[must_use]
    pub fn level(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Magnitude => 1,
            Self::ExponentMask => 2,
        }
    }
}

/// The internal real precision the wrapping is written for (C++
/// `gGlobal->gFloatSize` 1 or 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FtzPrecision {
    /// `float`: `FLT_MIN`, mask `0x7F800000` on an `Int` bitcast.
    Single,
    /// `double`: `DBL_MIN`, mask `0x7FF0000000000000` on an `Int64` bitcast.
    Double,
}

/// `0x7F800000`: the exponent field of an IEEE-754 binary32.
pub const FLOAT_EXPONENT_MASK: i32 = 0x7F80_0000;
/// `0x7FF0000000000000`: the exponent field of an IEEE-754 binary64.
pub const DOUBLE_EXPONENT_MASK: i64 = 0x7FF0_0000_0000_0000;

/// Wraps every real-typed recursive definition of `sigs` with flush-to-zero
/// code; the identity when `mode` is [`FtzMode::Off`].
///
/// `types` must be the map of a type annotation of exactly this forest.
///
/// # Errors
/// [`NormalFormError::Type`] when a recursive definition has no type in
/// `types`: the map is stale, a pipeline bug.
///
/// C++: `signalFTZPromote(sig)` / `FTZPromotionAlgebra::recDef`
/// (`transform/sigPromotion.cpp`).
pub fn promote_ftz_signals(
    arena: &mut TreeArena,
    types: &HashMap<SigId, SigType>,
    sigs: &[SigId],
    mode: FtzMode,
    precision: FtzPrecision,
) -> Result<Vec<SigId>, NormalFormError> {
    if mode == FtzMode::Off {
        return Ok(sigs.to_vec());
    }
    let mut promoter = FtzPromoter {
        types,
        mode,
        precision,
        memo: HashMap::new(),
    };
    sigs.iter().map(|&sig| promoter.map(arena, sig)).collect()
}

/// Memoized rebuild state of one [`promote_ftz_signals`] run.
struct FtzPromoter<'a> {
    types: &'a HashMap<SigId, SigType>,
    mode: FtzMode,
    precision: FtzPrecision,
    memo: HashMap<SigId, SigId>,
}

impl FtzPromoter<'_> {
    /// Rebuilds `sig` bottom-up; the definitions of each `SYMREC` group are
    /// wrapped after their own rebuild. The symbolic form has no cycle (a
    /// reference is a `SYMREF(var)` leaf), so no sentinel is needed.
    fn map(&mut self, arena: &mut TreeArena, sig: SigId) -> Result<SigId, NormalFormError> {
        if let Some(&mapped) = self.memo.get(&sig) {
            return Ok(mapped);
        }
        let rebuilt = if let Some((var, defs)) = match_sym_rec(arena, sig) {
            let items = list_to_vec(arena, defs).ok_or_else(|| {
                NormalFormError::Type("ftz: a SYMREC body is not a list".to_owned())
            })?;
            let mut wrapped = Vec::with_capacity(items.len());
            for def in items {
                let new_def = self.map(arena, def)?;
                let is_real = self
                    .types
                    .get(&def)
                    .ok_or_else(|| {
                        NormalFormError::Type(format!(
                            "ftz: recursive definition {} has no type",
                            def.as_u32()
                        ))
                    })?
                    .nature()
                    == Nature::Real;
                wrapped.push(if is_real {
                    self.wrap(arena, new_def)
                } else {
                    new_def
                });
            }
            let defs = vec_to_list(arena, &wrapped);
            sym_rec(arena, var, defs)
        } else {
            let node = arena.node(sig).cloned().ok_or_else(|| {
                NormalFormError::Type(format!("ftz: missing node {}", sig.as_u32()))
            })?;
            let children = node.children.as_slice().to_vec();
            if children.is_empty() {
                sig
            } else {
                let mut new_children = Vec::with_capacity(children.len());
                for child in children {
                    new_children.push(self.map(arena, child)?);
                }
                arena.intern(node.kind, &new_children)
            }
        };
        self.memo.insert(sig, rebuilt);
        Ok(rebuilt)
    }

    /// The flush-to-zero form of one real definition `def`.
    fn wrap(&self, arena: &mut TreeArena, def: SigId) -> SigId {
        let mut b = SigBuilder::new(arena);
        let cond = match (self.mode, self.precision) {
            (FtzMode::Magnitude, precision) => {
                let mag = b.abs(def);
                let eps = b.real(match precision {
                    FtzPrecision::Single => f64::from(f32::MIN_POSITIVE),
                    FtzPrecision::Double => f64::MIN_POSITIVE,
                });
                b.gt(mag, eps)
            }
            (FtzMode::ExponentMask, FtzPrecision::Single) => {
                let bits = b.bit_cast(def);
                let mask = b.int(FLOAT_EXPONENT_MASK);
                b.binop(BinOp::And, bits, mask)
            }
            (FtzMode::ExponentMask, FtzPrecision::Double) => {
                let bits = b.bit_cast(def);
                let mask = b.int64(DOUBLE_EXPONENT_MASK);
                b.binop(BinOp::And, bits, mask)
            }
            (FtzMode::Off, _) => return def,
        };
        let zero = b.real(0.0);
        b.select2(cond, zero, def)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use signals::{SigMatch, match_sig};
    use sigtype::TypeAnnotator;
    use tlib::sym_ref;
    use ui::UiProgram;

    /// `SYMREC(v, [def(v)])` with `def = build(v_ref)`, and its projection.
    fn one_group(
        arena: &mut TreeArena,
        build: impl FnOnce(&mut TreeArena, SigId) -> SigId,
    ) -> (SigId, SigId) {
        let var = arena.symbol("ftz_test_rec");
        let r = sym_ref(arena, var);
        let def = build(arena, r);
        let defs = vec_to_list(arena, &[def]);
        let group = sym_rec(arena, var, defs);
        (group, def)
    }

    fn typed(arena: &TreeArena, outputs: &[SigId]) -> HashMap<SigId, SigType> {
        let ui = UiProgram::empty();
        TypeAnnotator::new(arena, &ui)
            .annotate(outputs)
            .expect("typed")
    }

    fn wrapped_def(arena: &TreeArena, out: SigId) -> SigId {
        let SigMatch::Proj(_, group) = match_sig(arena, out) else {
            panic!("expected a projection");
        };
        let (_, defs) = match_sym_rec(arena, group).expect("SYMREC");
        list_to_vec(arena, defs).expect("list")[0]
    }

    fn real_decay(arena: &mut TreeArena) -> (SigId, SigId) {
        let (group, def) = one_group(arena, |arena, r| {
            let mut b = SigBuilder::new(arena);
            let prev = b.delay1(r);
            let k = b.real(0.5);
            b.mul(prev, k)
        });
        let out = SigBuilder::new(arena).proj(0, group);
        (out, def)
    }

    #[test]
    fn off_is_the_identity() {
        let mut arena = TreeArena::new();
        let (out, _) = real_decay(&mut arena);
        let types = typed(&arena, &[out]);
        let result = promote_ftz_signals(
            &mut arena,
            &types,
            &[out],
            FtzMode::Off,
            FtzPrecision::Single,
        )
        .expect("ftz");
        assert_eq!(result, vec![out]);
    }

    #[test]
    fn mask_mode_wraps_a_real_definition_with_the_precision_mask() {
        for (precision, expect_int64) in
            [(FtzPrecision::Single, false), (FtzPrecision::Double, true)]
        {
            let mut arena = TreeArena::new();
            let (out, def) = real_decay(&mut arena);
            let types = typed(&arena, &[out]);
            let result =
                promote_ftz_signals(&mut arena, &types, &[out], FtzMode::ExponentMask, precision)
                    .expect("ftz");
            let wrapped = wrapped_def(&arena, result[0]);
            let SigMatch::Select2(cond, zero, kept) = match_sig(&arena, wrapped) else {
                panic!("expected select2");
            };
            assert_eq!(kept, def);
            assert_eq!(match_sig(&arena, zero), SigMatch::Real(0.0));
            let SigMatch::BinOp(BinOp::And, bits, mask) = match_sig(&arena, cond) else {
                panic!("expected an AND");
            };
            assert_eq!(match_sig(&arena, bits), SigMatch::BitCast(def));
            let expected = if expect_int64 {
                SigMatch::Int64(DOUBLE_EXPONENT_MASK)
            } else {
                SigMatch::Int(FLOAT_EXPONENT_MASK)
            };
            assert_eq!(match_sig(&arena, mask), expected);
        }
    }

    #[test]
    fn magnitude_mode_compares_with_the_smallest_normal_number() {
        let mut arena = TreeArena::new();
        let (out, def) = real_decay(&mut arena);
        let types = typed(&arena, &[out]);
        let result = promote_ftz_signals(
            &mut arena,
            &types,
            &[out],
            FtzMode::Magnitude,
            FtzPrecision::Double,
        )
        .expect("ftz");
        let wrapped = wrapped_def(&arena, result[0]);
        let SigMatch::Select2(cond, _, kept) = match_sig(&arena, wrapped) else {
            panic!("expected select2");
        };
        assert_eq!(kept, def);
        let SigMatch::BinOp(BinOp::Gt, mag, eps) = match_sig(&arena, cond) else {
            panic!("expected a comparison");
        };
        assert_eq!(match_sig(&arena, mag), SigMatch::Abs(def));
        assert_eq!(match_sig(&arena, eps), SigMatch::Real(f64::MIN_POSITIVE));
    }

    #[test]
    fn integer_definitions_are_not_wrapped() {
        let mut arena = TreeArena::new();
        let (group, def) = one_group(&mut arena, |arena, r| {
            let mut b = SigBuilder::new(arena);
            let prev = b.delay1(r);
            let one = b.int(1);
            b.add(prev, one)
        });
        let out = SigBuilder::new(&mut arena).proj(0, group);
        let types = typed(&arena, &[out]);
        let result = promote_ftz_signals(
            &mut arena,
            &types,
            &[out],
            FtzMode::ExponentMask,
            FtzPrecision::Single,
        )
        .expect("ftz");
        assert_eq!(result, vec![out]);
        assert_eq!(wrapped_def(&arena, result[0]), def);
    }

    #[test]
    fn levels_round_trip() {
        for level in 0..=2 {
            assert_eq!(FtzMode::from_level(level).map(FtzMode::level), Some(level));
        }
        assert_eq!(FtzMode::from_level(3), None);
    }
}
