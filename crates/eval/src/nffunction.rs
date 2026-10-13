//! Evaluation of `nffunction` descriptors: every group size becomes a
//! positive integer constant, and the first version accepts only homogeneous
//! input and output lists
//! (`porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md` §2.2, §4.1).
use boxes::BoxBuilder;
use signals::nffunction_group_trees;
use tlib::{TreeArena, TreeId, tree_to_int, vec_to_list};

use crate::environment::Environment;
use crate::iteration::eval_non_negative_count;
use crate::{EvalError, LoopDetector};

/// Evaluates the group sizes of the `nffunction` box `expr` over descriptor
/// `ff` and rebuilds the box with constant sizes.
pub(crate) fn eval_nffunction(
    arena: &mut TreeArena,
    expr: TreeId,
    ff: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    let invalid = |reason: String| EvalError::NFFunctionSignatureInvalid { node: expr, reason };
    let Some((outputs, names, inputs)) = nffunction_group_trees(arena, ff) else {
        return Err(invalid("malformed nffunction descriptor".to_owned()));
    };
    let Some(boxes::BoxMatch::NFfunction(_, incfile, libfile)) = Some(boxes::match_box(arena, ff))
    else {
        return Err(invalid("malformed nffunction descriptor".to_owned()));
    };
    let mut lists = Vec::with_capacity(2);
    for (side, groups) in [("output", outputs), ("input", inputs)] {
        let mut total: usize = 0;
        let mut kinds = Vec::with_capacity(groups.len());
        let mut evaluated = Vec::with_capacity(groups.len());
        for (kind, size) in groups {
            let n = eval_non_negative_count(arena, size, env, loop_detector)?;
            if n == 0 {
                return Err(invalid(format!("an {side} group has size 0")));
            }
            total = total
                .checked_add(n)
                .filter(|&total| i32::try_from(total).is_ok())
                .ok_or_else(|| invalid(format!("the {side} count overflows")))?;
            let n = i32::try_from(n).map_err(|_| invalid(format!("the {side} count overflows")))?;
            kinds.push(tree_to_int(arena, kind));
            let mut bld = BoxBuilder::new(arena);
            let size = bld.int(n);
            evaluated.push(vec_to_list(arena, &[kind, size]));
        }
        if kinds.windows(2).any(|pair| pair[0] != pair[1]) {
            return Err(invalid(format!(
                "the {side} list mixes int and float groups; only homogeneous lists are supported"
            )));
        }
        lists.push(vec_to_list(arena, &evaluated));
    }
    let signature = vec_to_list(arena, &[lists[0], names, lists[1]]);
    let mut bld = BoxBuilder::new(arena);
    let ff = bld.nffunction(signature, incfile, libfile);
    Ok(bld.nffun(ff))
}
