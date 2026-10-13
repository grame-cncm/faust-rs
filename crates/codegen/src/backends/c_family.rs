//! Shared emission helpers for the C-family textual backends (`c`, `cpp`).
//!
//! # Purpose
//! `c` and `cpp` are near-parallel implementations that track each other
//! function for function (see
//! `porting/c-family-emitter-core-plan-2026-07-04-en.md` for the full
//! duplication analysis and the drift this caused). This module is the shared
//! core: Phase 1 moved the syntax-parameterless functions
//! ([`emit_binop`]/[`emit_binop_expr`]) verbatim; Phase 2 introduced the
//! [`CFamilySyntax`] descriptor and moved the pure leaf-lookup functions
//! ([`emit_type`], [`emit_static_tables`], [`trim_float`], [`format_float32`],
//! [`string_literal`]). Functions whose per-language variation is behavioral
//! rather than a token leaf (variable-reference rendering, function-name
//! rewriting, the DSP lifecycle shells) stay in `cpp`/`c`.
//!
//! # Invariant
//! Functions here keep `cpp`'s and `c`'s generated output byte-identical to
//! what each backend emitted separately, with two deliberate exceptions fixed
//! by Phase 2 unification (both verified against the upstream C++ compiler as
//! oracle; see the plan document §2.3/§2.4 and §4 Phase 2 outcome):
//! - [`trim_float`] normalizes `-0.0` to `"0.0"` — previously only `c` (and
//!   `julia`) did; upstream emits `0.0f` for a folded negative zero.
//! - [`string_literal`] escapes `\r`/`\t` — previously only `c` (and `julia`)
//!   did; `cpp` emitted the raw bytes into the literal.
//!
//! # Source provenance (C++)
//! Upstream `compiler/generator/Text.hh` plays the same
//! role for every one of upstream's textual backends: one shared
//! literal/operator-formatting module instead of one copy per backend.

use std::fmt::Write as _;

use super::literals::{Digits, NegativeZero, RealSpelling, StringDialect, quoted_string};

use fir::{AccessType, FirBinOp, FirDependencyKind, FirId, FirMatch, FirStore, FirType, match_fir};
use std::collections::BTreeSet;

/// The headers and libraries a module's foreign functions and variables
/// depend on, over its `globals` and, recursively, its sub-modules'.
///
/// C++ provenance: `CodeContainer::collectIncludeFile` / `collectLibrary`,
/// which merge the sub-containers' sets into one `std::set` each, so the
/// order is byte order and a dependency appears once.
#[derive(Debug, Default)]
pub(crate) struct ForeignDependencies {
    includes: BTreeSet<String>,
    libraries: BTreeSet<String>,
}

impl ForeignDependencies {
    /// Collects the `DeclareDependency` nodes of `module` (a `Module` or a
    /// `SubModule`) and of its nested sub-modules.
    pub(crate) fn of(store: &FirStore, module: FirId) -> Self {
        let mut deps = Self::default();
        deps.collect(store, module);
        deps
    }

    fn collect(&mut self, store: &FirStore, module: FirId) {
        let (globals, sub_modules) = match match_fir(store, module) {
            FirMatch::Module {
                globals,
                sub_modules,
                ..
            }
            | FirMatch::SubModule {
                globals,
                sub_modules,
                ..
            } => (globals, sub_modules),
            _ => return,
        };
        if let FirMatch::Block(items) = match_fir(store, globals) {
            for item in items {
                if let FirMatch::DeclareDependency { kind, name } = match_fir(store, item) {
                    match kind {
                        FirDependencyKind::Include => self.includes.insert(name),
                        FirDependencyKind::Library => self.libraries.insert(name),
                    };
                }
            }
        }
        if let FirMatch::Block(subs) = match_fir(store, sub_modules) {
            for sub in subs {
                self.collect(store, sub);
            }
        }
    }

    /// Writes the libraries as a comment and the headers as `#include`
    /// lines, as C++ `printLibrary` then `printIncludeFile` do, leaving out
    /// the headers of `already_included` (the backend's own prelude).
    /// Nothing is linked: the comment tells the user what to link with.
    pub(crate) fn emit(&self, out: &mut String, already_included: &[&str]) {
        if !self.libraries.is_empty() {
            let names: Vec<&str> = self.libraries.iter().map(String::as_str).collect();
            let _ = writeln!(out, "/* link with : {} */", names.join(", "));
        }
        for include in &self.includes {
            if !already_included.contains(&include.as_str()) {
                let _ = writeln!(out, "#include {include}");
            }
        }
    }
}

/// Syntax parameters distinguishing the C-family textual backends (`c`, `cpp`).
///
/// Every field is a fixed token leaf, not behavior — plain data, matching the
/// style already used by `CppOptions`/`COptions`. Each per-language module
/// owns one `const` instance and threads it through the shared emission
/// functions in this module. Leaves that are runtime-configurable
/// (`quad_type_name`/`fixed_type_name`) stay in the per-language `Options`
/// structs and are passed alongside the descriptor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CFamilySyntax {
    /// Spelling for `FirType::Bool` (`"bool"` in C++, `"int"` in C).
    pub bool_type: &'static str,
    /// Spelling for `FirType::UI` (`"UI*"` in C++, `"UIGlue*"` in C).
    pub ui_type: &'static str,
    /// Spelling for `FirType::Meta` (`"Meta*"` in C++, `"MetaGlue*"` in C).
    pub meta_type: &'static str,
    /// Keyword order for a top-level static const array declaration
    /// (`"const static"` in C++, `"static const"` in C — cosmetic, kept
    /// data-driven so it is never hand-duplicated again).
    pub static_table_keywords: &'static str,
    /// Spelling for a true `FirMatch::Bool` literal (`"true"` in C++, `"1"` in C).
    pub bool_true: &'static str,
    /// Spelling for a false `FirMatch::Bool` literal (`"false"` in C++, `"0"` in C).
    pub bool_false: &'static str,
    /// Spelling for `FirMatch::NullValue` (`"nullptr"` in C++, `"NULL"` in C).
    pub null_value: &'static str,
    /// Extra leading argument for UI glue calls taking further arguments
    /// (`"ui_interface->uiInterface, "` in C, where the glue struct threads an
    /// explicit interface handle; `""` in C++, where `ui_interface` is an
    /// object).
    pub ui_glue_arg: &'static str,
    /// Same glue handle when it is the *only* argument (`closeBox`):
    /// `"ui_interface->uiInterface"` in C, `""` in C++.
    pub ui_glue_solo: &'static str,
    /// Opening token of the `FAUSTFLOAT` conversion wrapped around UI widget
    /// numeric arguments (`"FAUSTFLOAT("` in C++ — functional-cast style,
    /// matching upstream `cast2FAUSTFLOAT`; `"(FAUSTFLOAT)"` in C).
    pub faustfloat_cast_open: &'static str,
    /// Closing token of the `FAUSTFLOAT` conversion (`")"` in C++, `""` in C).
    pub faustfloat_cast_close: &'static str,
    /// Whether the `default:` arm of a `switch` emits a `break;` (`true` in
    /// C, `false` in C++ — a pre-existing cosmetic divergence preserved
    /// data-driven; see the plan document §2.8).
    pub switch_default_break: bool,
}

/// The helper reading the bits of a `float` as an `int` (`-ftz 2`).
pub(crate) const FLOAT_BITS_HELPER: &str = "faust_float_bits";
/// The helper reading the bits of a `double` as an `int64_t` (`-ftz 2`).
pub(crate) const DOUBLE_BITS_HELPER: &str = "faust_double_bits";

/// Whether `module` contains a `Bitcast`, so its C/C++ header must declare
/// the bit-reading helpers. `-ftz 2` is the one producer of bitcasts, so
/// this is the C++ `gGlobal->gFTZMode == 2` test of
/// `CCodeContainer::produceClass` / `CPPCodeContainer::produceClass`, read
/// from the code itself.
pub(crate) fn module_uses_bitcast(store: &FirStore, module: FirId) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![module];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if matches!(match_fir(store, id), FirMatch::Bitcast { .. }) {
            return true;
        }
        stack.extend(fir::fir_match_children(store, id));
    }
    false
}

/// Declares `faust_float_bits` / `faust_double_bits`, which read the bits of
/// a real through `memcpy`: valid on any expression, without breaking strict
/// aliasing, and compiled to a register move.
///
/// Token for token the block of upstream `CPPCodeContainer::produceClass` /
/// `CCodeContainer::produceClass` (Faust 2.95.1, commit `6eb72a052`, issue
/// #1407), with its `FAUST_FLOAT_BITS` guard: several DSPs, from either
/// compiler, can share one translation unit, and the C++ `inline` bodies stay
/// one definition across units. `c_style` selects the C spelling (`static
/// inline`, `<stdint.h>` / `<string.h>`, unqualified `memcpy`).
pub(crate) fn emit_float_bits_helpers(out: &mut String, c_style: bool) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "#ifndef FAUST_FLOAT_BITS");
    let _ = writeln!(out, "#define FAUST_FLOAT_BITS");
    if c_style {
        let _ = writeln!(out, "#include <stdint.h>");
        let _ = writeln!(out, "#include <string.h>");
        let _ = writeln!(
            out,
            "static inline int {FLOAT_BITS_HELPER}(float x) {{ int r; memcpy(&r, &x, sizeof(r)); return r; }}"
        );
        let _ = writeln!(
            out,
            "static inline int64_t {DOUBLE_BITS_HELPER}(double x) {{ int64_t r; memcpy(&r, &x, sizeof(r)); return r; }}"
        );
    } else {
        let _ = writeln!(out, "#include <cstdint>");
        let _ = writeln!(out, "#include <cstring>");
        let _ = writeln!(
            out,
            "inline int {FLOAT_BITS_HELPER}(float x) {{ int r; std::memcpy(&r, &x, sizeof(r)); return r; }}"
        );
        let _ = writeln!(
            out,
            "inline int64_t {DOUBLE_BITS_HELPER}(double x) {{ int64_t r; std::memcpy(&r, &x, sizeof(r)); return r; }}"
        );
    }
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
}

/// Rendering mode for statement/expression emission.
///
/// `Compute` enables the subset of formatting rules that are specific to the
/// sample loop and output buffer writes. `Metadata` and `Ui` preserve the C++
/// split between `m->declare(...)` in `metadata()` and
/// `ui_interface->declare(...)` in `buildUserInterface()`.
///
/// Shared by the `c` and `cpp` backends (the two per-backend copies were
/// identical); the mode is threaded through [`emit_stmt_common`] and only
/// *read* by the per-language `AddMetaDeclare` arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmitMode {
    Default,
    Metadata,
    Ui,
    Compute,
}

/// Builds the C++-ordered compilation metadata stream for C-family callbacks.
///
/// Source provenance: C++ `CPPCodeContainer::produceMetadata` and
/// `CCodeContainer::produceMetadata` iterate `gMetaDataSet` in key order.
/// Rust carries source metadata explicitly in backend options and inserts the
/// mandatory source identity entries here before applying the same stable key
/// ordering. Equal keys use value order and duplicate entries collapse, like
/// the C++ metadata sets (`author` followed by any derived `contributor`
/// entries).
pub(crate) fn ordered_compilation_metadata(
    entries: &[(String, String)],
    filename: String,
    name: String,
) -> Vec<(String, String)> {
    let mut ordered = entries.to_vec();
    if !ordered.iter().any(|(key, _)| key == "filename") {
        ordered.push(("filename".to_owned(), filename));
    }
    if !ordered.iter().any(|(key, _)| key == "name") {
        ordered.push(("name".to_owned(), name));
    }
    ordered.sort();
    ordered.dedup();
    let mut saw_author = false;
    for (key, _) in &mut ordered {
        if key == "author" {
            if saw_author {
                *key = "contributor".to_owned();
            }
            saw_author = true;
        }
    }
    ordered
}

/// One scalar state-field initialization that must be replayed by the
/// synthesized `instanceResetUserInterface` fallback when the FIR module does
/// not supply an explicit body (shared by `c` and `cpp`; `julia` implements
/// the same pattern independently).
#[derive(Debug, Clone)]
pub(crate) struct StructInit {
    pub name: String,
    pub typ: FirType,
    pub init: FirId,
}

/// One table declaration plus its initializer payload, replayed element by
/// element by the same reset fallback as [`StructInit`].
#[derive(Clone, Debug)]
pub(crate) struct TableInit {
    pub name: String,
    pub access: AccessType,
    pub elem_type: FirType,
    pub values: Vec<FirId>,
}

/// Collects scalar struct/global initializers used by reset lifecycle
/// fallbacks.
///
/// `invalid_section` builds the caller's backend error when a state section
/// is not a FIR block (each backend owns its stable error codes).
pub(crate) fn collect_struct_initializers<E>(
    store: &FirStore,
    dsp_struct: FirId,
    globals: FirId,
    invalid_section: impl Fn(FirId) -> E,
) -> Result<Vec<StructInit>, E> {
    let mut out = Vec::new();
    for section in [dsp_struct, globals] {
        let FirMatch::Block(items) = match_fir(store, section) else {
            return Err(invalid_section(section));
        };
        for item in items {
            if let FirMatch::DeclareVar {
                name,
                typ,
                init: Some(init),
                ..
            } = match_fir(store, item)
            {
                out.push(StructInit { name, typ, init });
            }
        }
    }
    Ok(out)
}

/// Collects table initializers from FIR state declarations, for the same
/// reset fallback as [`collect_struct_initializers`].
pub(crate) fn collect_table_initializers<E>(
    store: &FirStore,
    dsp_struct: FirId,
    globals: FirId,
    invalid_section: impl Fn(FirId) -> E,
) -> Result<Vec<TableInit>, E> {
    let mut out = Vec::new();
    for section in [dsp_struct, globals] {
        let FirMatch::Block(items) = match_fir(store, section) else {
            return Err(invalid_section(section));
        };
        for item in items {
            if let FirMatch::DeclareTable {
                name,
                access,
                elem_type,
                values,
            } = match_fir(store, item)
            {
                out.push(TableInit {
                    name,
                    access,
                    elem_type,
                    values,
                });
            }
        }
    }
    Ok(out)
}

/// Recursion seam into a caller's block/statement emitter: the caller's
/// environment (`store`, `Options`, module name) is captured by the closure;
/// `out`, the node id, the indent, and the mode are passed per call so their
/// mutable borrows stay with the shared driver.
pub(crate) type EmitNodeFn<'a, E> =
    &'a dyn Fn(&mut String, FirId, usize, &mut EmitMode) -> Result<(), E>;

/// Per-language seams for the shared statement emitter [`emit_stmt_common`].
///
/// Same design as [`CFamilyValueCtx`]: plain fn pointers for capture-free
/// per-language rendering rules, `&dyn Fn` for the seams that need the
/// caller's `Options`/`module_name` environment. `out`/`mode` are passed per
/// call (not captured) so the mutable borrows stay with the shared driver.
pub(crate) struct CFamilyStmtCtx<'a, E> {
    /// Fixed token leaves for this language.
    pub syntax: &'a CFamilySyntax,
    /// Renders a variable reference under its storage class (see
    /// [`CFamilyValueCtx::var_ref`]).
    pub var_ref: fn(&str, AccessType) -> String,
    /// Renders the increment expression of a non-reverse `ForLoop`
    /// (`i += step` in C++, `i = i + step` in C — both goldens preserved).
    pub for_loop_step: fn(&str, &str) -> String,
    /// Renders the increment expression of a non-reverse `SimpleForLoop`
    /// (`++i` in C++, `i = i + 1` in C).
    pub simple_loop_increment: fn(&str) -> String,
    /// Renders `type name` declarations with array suffixes (the caller's
    /// `emit_named_type` wrapper).
    pub render_named_type: &'a dyn Fn(&FirType, &str) -> String,
    /// Renders a void call as a bare statement, or `None` to fall back to the
    /// generic dropped-value form. This is the seam where `cpp` emits
    /// `sig0->fill…(…)` and `c` emits `fill…(sig0, …)`.
    pub render_void_call: &'a dyn Fn(&str, &[FirId]) -> Option<String>,
    /// Renders a FIR type (the caller's `emit_type` wrapper).
    pub render_type: &'a dyn Fn(&FirType) -> String,
    /// Renders a FIR value expression (the caller's `emit_value` wrapper).
    pub render_value: &'a dyn Fn(FirId) -> Result<String, E>,
    /// Recurses into the caller's block emitter (`emit_block_with_mode`).
    pub emit_block: EmitNodeFn<'a, E>,
    /// Recurses into the caller's statement emitter, so per-language arms
    /// stay visible under shared containers (`Control`).
    pub emit_stmt: EmitNodeFn<'a, E>,
}

/// Per-language seams for the shared value-expression emitter
/// [`emit_value_common`].
///
/// Everything a value arm needs beyond fixed token leaves lives here:
/// variable-reference rendering, function-name rewriting, type rendering (the
/// caller's `Options`-aware `emit_type` wrapper), and recursion back through
/// the caller's own `emit_value` so per-language extra arms stay visible to
/// nested sub-expressions. `E` is the caller's backend error type — the
/// shared core never constructs errors itself (see [`emit_value_common`]'s
/// `None` contract).
pub(crate) struct CFamilyValueCtx<'a, E> {
    /// Fixed token leaves for this language.
    pub syntax: &'a CFamilySyntax,
    /// Renders a variable reference under its storage class
    /// (`dsp->name` for `AccessType::Struct` in C; bare `name` in C++,
    /// where `this` is implicit).
    pub var_ref: fn(&str, AccessType) -> String,
    /// Rewrites a bare FIR function-call name to this language's spelling
    /// (`std::` prefixing in C++; `min_i`/`max_i` aliases and `std::`
    /// stripping in C).
    pub fun_name: fn(&str) -> String,
    /// Renders a FIR type with the caller's configured `Quad`/`FixedPoint`
    /// spellings (the caller's `emit_type` wrapper).
    pub render_type: &'a dyn Fn(&FirType) -> String,
    /// Recurses into the caller's own `emit_value`, so language-only arms
    /// (e.g. C++'s `Quad`/array literals) keep working inside shared arms.
    pub recurse: &'a dyn Fn(FirId) -> Result<String, E>,
}

/// Maps one FIR binary operator to its C-family infix token spelling.
///
/// Shared verbatim by `c` and `cpp`: both languages use the same infix
/// operator tokens for every `FirBinOp` variant (including logical/arithmetic
/// right shift, which both render as `>>` and disambiguate in
/// [`emit_binop_expr`]).
#[must_use]
pub(crate) fn emit_binop(op: FirBinOp) -> &'static str {
    super::textual::c_like_token(op)
}

/// Renders one FIR binary operator expression as a parenthesized C-family
/// expression string.
///
/// `FirBinOp::LRsh` (logical/unsigned right shift) needs an explicit
/// `uint32_t`/`int32_t` round-trip in both `c` and `cpp` because neither
/// language's `>>` on a signed `int32_t` operand is guaranteed to be a
/// logical shift; every other operator renders as a plain infix expression
/// via [`emit_binop`].
#[must_use]
/// Drops one redundant outer parenthesis layer from a rendered `if`/`while`
/// head condition: the statement syntax supplies its own parentheses, and
/// `if ((a == b))` trips clang's `-Wparentheses-equality`. Strips only when
/// the leading parenthesis closes at the final character, i.e. actually
/// wraps the whole expression.
pub(crate) fn unwrap_condition(cond: &str) -> &str {
    let bytes = cond.as_bytes();
    if bytes.first() != Some(&b'(') || bytes.last() != Some(&b')') {
        return cond;
    }
    let mut depth = 0_usize;
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return if index == bytes.len() - 1 {
                        &cond[1..bytes.len() - 1]
                    } else {
                        cond
                    };
                }
            }
            _ => {}
        }
    }
    cond
}

pub(crate) fn emit_binop_expr(op: FirBinOp, lhs: &str, rhs: &str, typ: &FirType) -> String {
    match op {
        FirBinOp::LRsh => format!("((int32_t)(((uint32_t)({lhs})) >> ({rhs})))"),
        // Integer add/sub/mul must wrap in two's complement — the semantics
        // every other backend already makes explicit (Rust `wrapping_*`,
        // Julia `faust_wrap_int32`, WASM/Cranelift by spec) and that the
        // noise LCG (`1103515245 * i + 12345`) relies on. Signed overflow is
        // UB in C/C++ (Apple clang 21 miscompiles the table-fill LCG at
        // -O2/-O3 without this), so these render as the `faust_wrap_*`
        // helpers both preambles define: the arithmetic runs on `uint32_t`
        // (defined modulo 2^32) and converts back.
        FirBinOp::Add if *typ == FirType::Int32 => format!("faust_wrap_add({lhs}, {rhs})"),
        FirBinOp::Sub if *typ == FirType::Int32 => format!("faust_wrap_sub({lhs}, {rhs})"),
        FirBinOp::Mul if *typ == FirType::Int32 => format!("faust_wrap_mul({lhs}, {rhs})"),
        _ => format!("({lhs} {} {rhs})", emit_binop(op)),
    }
}

/// Whether `op` on operands of type `typ` renders as a plain infix
/// expression in [`emit_binop_expr`]: every operator except the logical
/// right shift and the wrapping `Int32` add/sub/mul, which render as calls.
fn is_infix(op: FirBinOp, typ: &FirType) -> bool {
    !(op == FirBinOp::LRsh
        || (*typ == FirType::Int32 && matches!(op, FirBinOp::Add | FirBinOp::Sub | FirBinOp::Mul)))
}

/// C++ `gBinOpTable[op]->fPriority` (`compiler/signals/binop.cpp`).
fn binop_priority(op: FirBinOp) -> u8 {
    match op {
        FirBinOp::Mul | FirBinOp::Div | FirBinOp::Rem => 8,
        FirBinOp::Add | FirBinOp::Sub => 7,
        FirBinOp::Lsh | FirBinOp::ARsh | FirBinOp::LRsh => 6,
        FirBinOp::Gt | FirBinOp::Lt | FirBinOp::Ge | FirBinOp::Le => 5,
        FirBinOp::Eq | FirBinOp::Ne => 4,
        FirBinOp::And => 3,
        FirBinOp::Xor => 2,
        FirBinOp::Or => 1,
    }
}

/// C++ `TextInstVisitor::special`: the operators whose operands are always
/// parenthesized, to silence compiler warnings (comparisons, `<<`, `>>`,
/// `&`, `|`).
fn binop_special(op: FirBinOp) -> bool {
    op.is_comparison()
        || matches!(
            op,
            FirBinOp::Lsh | FirBinOp::ARsh | FirBinOp::And | FirBinOp::Or
        )
}

/// C++ `TextInstVisitor::leftArgNeedsParentheses` /
/// `rightArgNeedsParentheses` (`compiler/generator/text_instructions.hh`,
/// without `-fp`) for a binary operand `child` of `parent`.
///
/// A left operand needs parentheses only when its priority is lower. A
/// right operand also needs them at equal priority, except under the same
/// associative operator (`+`, `*`): `a + (b + c)` prints `a + b + c`, which
/// C evaluates as `(a + b) + c`. That regrouping is C++ Faust's own, kept
/// for parity by user decision (2026-12-04, DIFF-BEH-036): it keeps a long
/// right-nested sum flat, where full parentheses nested past what clang's
/// parser survives.
fn operand_needs_parens(parent: FirBinOp, child: FirBinOp, left: bool) -> bool {
    if binop_special(parent) || binop_special(child) {
        return true;
    }
    let (p0, p1) = (binop_priority(parent), binop_priority(child));
    if left {
        p0 > p1
    } else {
        !(p0 < p1 || (parent == child && matches!(parent, FirBinOp::Add | FirBinOp::Mul)))
    }
}

/// One operand of an infix expression: a binary infix operand the C++ rule
/// leaves bare is rendered without its outer parentheses, anything else
/// through `ctx.recurse` (self-delimited: atoms, calls, casts, `(-x)`, and
/// infix expressions with their outer pair).
fn emit_operand<E>(
    store: &FirStore,
    ctx: &CFamilyValueCtx<'_, E>,
    parent: FirBinOp,
    child: FirId,
    left: bool,
) -> Result<String, E> {
    if let FirMatch::BinOp { op, lhs, rhs, typ } = match_fir(store, child)
        && is_infix(op, &typ)
        && !operand_needs_parens(parent, op, left)
    {
        return emit_infix(store, ctx, op, lhs, rhs);
    }
    (ctx.recurse)(child)
}

/// The text of an infix expression without its outer parentheses.
fn emit_infix<E>(
    store: &FirStore,
    ctx: &CFamilyValueCtx<'_, E>,
    op: FirBinOp,
    lhs: FirId,
    rhs: FirId,
) -> Result<String, E> {
    let lhs = emit_operand(store, ctx, op, lhs, true)?;
    let rhs = emit_operand(store, ctx, op, rhs, false)?;
    Ok(format!("{lhs} {} {rhs}", emit_binop(op)))
}

/// Renders a FIR type into its C-family spelling.
///
/// All structural rendering (pointers, arrays, vectors, function types) is
/// identical between `c` and `cpp`; the three leaves that differ
/// (`Bool`/`UI`/`Meta`) come from `syntax`, and the two runtime-configurable
/// leaves (`Quad`/`FixedPoint`) come from the caller's `Options` struct as
/// `quad`/`fixed`.
///
/// FIR handle kinds (`Sound`/`UI`/`Meta`) are already pointer-shaped at the
/// type-model level, so `Ptr(UI)` renders as a double pointer.
#[must_use]
pub(crate) fn emit_type(typ: &FirType, syntax: &CFamilySyntax, quad: &str, fixed: &str) -> String {
    match typ {
        FirType::Int32 => "int".to_owned(),
        FirType::Int64 => "long long".to_owned(),
        FirType::Float32 => "float".to_owned(),
        FirType::Float64 => "double".to_owned(),
        FirType::FaustFloat => "FAUSTFLOAT".to_owned(),
        FirType::Quad => quad.to_owned(),
        FirType::FixedPoint => fixed.to_owned(),
        FirType::Bool => syntax.bool_type.to_owned(),
        FirType::Void => "void".to_owned(),
        FirType::Obj => "void*".to_owned(),
        FirType::Sound => "Soundfile*".to_owned(),
        FirType::UI => syntax.ui_type.to_owned(),
        FirType::Meta => syntax.meta_type.to_owned(),
        FirType::Ptr(inner) => format!("{}*", emit_type(inner, syntax, quad, fixed)),
        FirType::Array(inner, size) => format!("{}[{size}]", emit_type(inner, syntax, quad, fixed)),
        FirType::Vector(inner, lanes) => {
            format!("Vec<{},{lanes}>", emit_type(inner, syntax, quad, fixed))
        }
        FirType::Struct(name, _fields) => name.clone(),
        FirType::Fun { args, ret } => {
            let args = args
                .iter()
                .map(|arg| emit_type(arg, syntax, quad, fixed))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}({args})", emit_type(ret, syntax, quad, fixed))
        }
    }
}

/// Formats one `f64` as a C-family floating literal.
///
/// Rust's `Display` formatting emits the shortest round-trippable decimal and
/// the code appends `.0` for integral-looking values. Special values use the
/// `math.h` spellings (`NAN`, `INFINITY`, `-INFINITY`), and negative zero is
/// normalized to `"0.0"` — matching the upstream C++ compiler, which emits
/// `0.0f` for a constant folded to `-0.0`.
#[must_use]
pub(crate) fn trim_float(value: f64) -> String {
    C_FAMILY_REAL.format(value)
}

/// The C/C++ spelling of a real literal: `<math.h>`'s `NAN`/`INFINITY`,
/// shortest digits, folded negative zero written `0.0` (upstream parity).
pub(crate) const C_FAMILY_REAL: RealSpelling = RealSpelling {
    nan: "NAN",
    pos_inf: "INFINITY",
    neg_inf: "-INFINITY",
    digits: Digits::Shortest,
    negative_zero: NegativeZero::Normalize,
};

/// Formats one single-precision value as a C-family `float` literal
/// (`{value}f`), delegating special values to [`trim_float`] unsuffixed.
#[must_use]
pub(crate) fn format_float32(value: f64) -> String {
    if !value.is_finite() {
        return trim_float(value);
    }
    format!("{}f", trim_float(value))
}

/// Escapes a Rust string into a C-family double-quoted string literal.
///
/// Escapes `\`, `"`, `\n`, `\r`, and `\t`; used for user-authored strings
/// (UI labels, metadata keys/values, soundfile URLs), which the faust-rs
/// pipeline passes through verbatim, so control characters can genuinely
/// reach the emitter.
#[must_use]
pub(crate) fn string_literal(input: &str) -> String {
    quoted_string(input, StringDialect::C)
}

/// Emits `DeclareTable(AccessType::Static)` nodes as static const arrays with
/// inline initializers, placed before the class/struct definition.
///
/// The declaration keyword order comes from `syntax.static_table_keywords`;
/// element types render through the shared [`emit_type`]; element values
/// render through the caller's `render_value` (value emission is still
/// per-backend until the plan's Phase 3), which also carries the caller's
/// error type `E`.
pub(crate) fn emit_static_tables<E>(
    store: &FirStore,
    out: &mut String,
    syntax: &CFamilySyntax,
    quad: &str,
    fixed: &str,
    block: FirId,
    mut render_value: impl FnMut(FirId) -> Result<String, E>,
) -> Result<(), E> {
    let FirMatch::Block(stmts) = match_fir(store, block) else {
        return Ok(());
    };
    let keywords = syntax.static_table_keywords;
    for stmt in stmts {
        // A generated table filled at initialization time is declared with its
        // size and no initializer, and must not be `const`: `classInit` writes
        // it. C++ parity: `static float ftbl0mydspSIG0[65536];`
        if let FirMatch::DeclareVar {
            name,
            typ: FirType::Array(elem, size),
            init: None,
            ..
        } = match_fir(store, stmt)
        {
            let type_str = emit_type(&elem, syntax, quad, fixed);
            let _ = writeln!(out, "static {type_str} {name}[{size}];");
            continue;
        }
        if let FirMatch::DeclareTable {
            name,
            elem_type,
            values,
            ..
        } = match_fir(store, stmt)
        {
            let type_str = emit_type(&elem_type, syntax, quad, fixed);
            let n = values.len();
            if n == 0 {
                let _ = writeln!(out, "{keywords} {type_str} {name}[0] = {{}};");
            } else {
                let _ = write!(out, "{keywords} {type_str} {name}[{n}] = {{");
                for (i, v) in values.iter().enumerate() {
                    if i > 0 {
                        let _ = write!(out, ", ");
                    }
                    let rendered = render_value(*v)?;
                    let _ = write!(out, "{rendered}");
                }
                let _ = writeln!(out, "}};");
            }
        }
    }
    Ok(())
}

/// Emits the static declarations of a `-mem0` module.
///
/// Under `-mem0` a generated table is not a static array but a pointer the
/// host allocator fills (`static float* ftbl0 = NULL;`), and anything other
/// than a table, a pointer slot or a `NullStatement` is refused: the
/// allocation plan only knows those. `unsupported` builds the caller's error
/// for the refused node.
pub(crate) fn emit_static_tables_mem0<E>(
    store: &FirStore,
    out: &mut String,
    syntax: &CFamilySyntax,
    block: FirId,
    render_type: impl Fn(&FirType) -> String,
    mut render_value: impl FnMut(FirId) -> Result<String, E>,
    unsupported: impl FnOnce(FirId, String) -> E,
) -> Result<(), E> {
    let FirMatch::Block(items) = match_fir(store, block) else {
        return Ok(());
    };
    for item in items {
        if let FirMatch::DeclareVar {
            name,
            typ: FirType::Array(elem, _),
            access: AccessType::Static,
            init: None,
        } = match_fir(store, item)
        {
            let _ = writeln!(
                out,
                "static {}* {name} = {};",
                render_type(&elem),
                syntax.null_value
            );
            continue;
        }
        match match_fir(store, item) {
            FirMatch::DeclareTable {
                name,
                elem_type,
                values,
                ..
            } => {
                let rendered = values
                    .iter()
                    .map(|value| render_value(*value))
                    .collect::<Result<Vec<_>, _>>()?;
                let _ = writeln!(
                    out,
                    "{} {} {name}[{}] = {{{}}};",
                    syntax.static_table_keywords,
                    render_type(&elem_type),
                    values.len(),
                    rendered.join(", ")
                );
            }
            FirMatch::NullStatement => {}
            other => {
                return Err(unsupported(
                    item,
                    format!("unsupported static declaration in mem0: {other:?}"),
                ));
            }
        }
    }
    Ok(())
}

/// Renders a C/C++ declarator: `<base type> <name><array suffix>`.
///
/// C array bounds are part of the declarator, not the type prefix (`float
/// buf[8];`, not `float[8] buf;`), so an array-typed declaration peels the
/// bracketed suffixes off before rendering the element type.
pub(crate) fn emit_named_type(
    typ: &FirType,
    name: &str,
    syntax: &CFamilySyntax,
    quad: &str,
    fixed: &str,
) -> String {
    let mut suffix = String::new();
    let mut base = typ;
    while let FirType::Array(inner, size) = base {
        let _ = write!(suffix, "[{size}]");
        base = inner;
    }
    format!("{} {name}{suffix}", emit_type(base, syntax, quad, fixed))
}

/// Returns the `(variable, sub-module)` pairs allocated inside one block.
///
/// The FIR carries the allocation but not the release: freeing is bound to how
/// each language allocates, and upstream itself skips it for Rust, Julia and
/// AssemblyScript. C pairs `calloc` with `free`, C++ emits `delete<Sub>(sigN)`,
/// once the fill has run.
pub(crate) fn allocated_sub_containers(store: &FirStore, block: FirId) -> Vec<(String, String)> {
    let FirMatch::Block(items) = match_fir(store, block) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| match match_fir(store, item) {
            FirMatch::DeclareVar {
                name,
                init: Some(init),
                ..
            } => match match_fir(store, init) {
                FirMatch::NewDsp { name: sub, .. } => Some((name, sub)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Emits the FIR value arms shared verbatim (modulo [`CFamilyValueCtx`]
/// seams) by `c` and `cpp`.
///
/// # Contract
/// Returns `None` when `value` is not one of the shared arms — the caller
/// then handles its language-only arms (C++'s `Quad`/`FixedPoint`/array
/// literals, `NewDsp`) or produces its own unsupported-node error.
/// This keeps each backend's error behavior and language-only surface exactly
/// where it was: the shared core owns only the intersection, plus the
/// per-drift closures decided with their own oracle checks — `Bitcast`
/// (DRIFT 2, plan §2.2) is shared here, as a call of the
/// `faust_float_bits` / `faust_double_bits` helpers that
/// [`emit_float_bits_helpers`] declares (the upstream form since Faust
/// 2.95.1, issue #1407).
pub(crate) fn emit_value_common<E>(
    store: &FirStore,
    ctx: &CFamilyValueCtx<'_, E>,
    value: FirId,
) -> Option<Result<String, E>> {
    let result = match match_fir(store, value) {
        FirMatch::Int32 { value, .. } => Ok(value.to_string()),
        FirMatch::Int64 { value, .. } => Ok(value.to_string()),
        FirMatch::Float32 { value, .. } => Ok(format_float32(f64::from(value))),
        FirMatch::Float64 { value, .. } => Ok(trim_float(value)),
        FirMatch::Bool { value, .. } => Ok(if value {
            ctx.syntax.bool_true
        } else {
            ctx.syntax.bool_false
        }
        .to_owned()),
        FirMatch::LoadVar { name, access, .. } | FirMatch::LoadVarAddress { name, access, .. } => {
            Ok((ctx.var_ref)(&name, access))
        }
        FirMatch::LoadTable {
            name,
            access,
            index,
            ..
        } => match (ctx.recurse)(index) {
            Ok(index) => Ok(format!("{}[{index}]", (ctx.var_ref)(&name, access))),
            Err(err) => Err(err),
        },
        FirMatch::TeeVar {
            name,
            access,
            value,
            ..
        } => match (ctx.recurse)(value) {
            Ok(value) => Ok(format!("({} = {value})", (ctx.var_ref)(&name, access))),
            Err(err) => Err(err),
        },
        FirMatch::BinOp { op, lhs, rhs, typ } if is_infix(op, &typ) => {
            // An infix expression keeps one outer pair, so every other
            // consumer (`-x`, casts, ternaries) can embed it as an atom;
            // inside, operands are parenthesized as C++ does.
            match emit_infix(store, ctx, op, lhs, rhs) {
                Ok(text) => Ok(format!("({text})")),
                Err(err) => Err(err),
            }
        }
        FirMatch::BinOp { op, lhs, rhs, typ } => match ((ctx.recurse)(lhs), (ctx.recurse)(rhs)) {
            (Ok(lhs), Ok(rhs)) => Ok(emit_binop_expr(op, &lhs, &rhs, &typ)),
            (Err(err), _) | (_, Err(err)) => Err(err),
        },
        FirMatch::Neg { value, .. } => match (ctx.recurse)(value) {
            Ok(value) => Ok(format!("(-{value})")),
            Err(err) => Err(err),
        },
        FirMatch::Cast { typ, value } => match (ctx.recurse)(value) {
            Ok(value) => Ok(format!("(({})({value}))", (ctx.render_type)(&typ))),
            Err(err) => Err(err),
        },
        // Only `-ftz 2` creates bitcasts: a real of the internal precision
        // to the integer of its width. The operand is often an expression
        // (`-fTemp0`), whose address cannot be taken, and a pointer pun
        // breaks strict aliasing: the bits are copied by the helpers that
        // `emit_float_bits_helpers` declares in the header (upstream C/C++
        // since 2.95.1, issue #1407). Any other bitcast is left to the
        // caller's unsupported-node error.
        FirMatch::Bitcast { typ, value } => {
            let helper = match typ {
                FirType::Int32 => FLOAT_BITS_HELPER,
                FirType::Int64 => DOUBLE_BITS_HELPER,
                _ => return None,
            };
            match (ctx.recurse)(value) {
                Ok(value) => Ok(format!("{helper}({value})")),
                Err(err) => Err(err),
            }
        }
        FirMatch::Select2 {
            cond,
            then_value,
            else_value,
            ..
        } => {
            match (
                (ctx.recurse)(cond),
                (ctx.recurse)(then_value),
                (ctx.recurse)(else_value),
            ) {
                (Ok(cond), Ok(then_value), Ok(else_value)) => {
                    Ok(format!("({cond} ? {then_value} : {else_value})"))
                }
                (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => Err(err),
            }
        }
        FirMatch::FunCall { name, args, typ } => {
            // A real `max`/`min` is a `faustmax*`/`faustmin*` helper, its
            // operands possibly swapped (upstream Faust 2.95, `minmax`).
            let (callee, args) = match super::c_minmax::real_min_max_call(store, &name, &args, &typ)
            {
                Some((helper, ordered)) => (helper, ordered.to_vec()),
                None => ((ctx.fun_name)(&name), args),
            };
            let mut rendered = Vec::with_capacity(args.len());
            for arg in args {
                match (ctx.recurse)(arg) {
                    Ok(arg) => rendered.push(arg),
                    Err(err) => return Some(Err(err)),
                }
            }
            Ok(format!("{callee}({})", rendered.join(", ")))
        }
        FirMatch::NullValue { .. } => Ok(ctx.syntax.null_value.to_owned()),
        FirMatch::LoadSoundfileLength { var, part } => match (ctx.recurse)(part) {
            Ok(part) => Ok(format!(
                "{}->fLength[{part}]",
                (ctx.var_ref)(&var, AccessType::Struct)
            )),
            Err(err) => Err(err),
        },
        FirMatch::LoadSoundfileRate { var, part } => match (ctx.recurse)(part) {
            Ok(part) => Ok(format!(
                "{}->fSR[{part}]",
                (ctx.var_ref)(&var, AccessType::Struct)
            )),
            Err(err) => Err(err),
        },
        FirMatch::LoadSoundfileChannels { var } => Ok(format!(
            "{}->fChannels",
            (ctx.var_ref)(&var, AccessType::Struct)
        )),
        FirMatch::LoadSoundfileBuffer {
            var,
            chan,
            part,
            idx,
            ..
        } => match ((ctx.recurse)(chan), (ctx.recurse)(part), (ctx.recurse)(idx)) {
            (Ok(chan), Ok(part), Ok(idx)) => {
                let sf = (ctx.var_ref)(&var, AccessType::Struct);
                Ok(format!(
                    "((FAUSTFLOAT**){sf}->fBuffers)[{chan}][{sf}->fOffset[{part}] + {idx}]"
                ))
            }
            (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => Err(err),
        },
        _ => return None,
    };
    Some(result)
}

/// Emits the FIR statement arms shared (modulo [`CFamilyStmtCtx`] seams) by
/// `c` and `cpp`.
///
/// # Contract
/// Returns `None` when `stmt` is not one of the shared arms — the caller then
/// handles its language-only arms (`DeclareFun` nesting in C++, the
/// structurally different `AddMetaDeclare`/`Label` renderings in both) or
/// produces its own unsupported-node error. Like [`emit_value_common`], the
/// shared core owns only the intersection; the deliberate exceptions are the
/// drift closures below.
///
/// # Drift closures (plan document §2, Phase 4–5)
/// - `DeclareTable` renders initializer values for non-`Struct` access
///   (DRIFT 1: `cpp` previously dropped them; `Struct`-access declarations —
///   class fields — stay bare in both, which is also why `c`'s output is
///   unchanged: its struct fields never route through statement emission).
/// - `Control`/`WhileLoop` are shared (DRIFT 7: `c` previously had no arms
///   for them and hard-failed).
/// - `AddSlider`/`AddBargraph` numeric arguments are wrapped in the
///   `FAUSTFLOAT` conversion from the syntax leaves (DRIFT 5: `cpp`
///   previously emitted bare literals; upstream C++ wraps every argument via
///   `cast2FAUSTFLOAT`, `cpp_instructions.hh:44`).
pub(crate) fn emit_stmt_common<E>(
    store: &FirStore,
    out: &mut String,
    ctx: &CFamilyStmtCtx<'_, E>,
    stmt: FirId,
    indent: usize,
    mode: &mut EmitMode,
) -> Option<Result<(), E>> {
    let tab = "    ".repeat(indent);
    let result = match match_fir(store, stmt) {
        FirMatch::DeclareVar {
            name,
            typ,
            access: _,
            init,
        } => {
            // A sub-container handle is typed by the class it allocates, not by
            // the generic object pointer the FIR carries: `mydspSIG0* sig0`,
            // never `void** sig0`.
            let typ = match init.map(|id| match_fir(store, id)) {
                Some(FirMatch::NewDsp { name: ref sub, .. }) => {
                    FirType::Struct(format!("{sub}*"), Vec::new())
                }
                _ => typ,
            };
            let _ = write!(out, "{tab}{}", (ctx.render_named_type)(&typ, &name));
            if let Some(init) = init {
                match (ctx.render_value)(init) {
                    Ok(init) => {
                        let _ = write!(out, " = {init}");
                    }
                    Err(err) => return Some(Err(err)),
                }
            }
            let _ = writeln!(out, ";");
            Ok(())
        }
        FirMatch::DeclareTable {
            name,
            access,
            elem_type,
            values,
        } => {
            if access == AccessType::Struct {
                // Class/struct fields declare storage only; initialization is
                // the job of the lifecycle methods.
                let _ = writeln!(
                    out,
                    "{tab}{} {}[{}];",
                    (ctx.render_type)(&elem_type),
                    name,
                    values.len()
                );
            } else {
                let mut rendered = Vec::with_capacity(values.len());
                for value in &values {
                    match (ctx.render_value)(*value) {
                        Ok(value) => rendered.push(value),
                        Err(err) => return Some(Err(err)),
                    }
                }
                let _ = writeln!(
                    out,
                    "{tab}{} {}[{}] = {{{}}};",
                    (ctx.render_type)(&elem_type),
                    name,
                    values.len(),
                    rendered.join(", ")
                );
            }
            Ok(())
        }
        FirMatch::StoreVar {
            name,
            access,
            value,
        } => match (ctx.render_value)(value) {
            Ok(value) => {
                let _ = writeln!(out, "{tab}{} = {value};", (ctx.var_ref)(&name, access));
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::StoreTable {
            name,
            access,
            index,
            value,
        } => match ((ctx.render_value)(index), (ctx.render_value)(value)) {
            (Ok(index), Ok(value)) => {
                let _ = writeln!(
                    out,
                    "{tab}{}[{index}] = {value};",
                    (ctx.var_ref)(&name, access)
                );
                Ok(())
            }
            (Err(err), _) | (_, Err(err)) => Err(err),
        },
        FirMatch::Drop(value) => {
            // A dropped void call is a statement, not a discarded value: the
            // `(void)(...)` cast only makes sense for a call that returns
            // something. Sub-container entry points return void, and upstream
            // emits them bare.
            if let FirMatch::FunCall {
                ref name,
                ref args,
                typ: FirType::Void,
            } = match_fir(store, value)
            {
                let rendered = match (ctx.render_void_call)(name, args) {
                    Some(rendered) => Ok(rendered),
                    // An external void call (`nffunction`) is spelled as is.
                    None => (ctx.render_value)(value),
                };
                return Some(rendered.map(|rendered| {
                    let _ = writeln!(out, "{tab}{rendered};");
                }));
            }
            match (ctx.render_value)(value) {
                Ok(value) => {
                    let _ = writeln!(out, "{tab}(void)({value});");
                    Ok(())
                }
                Err(err) => Err(err),
            }
        }
        FirMatch::NullStatement => {
            let _ = writeln!(out, "{tab};");
            Ok(())
        }
        FirMatch::Return(value) => {
            if let Some(value) = value {
                match (ctx.render_value)(value) {
                    Ok(value) => {
                        let _ = writeln!(out, "{tab}return {value};");
                    }
                    Err(err) => return Some(Err(err)),
                }
            } else {
                let _ = writeln!(out, "{tab}return;");
            }
            Ok(())
        }
        FirMatch::Block(_) => (ctx.emit_block)(out, stmt, indent, mode),
        FirMatch::If {
            cond,
            then_block,
            else_block,
        } => match (ctx.render_value)(cond) {
            Ok(cond) => {
                let cond = unwrap_condition(&cond);
                let _ = writeln!(out, "{tab}if ({cond}) {{");
                if let Err(err) = (ctx.emit_block)(out, then_block, indent + 1, mode) {
                    return Some(Err(err));
                }
                let _ = writeln!(out, "{tab}}}");
                if let Some(else_block) = else_block {
                    let _ = writeln!(out, "{tab}else {{");
                    if let Err(err) = (ctx.emit_block)(out, else_block, indent + 1, mode) {
                        return Some(Err(err));
                    }
                    let _ = writeln!(out, "{tab}}}");
                }
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::Control { cond, stmt } => match (ctx.render_value)(cond) {
            Ok(cond) => {
                let cond = unwrap_condition(&cond);
                let _ = writeln!(out, "{tab}if ({cond}) {{");
                if let Err(err) = (ctx.emit_stmt)(out, stmt, indent + 1, mode) {
                    return Some(Err(err));
                }
                let _ = writeln!(out, "{tab}}}");
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::ForLoop {
            var,
            init,
            end,
            step,
            body,
            is_reverse,
        } => {
            // init is a DeclareVar(kLoop) per FIR contract; extract its value.
            let init_source =
                if let FirMatch::DeclareVar { init: Some(v), .. } = match_fir(store, init) {
                    v
                } else {
                    init
                };
            match (
                (ctx.render_value)(init_source),
                (ctx.render_value)(end),
                (ctx.render_value)(step),
            ) {
                (Ok(init_val), Ok(end), Ok(step)) => {
                    if is_reverse {
                        let _ = writeln!(
                            out,
                            "{tab}for (int {var} = {init_val}; {var} > {end}; {var} = {var} + {step}) {{"
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "{tab}for (int {var} = {init_val}; {var} < {end}; {}) {{",
                            (ctx.for_loop_step)(&var, &step)
                        );
                    }
                    if let Err(err) = (ctx.emit_block)(out, body, indent + 1, mode) {
                        return Some(Err(err));
                    }
                    let _ = writeln!(out, "{tab}}}");
                    Ok(())
                }
                (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => Err(err),
            }
        }
        FirMatch::SimpleForLoop {
            var,
            upper,
            body,
            is_reverse,
        } => match (ctx.render_value)(upper) {
            Ok(upper) => {
                if is_reverse {
                    let _ = writeln!(
                        out,
                        "{tab}for (int {var} = ({upper}) - 1; {var} >= 0; {var} = {var} - 1) {{"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{tab}for (int {var} = 0; {var} < {upper}; {}) {{",
                        (ctx.simple_loop_increment)(&var)
                    );
                }
                if let Err(err) = (ctx.emit_block)(out, body, indent + 1, mode) {
                    return Some(Err(err));
                }
                let _ = writeln!(out, "{tab}}}");
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::WhileLoop { cond, body } => match (ctx.render_value)(cond) {
            Ok(cond) => {
                let cond = unwrap_condition(&cond);
                let _ = writeln!(out, "{tab}while ({cond}) {{");
                if let Err(err) = (ctx.emit_block)(out, body, indent + 1, mode) {
                    return Some(Err(err));
                }
                let _ = writeln!(out, "{tab}}}");
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::Switch {
            cond,
            ref cases,
            default,
        } => match (ctx.render_value)(cond) {
            Ok(cond) => {
                let _ = writeln!(out, "{tab}switch ({cond}) {{");
                for (value, block) in cases {
                    let _ = writeln!(out, "{tab}case {value}: {{");
                    if let Err(err) = (ctx.emit_block)(out, *block, indent + 1, mode) {
                        return Some(Err(err));
                    }
                    let _ = writeln!(out, "{tab}    break;");
                    let _ = writeln!(out, "{tab}}}");
                }
                if let Some(default) = default {
                    let _ = writeln!(out, "{tab}default: {{");
                    if let Err(err) = (ctx.emit_block)(out, default, indent + 1, mode) {
                        return Some(Err(err));
                    }
                    if ctx.syntax.switch_default_break {
                        let _ = writeln!(out, "{tab}    break;");
                    }
                    let _ = writeln!(out, "{tab}}}");
                }
                let _ = writeln!(out, "{tab}}}");
                Ok(())
            }
            Err(err) => Err(err),
        },
        FirMatch::OpenBox { typ, label } => {
            let api = match typ {
                fir::UiBoxType::Vertical => "openVerticalBox",
                fir::UiBoxType::Horizontal => "openHorizontalBox",
                fir::UiBoxType::Tab => "openTabBox",
            };
            let _ = writeln!(
                out,
                "{tab}ui_interface->{api}({}{});",
                ctx.syntax.ui_glue_arg,
                string_literal(&label)
            );
            Ok(())
        }
        FirMatch::CloseBox => {
            let _ = writeln!(
                out,
                "{tab}ui_interface->closeBox({});",
                ctx.syntax.ui_glue_solo
            );
            Ok(())
        }
        FirMatch::AddButton { typ, label, var } => {
            let api = match typ {
                fir::ButtonType::Button => "addButton",
                fir::ButtonType::Checkbox => "addCheckButton",
            };
            let _ = writeln!(
                out,
                "{tab}ui_interface->{api}({}{}, &{});",
                ctx.syntax.ui_glue_arg,
                string_literal(&label),
                (ctx.var_ref)(&var, AccessType::Struct)
            );
            Ok(())
        }
        FirMatch::AddSlider {
            typ,
            label,
            var,
            init,
            lo,
            hi,
            step,
        } => {
            let api = match typ {
                fir::SliderType::Horizontal => "addHorizontalSlider",
                fir::SliderType::Vertical => "addVerticalSlider",
                fir::SliderType::NumEntry => "addNumEntry",
            };
            let co = ctx.syntax.faustfloat_cast_open;
            let cc = ctx.syntax.faustfloat_cast_close;
            let _ = writeln!(
                out,
                "{tab}ui_interface->{api}({}{}, &{}, {co}{}{cc}, {co}{}{cc}, {co}{}{cc}, {co}{}{cc});",
                ctx.syntax.ui_glue_arg,
                string_literal(&label),
                (ctx.var_ref)(&var, AccessType::Struct),
                trim_float(init),
                trim_float(lo),
                trim_float(hi),
                trim_float(step)
            );
            Ok(())
        }
        FirMatch::AddBargraph {
            typ,
            label,
            var,
            lo,
            hi,
        } => {
            let api = match typ {
                fir::BargraphType::Horizontal => "addHorizontalBargraph",
                fir::BargraphType::Vertical => "addVerticalBargraph",
            };
            let co = ctx.syntax.faustfloat_cast_open;
            let cc = ctx.syntax.faustfloat_cast_close;
            let _ = writeln!(
                out,
                "{tab}ui_interface->{api}({}{}, &{}, {co}{}{cc}, {co}{}{cc});",
                ctx.syntax.ui_glue_arg,
                string_literal(&label),
                (ctx.var_ref)(&var, AccessType::Struct),
                trim_float(lo),
                trim_float(hi)
            );
            Ok(())
        }
        FirMatch::AddSoundfile { label, url, var } => {
            let _ = writeln!(
                out,
                "{tab}ui_interface->addSoundfile({}{}, {}, &{});",
                ctx.syntax.ui_glue_arg,
                string_literal(&label),
                string_literal(&url),
                (ctx.var_ref)(&var, AccessType::Struct)
            );
            Ok(())
        }
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::{
        CFamilySyntax, emit_binop, emit_binop_expr, emit_type, format_float32,
        ordered_compilation_metadata, string_literal, trim_float, unwrap_condition,
    };
    use fir::{FirBinOp, FirType};

    const TEST_SYNTAX: CFamilySyntax = CFamilySyntax {
        bool_type: "bool",
        ui_type: "UI*",
        meta_type: "Meta*",
        static_table_keywords: "const static",
        bool_true: "true",
        bool_false: "false",
        null_value: "nullptr",
        ui_glue_arg: "",
        ui_glue_solo: "",
        faustfloat_cast_open: "FAUSTFLOAT(",
        faustfloat_cast_close: ")",
        switch_default_break: false,
    };

    /// C++ `TextInstVisitor::{left,right}ArgNeedsParentheses` without `-fp`.
    #[test]
    fn operand_parentheses_follow_the_cpp_rule() {
        use super::operand_needs_parens as needs;
        use FirBinOp::*;
        // Equal priority: free on the left, kept on the right unless the
        // same associative operator.
        assert!(!needs(Sub, Sub, true));
        assert!(needs(Sub, Sub, false));
        assert!(!needs(Add, Add, false));
        assert!(!needs(Mul, Mul, false));
        assert!(needs(Add, Sub, false));
        assert!(needs(Div, Mul, false));
        // Priority.
        assert!(needs(Mul, Add, true));
        assert!(!needs(Add, Mul, false));
        // Comparisons, shifts, `&` and `|`: always, on both sides.
        assert!(needs(Lt, Mul, true));
        assert!(needs(Add, Eq, false));
        assert!(needs(Or, And, true));
        assert!(!needs(Xor, Mul, true));
    }

    #[test]
    fn emit_binop_covers_every_token() {
        assert_eq!(emit_binop(FirBinOp::Add), "+");
        assert_eq!(emit_binop(FirBinOp::Sub), "-");
        assert_eq!(emit_binop(FirBinOp::Mul), "*");
        assert_eq!(emit_binop(FirBinOp::Div), "/");
        assert_eq!(emit_binop(FirBinOp::Rem), "%");
        assert_eq!(emit_binop(FirBinOp::And), "&");
        assert_eq!(emit_binop(FirBinOp::Or), "|");
        assert_eq!(emit_binop(FirBinOp::Xor), "^");
        assert_eq!(emit_binop(FirBinOp::Lsh), "<<");
        assert_eq!(emit_binop(FirBinOp::ARsh), ">>");
        assert_eq!(emit_binop(FirBinOp::LRsh), ">>");
        assert_eq!(emit_binop(FirBinOp::Eq), "==");
        assert_eq!(emit_binop(FirBinOp::Ne), "!=");
        assert_eq!(emit_binop(FirBinOp::Lt), "<");
        assert_eq!(emit_binop(FirBinOp::Le), "<=");
        assert_eq!(emit_binop(FirBinOp::Gt), ">");
        assert_eq!(emit_binop(FirBinOp::Ge), ">=");
    }

    #[test]
    fn emit_binop_expr_renders_plain_infix() {
        assert_eq!(
            emit_binop_expr(FirBinOp::Add, "a", "b", &FirType::Float64),
            "(a + b)"
        );
        assert_eq!(
            emit_binop_expr(FirBinOp::Lt, "x", "1", &FirType::Int32),
            "(x < 1)"
        );
    }

    #[test]
    fn emit_binop_expr_wraps_integer_arithmetic_in_unsigned_round_trips() {
        // Signed overflow is UB in C/C++; integer add/sub/mul run on
        // `uint32_t` (defined modulo 2^32) and convert back, so the noise
        // LCG keeps the wrapping semantics every other backend spells out.
        assert_eq!(
            emit_binop_expr(FirBinOp::Mul, "1103515245", "iRec0", &FirType::Int32),
            "faust_wrap_mul(1103515245, iRec0)"
        );
        assert_eq!(
            emit_binop_expr(FirBinOp::Add, "a", "b", &FirType::Int32),
            "faust_wrap_add(a, b)"
        );
        assert_eq!(
            emit_binop_expr(FirBinOp::Sub, "a", "b", &FirType::Int32),
            "faust_wrap_sub(a, b)"
        );
        // Integer division and comparisons stay plain infix.
        assert_eq!(
            emit_binop_expr(FirBinOp::Div, "a", "b", &FirType::Int32),
            "(a / b)"
        );
    }

    #[test]
    fn compilation_metadata_orders_keys_and_maps_extra_authors_to_contributors() {
        let entries = vec![
            ("license".to_owned(), "MIT".to_owned()),
            ("author".to_owned(), "Alice".to_owned()),
            ("author".to_owned(), "Bob".to_owned()),
        ];
        assert_eq!(
            ordered_compilation_metadata(&entries, "probe.dsp".to_owned(), "probe".to_owned()),
            vec![
                ("author".to_owned(), "Alice".to_owned()),
                ("contributor".to_owned(), "Bob".to_owned()),
                ("filename".to_owned(), "probe.dsp".to_owned()),
                ("license".to_owned(), "MIT".to_owned()),
                ("name".to_owned(), "probe".to_owned()),
            ]
        );
    }

    #[test]
    fn unwrap_condition_strips_only_a_whole_expression_wrapper() {
        assert_eq!(unwrap_condition("(a == b)"), "a == b");
        assert_eq!(unwrap_condition("((a == b) && c)"), "(a == b) && c");
        assert_eq!(unwrap_condition("(a) == (b)"), "(a) == (b)");
        assert_eq!(unwrap_condition("a == b"), "a == b");
        assert_eq!(unwrap_condition("iSlow0"), "iSlow0");
        assert_eq!(unwrap_condition(""), "");
    }

    #[test]
    fn emit_binop_expr_renders_logical_right_shift_specially() {
        assert_eq!(
            emit_binop_expr(FirBinOp::LRsh, "n", "3", &FirType::Int32),
            "((int32_t)(((uint32_t)(n)) >> (3)))"
        );
    }

    #[test]
    fn emit_type_renders_shared_leaves_and_structure() {
        assert_eq!(
            emit_type(&FirType::Int32, &TEST_SYNTAX, "quad", "fixed"),
            "int"
        );
        assert_eq!(
            emit_type(&FirType::FaustFloat, &TEST_SYNTAX, "quad", "fixed"),
            "FAUSTFLOAT"
        );
        assert_eq!(
            emit_type(&FirType::Quad, &TEST_SYNTAX, "myquad", "fixed"),
            "myquad"
        );
        assert_eq!(
            emit_type(
                &FirType::Ptr(Box::new(FirType::Float32)),
                &TEST_SYNTAX,
                "quad",
                "fixed"
            ),
            "float*"
        );
        assert_eq!(
            emit_type(
                &FirType::Array(Box::new(FirType::Int32), 8),
                &TEST_SYNTAX,
                "quad",
                "fixed"
            ),
            "int[8]"
        );
    }

    #[test]
    fn emit_type_renders_syntax_leaves_from_descriptor() {
        let c_like = CFamilySyntax {
            bool_type: "int",
            ui_type: "UIGlue*",
            meta_type: "MetaGlue*",
            static_table_keywords: "static const",
            bool_true: "1",
            bool_false: "0",
            null_value: "NULL",
            ui_glue_arg: "ui_interface->uiInterface, ",
            ui_glue_solo: "ui_interface->uiInterface",
            faustfloat_cast_open: "(FAUSTFLOAT)",
            faustfloat_cast_close: "",
            switch_default_break: true,
        };
        assert_eq!(emit_type(&FirType::Bool, &TEST_SYNTAX, "q", "f"), "bool");
        assert_eq!(emit_type(&FirType::Bool, &c_like, "q", "f"), "int");
        assert_eq!(emit_type(&FirType::UI, &TEST_SYNTAX, "q", "f"), "UI*");
        assert_eq!(emit_type(&FirType::UI, &c_like, "q", "f"), "UIGlue*");
        assert_eq!(emit_type(&FirType::Meta, &TEST_SYNTAX, "q", "f"), "Meta*");
        assert_eq!(emit_type(&FirType::Meta, &c_like, "q", "f"), "MetaGlue*");
    }

    /// DRIFT 3 regression (plan §2.3): `-0.0` must normalize to `0.0` in all
    /// C-family backends; verified against the upstream C++ compiler, which
    /// emits `0.0f` for `process = -0.0;`.
    #[test]
    fn trim_float_normalizes_negative_zero() {
        assert_eq!(trim_float(-0.0), "0.0");
        assert_eq!(trim_float(0.0), "0.0");
        assert_eq!(format_float32(-0.0), "0.0f");
    }

    #[test]
    fn trim_float_spells_special_values() {
        assert_eq!(trim_float(f64::NAN), "NAN");
        assert_eq!(trim_float(f64::INFINITY), "INFINITY");
        assert_eq!(trim_float(f64::NEG_INFINITY), "-INFINITY");
        assert_eq!(format_float32(f64::INFINITY), "INFINITY");
    }

    #[test]
    fn trim_float_preserves_shortest_roundtrip_decimals() {
        assert_eq!(trim_float(0.5), "0.5");
        assert_eq!(trim_float(3.0), "3.0");
        // Rust `Display` expands small magnitudes positionally (no exponent);
        // this is the pre-existing c-backend spelling, preserved as-is (the
        // full-precision behavior commit 61407a68 relied on).
        assert_eq!(
            trim_float(4.656612875245797e-10),
            "0.0000000004656612875245797"
        );
        assert_eq!(format_float32(0.5), "0.5f");
    }

    /// DRIFT 4 regression (plan §2.4): control characters in user-authored
    /// strings (UI labels, metadata) must be escaped, never emitted raw.
    #[test]
    fn string_literal_escapes_control_characters() {
        assert_eq!(string_literal("a\tb"), "\"a\\tb\"");
        assert_eq!(string_literal("a\rb"), "\"a\\rb\"");
        assert_eq!(string_literal("a\nb"), "\"a\\nb\"");
        assert_eq!(string_literal("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(string_literal("plain"), "\"plain\"");
    }
}
