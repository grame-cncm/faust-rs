//! Scalar lowering of `serializeout(N)`, the overlap-add primitive behind
//! `interleave.lib`'s `serialize_out`
//! (`porting/serializein-serializeout-spec-2026-10-13-en.md`).
//!
//! Per instance and clock context, a ring `A[L]` of the node's type, `L` the
//! smallest power of two at least `N`, and an `int` cursor `p` in `[0, L)`,
//! both cleared by `instanceClear`. One tick:
//!
//! ```text
//! if (H != 0) { for j in 0..N: A[(p + j) & (L - 1)] += y_j }   // scatter, unrolled
//! out = A[p]; A[p] = 0; p = (p + 1) & (L - 1);                   // read and clear
//! ```
//!
//! The scatter of a fire precedes the read of the same tick: lane 0 comes out
//! at the fire tick. The lanes are lowered before the guard, so they are read
//! after the statements that produce them at this tick.
use crate::signal_fir::FirId;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::FirBinOp;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::SignalToFirLower;

impl SignalToFirLower<'_> {
    /// Lowers one `SerializeOut([H, y_0, ..., y_{N-1}])` node.
    pub(super) fn lower_serialize_out(
        &mut self,
        node: SigId,
        children: &[SigId],
    ) -> Result<FirId, SignalFirError> {
        let Some((&fire, lanes)) = children.split_first() else {
            return self.unsupported_node(node, "serializeout has no fire signal");
        };
        if lanes.is_empty() {
            return self.unsupported_node(node, "serializeout has no lane");
        }
        let elem_ty = self.signal_fir_type(node)?;
        let len = lanes.len().next_power_of_two();
        let Ok(mask) = i32::try_from(len - 1) else {
            return self.unsupported_node(node, "serializeout ring exceeds the i32 index range");
        };
        let (ring, cursor) = self.ensure_serialize_out_state(node, &elem_ty, len);

        // The operands at this tick, in the current region, before the guard.
        let fire_value = self.lower_signal(fire)?;
        let fire_zero = if self.signal_fir_type(fire)? == FirType::Int32 {
            self.lower_int32_const(0)
        } else {
            self.float_const(0.0)
        };
        let lane_values = lanes
            .iter()
            .map(|&lane| self.lower_signal(lane))
            .collect::<Result<Vec<_>, _>>()?;
        let elem_zero = if elem_ty == FirType::Int32 {
            self.lower_int32_const(0)
        } else {
            self.float_const(0.0)
        };

        let (guard, read) = {
            let mut b = FirBuilder::new(&mut self.store);
            let cond = b.binop(FirBinOp::Ne, fire_value, fire_zero, FirType::Int32);
            let p = b.load_var(cursor.clone(), AccessType::Struct, FirType::Int32);
            let mask_value = b.int32(mask);
            let mut scatter = Vec::with_capacity(lane_values.len());
            for (j, &lane) in lane_values.iter().enumerate() {
                let offset = b.int32(i32::try_from(j).unwrap_or(i32::MAX));
                let position = b.binop(FirBinOp::Add, p, offset, FirType::Int32);
                let index = b.binop(FirBinOp::And, position, mask_value, FirType::Int32);
                let current =
                    b.load_table(ring.clone(), AccessType::Struct, index, elem_ty.clone());
                let sum = b.binop(FirBinOp::Add, current, lane, elem_ty.clone());
                scatter.push(b.store_table(ring.clone(), AccessType::Struct, index, sum));
            }
            let block = b.block(&scatter);
            let guard = b.if_(cond, block, None);
            let read = b.load_table(ring.clone(), AccessType::Struct, p, elem_ty.clone());
            (guard, read)
        };
        self.regions.current_phases_mut().immediate.push(guard);
        // Captured in a temporary before the slot is cleared.
        let out = self.materialize_scheduled_sample(read);
        let (clear, advance) = {
            let mut b = FirBuilder::new(&mut self.store);
            let p = b.load_var(cursor.clone(), AccessType::Struct, FirType::Int32);
            let clear = b.store_table(ring, AccessType::Struct, p, elem_zero);
            let one = b.int32(1);
            let mask_value = b.int32(mask);
            let next = b.binop(FirBinOp::Add, p, one, FirType::Int32);
            let wrapped = b.binop(FirBinOp::And, next, mask_value, FirType::Int32);
            (clear, b.store_var(cursor, AccessType::Struct, wrapped))
        };
        let phases = self.regions.current_phases_mut();
        phases.immediate.push(clear);
        phases.immediate.push(advance);
        Ok(out)
    }

    /// Declares the ring and the cursor of `node` in the current clock
    /// context, once, with their `instanceClear` zeroing. Returns their names.
    fn ensure_serialize_out_state(
        &mut self,
        node: SigId,
        elem_ty: &FirType,
        len: usize,
    ) -> (String, String) {
        let key = (node, self.current_clock_context());
        if let Some(names) = self.serialize_out_state.get(&key) {
            return names.clone();
        }
        let k = self.name_gen.ola_counter;
        self.name_gen.ola_counter += 1;
        let suffix = key
            .1
            .map_or_else(String::new, |domain| format!("_d{domain}"));
        let prefix = if *elem_ty == FirType::Int32 { "i" } else { "f" };
        let ring = format!("{prefix}Ola{k}{suffix}");
        let cursor = format!("iOlaCursor{k}{suffix}");
        let zero_elem = if *elem_ty == FirType::Int32 {
            self.lower_int32_const(0)
        } else {
            self.float_const(0.0)
        };
        let (ring_decl, cursor_decl, zero_cursor) = {
            let mut b = FirBuilder::new(&mut self.store);
            let ring_decl = b.declare_var(
                ring.clone(),
                FirType::Array(Box::new(elem_ty.clone()), len),
                AccessType::Struct,
                None,
            );
            let cursor_decl =
                b.declare_var(cursor.clone(), FirType::Int32, AccessType::Struct, None);
            (ring_decl, cursor_decl, b.int32(0))
        };
        self.sections.struct_declarations.push(ring_decl);
        self.sections.struct_declarations.push(cursor_decl);
        self.register_clear_recursion_array(ring.clone(), zero_elem, len);
        self.register_clear_init(cursor.clone(), zero_cursor);
        self.serialize_out_state
            .insert(key, (ring.clone(), cursor.clone()));
        (ring, cursor)
    }
}
