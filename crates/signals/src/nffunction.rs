//! Decoding of the `nffunction` descriptor shared by every pass
//! (`porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md`).
//!
//! The descriptor is the box tree `NFFUN([outputs, names4, inputs], incfile,
//! libfile)`, reused as the second child of every `SIGNFFUN` output node.
//! Each group list holds `[type, size]` pairs in declaration order; once
//! evaluated, `size` is a positive integer and `type` is `0` (`int`) or `1`
//! (`float`).
use tlib::{NodeKind, TreeArena, TreeId, list_to_vec, tree_to_int};

/// Tag of the `nffunction` descriptor tree.
pub const NFFUN_DESCRIPTOR_TAG: &str = "NFFUN";

/// One port group: `size` consecutive ports of one type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NfGroup {
    /// `0` for `int`, `1` for `float`.
    pub type_code: i64,
    /// Number of consecutive ports, at least 1.
    pub size: usize,
}

/// One evaluated `nffunction` descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NfFunDescriptor {
    /// Output groups, in declaration order.
    pub outputs: Vec<NfGroup>,
    /// The four precision variants of the symbol name (`float`, `double`,
    /// `quad`, `fixed`), symbol trees.
    pub names: Vec<TreeId>,
    /// Input groups, in declaration order.
    pub inputs: Vec<NfGroup>,
    /// Header, as written (`<fft.h>` or `"fft.h"`).
    pub include: TreeId,
    /// Library string, as written.
    pub library: TreeId,
}

impl NfFunDescriptor {
    /// Number of scalar inputs.
    #[must_use]
    pub fn input_count(&self) -> usize {
        self.inputs.iter().map(|group| group.size).sum()
    }

    /// Number of scalar outputs.
    #[must_use]
    pub fn output_count(&self) -> usize {
        self.outputs.iter().map(|group| group.size).sum()
    }

    /// Type code of input port `index`.
    #[must_use]
    pub fn input_type(&self, index: usize) -> Option<i64> {
        port_type(&self.inputs, index)
    }

    /// Type code of output port `index`.
    #[must_use]
    pub fn output_type(&self, index: usize) -> Option<i64> {
        port_type(&self.outputs, index)
    }
}

fn port_type(groups: &[NfGroup], mut index: usize) -> Option<i64> {
    for group in groups {
        if index < group.size {
            return Some(group.type_code);
        }
        index -= group.size;
    }
    None
}

/// Returns the three children of an `NFFUN` descriptor:
/// `(signature, incfile, libfile)`.
#[must_use]
pub fn match_nffunction_node(arena: &TreeArena, id: TreeId) -> Option<(TreeId, TreeId, TreeId)> {
    let node = arena.node(id)?;
    let NodeKind::Tag(tag_id) = node.kind else {
        return None;
    };
    if arena.tag_name(tag_id)? != NFFUN_DESCRIPTOR_TAG {
        return None;
    }
    let [signature, incfile, libfile] = node.children.as_slice() else {
        return None;
    };
    Some((*signature, *incfile, *libfile))
}

/// The `(type, size)` trees of the groups of one list.
pub type NfGroupTrees = Vec<(TreeId, TreeId)>;

/// Returns the `[type, size]` group trees of an `NFFUN` descriptor (outputs,
/// the name list, inputs), whatever the size expressions are.
#[must_use]
pub fn nffunction_group_trees(
    arena: &TreeArena,
    id: TreeId,
) -> Option<(NfGroupTrees, TreeId, NfGroupTrees)> {
    let (signature, _, _) = match_nffunction_node(arena, id)?;
    let [outputs, names, inputs] = list_to_vec(arena, signature)?[..] else {
        return None;
    };
    let groups = |list: TreeId| -> Option<NfGroupTrees> {
        list_to_vec(arena, list)?
            .into_iter()
            .map(|group| match list_to_vec(arena, group)?[..] {
                [kind, size] => Some((kind, size)),
                _ => None,
            })
            .collect()
    };
    Some((groups(outputs)?, names, groups(inputs)?))
}

/// Decodes an evaluated `NFFUN` descriptor; `None` when it is malformed or a
/// size is not a positive integer constant.
#[must_use]
pub fn decode_nffunction(arena: &TreeArena, id: TreeId) -> Option<NfFunDescriptor> {
    let (_, incfile, libfile) = match_nffunction_node(arena, id)?;
    let (outputs, names, inputs) = nffunction_group_trees(arena, id)?;
    let groups = |trees: Vec<(TreeId, TreeId)>| -> Option<Vec<NfGroup>> {
        trees
            .into_iter()
            .map(|(kind, size)| {
                let size = usize::try_from(tree_to_int(arena, size)?).ok()?;
                (size > 0).then_some(NfGroup {
                    type_code: tree_to_int(arena, kind)?,
                    size,
                })
            })
            .collect()
    };
    Some(NfFunDescriptor {
        outputs: groups(outputs)?,
        names: list_to_vec(arena, names)?,
        inputs: groups(inputs)?,
        include: incfile,
        library: libfile,
    })
}
