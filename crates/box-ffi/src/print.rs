//! Text of Box and Signal trees: `printBox` and `printSignal`.
//!
//! # Source provenance (C++)
//! - `compiler/normalize/normalform.cpp` (`printBox`, `printSignal`),
//! - `compiler/signals/ppsig.cpp` (`ppsig`, `ppsigShared`).
//!
//! # Mapping status
//! Boxes go through the printers of the `boxes` crate, that of `-e`. Signals
//! have one renderer for the two C++ ones, which write the operators infix. The
//! reference's `ppsig` has a switch that turns them into calls
//! (`+(x,Delay(y,1))`); `ppsigShared` and the released compilers do not.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use std::fmt::Write as _;

use boxes::{FloatSize, box_pp_bounded, box_pp_shared, format_real};
use signals::{BinOp, SigId, SigMatch, dump_sig, match_sig};
use tlib::{
    NodeKind, list_to_vec, match_de_bruijn_rec, match_de_bruijn_ref, match_sym_rec, match_sym_ref,
};
use tree_ffi::{FfiSignalControlKind, FfiTreeContext, with_global_context as with_ctx};

use crate::controls::control_path;
use crate::inspect::{extended_name, foreign_name};

/// Priority of the delay operators, that of a product.
const PRIORITY_DELAY: u8 = 8;

/// Priority of a binary operator (`compiler/signals/binop.cpp`, `gBinOpTable`).
fn priority(op: BinOp) -> u8 {
    match op {
        BinOp::Mul | BinOp::Div | BinOp::Rem => 8,
        BinOp::Add | BinOp::Sub => 7,
        BinOp::Lsh | BinOp::ARsh | BinOp::LRsh => 6,
        BinOp::Gt | BinOp::Lt | BinOp::Ge | BinOp::Le => 5,
        BinOp::Eq | BinOp::Ne => 4,
        BinOp::And => 3,
        BinOp::Xor => 2,
        BinOp::Or => 1,
    }
}

/// The name of a signal that prints as a call on all its branches.
fn call_name(signal: &SigMatch<'_>) -> Option<&'static str> {
    Some(match signal {
        SigMatch::Prefix(..) => "prefix",
        SigMatch::Gen(_) => "sigGen",
        SigMatch::RdTbl(..) => "sigRDTbl",
        SigMatch::Select2(..) => "select2",
        SigMatch::AssertBounds(..) => "assertbounds",
        SigMatch::Lowest(_) => "lowest",
        SigMatch::Highest(_) => "highest",
        SigMatch::IntCast(_) => "int",
        SigMatch::BitCast(_) => "bit",
        SigMatch::FloatCast(_) => "float",
        SigMatch::SoundfileLength(..) => "length",
        SigMatch::SoundfileRate(..) => "rate",
        SigMatch::SoundfileBuffer(..) => "buffer",
        SigMatch::TempVar(_) => "tempvar",
        SigMatch::PermVar(_) => "permvar",
        SigMatch::Seq(..) => "seq",
        SigMatch::ZeroPad(..) => "zeropad",
        SigMatch::OnDemand(_) => "ondemand",
        SigMatch::Upsampling(_) => "upsampling",
        SigMatch::Downsampling(_) => "downsampling",
        SigMatch::Attach(..) => "attach",
        SigMatch::Enable(..) => "enable",
        SigMatch::Control(..) => "control",
        _ => return None,
    })
}

/// Writes signals, each composite one in place or once as an `ID_n` definition.
struct SignalPrinter<'a> {
    ctx: &'a FfiTreeContext,
    shared: bool,
    /// Numbers of the signals already defined.
    numbers: HashMap<SigId, usize>,
    definitions: Vec<String>,
    /// Groups being printed, whose variable then stands for them.
    open_groups: Vec<SigId>,
}

impl SignalPrinter<'_> {
    /// Writes `id` as the operand of an operator of priority `outer`. `depth`
    /// is the number of levels still printed.
    fn print(&mut self, out: &mut String, id: SigId, outer: u8, depth: usize) {
        if depth == 0 {
            out.push_str("...");
            return;
        }
        if let Some(text) = self.atom(id) {
            out.push_str(&text);
        } else if self.shared {
            let number = match self.numbers.get(&id) {
                Some(number) => *number,
                None => {
                    let mut text = String::new();
                    self.composite(&mut text, id, 0, depth - 1);
                    let number = self.definitions.len();
                    self.definitions.push(format!("ID_{number} = {text};"));
                    self.numbers.insert(id, number);
                    number
                }
            };
            let _ = write!(out, "ID_{number}");
        } else {
            self.composite(out, id, outer, depth - 1);
        }
    }

    /// The text of a signal that has no definition of its own when shared.
    fn atom(&self, id: SigId) -> Option<String> {
        let arena = &self.ctx.arena;
        if let Some(level) = match_de_bruijn_ref(arena, id) {
            return Some(format!("REF[{level}]"));
        }
        if let Some(var) = match_sym_ref(arena, id) {
            return Some(self.variable(var));
        }
        Some(match match_sig(arena, id) {
            SigMatch::Int(value) => value.to_string(),
            SigMatch::Int64(value) => value.to_string(),
            SigMatch::Real(value) => format_real(value, FloatSize::Single),
            SigMatch::Input(channel) => format!("IN[{channel}]"),
            SigMatch::Waveform(_) => "waveform{...}".to_owned(),
            SigMatch::FConst(_, name, _) | SigMatch::FVar(_, name, _) => {
                self.ctx.text(name).unwrap_or_default().to_owned()
            }
            _ if matches!(arena.kind(id), Some(NodeKind::Nil)) => "NIL".to_owned(),
            _ => return None,
        })
    }

    fn composite(&mut self, out: &mut String, id: SigId, outer: u8, depth: usize) {
        let ctx = self.ctx;
        let arena = &ctx.arena;
        if matches!(arena.kind(id), Some(NodeKind::Cons)) {
            let items = list_to_vec(arena, id).unwrap_or_default();
            return self.list(out, &items, ", ", depth);
        }
        if let Some((var, body)) = match_sym_rec(arena, id) {
            let name = self.variable(var);
            if self.open_groups.contains(&id) {
                out.push_str(&name);
                return;
            }
            self.open_groups.push(id);
            let _ = write!(out, "letrec({name} = ");
            self.print(out, body, 0, depth);
            out.push(')');
            self.open_groups.pop();
            return;
        }
        if let Some(body) = match_de_bruijn_rec(arena, id) {
            return self.call(out, "debruijn", &[body], depth);
        }
        if let Some(name) = extended_name(arena, id) {
            out.push_str(name);
            return self.list(out, arena.children(id).unwrap_or_default(), ", ", depth);
        }
        let signal = match_sig(arena, id);
        if let Some(name) = call_name(&signal) {
            return self.call(out, name, arena.children(id).unwrap_or_default(), depth);
        }
        match signal {
            SigMatch::BinOp(op, x, y) => {
                self.infix(out, op.symbol(), priority(op), [x, y], outer, depth);
            }
            SigMatch::Delay1(x) => self.delay1(out, x, depth),
            SigMatch::Delay(x, amount) => match match_sig(arena, amount) {
                SigMatch::Int(1) => self.delay1(out, x, depth),
                _ => self.infix(out, "@", PRIORITY_DELAY, [x, amount], outer, depth),
            },
            SigMatch::Proj(index, group) => {
                self.call(out, &format!("proj{index}"), &[group], depth);
            }
            SigMatch::Output(channel, x) => {
                let _ = write!(out, "OUT{channel} = ");
                self.print(out, x, 0, depth);
            }
            SigMatch::WrTbl(size, init, index, _) if arena.is_nil(index) => {
                self.call(out, "WRTbl2p", &[size, init], depth);
            }
            SigMatch::WrTbl(size, init, index, value) => {
                self.call(out, "sigWRTbl4p", &[size, init, index, value], depth);
            }
            SigMatch::FFun(descriptor, arguments) => {
                out.push_str(foreign_name(arena, descriptor).unwrap_or("ffunction"));
                let arguments = list_to_vec(arena, arguments).unwrap_or_default();
                self.list(out, &arguments, ", ", depth);
            }
            SigMatch::Clocked(_, x) => self.call(out, "clocked", &[x], depth),
            SigMatch::Button(control)
            | SigMatch::Checkbox(control)
            | SigMatch::VSlider(control)
            | SigMatch::HSlider(control)
            | SigMatch::NumEntry(control)
            | SigMatch::Soundfile(control) => self.control(out, control, None, depth),
            SigMatch::VBargraph(control, x) | SigMatch::HBargraph(control, x) => {
                self.control(out, control, Some(x), depth);
            }
            // The nodes that C++ has not (`SIGBLOCKREVERSEAD`, ...).
            _ => out.push_str(&dump_sig(arena, id)),
        }
    }

    fn variable(&self, var: SigId) -> String {
        self.ctx
            .text(var)
            .map_or_else(|| dump_sig(&self.ctx.arena, var), str::to_owned)
    }

    fn delay1(&mut self, out: &mut String, x: SigId, depth: usize) {
        self.print(out, x, PRIORITY_DELAY + 1, depth);
        out.push('\'');
    }

    /// Writes `x op y`. Unlike `ppsig`, a right operand of the same priority is
    /// in parentheses, without which `a-(b-c)` reads `a-b-c`.
    fn infix(
        &mut self,
        out: &mut String,
        op: &str,
        priority: u8,
        [x, y]: [SigId; 2],
        outer: u8,
        depth: usize,
    ) {
        let parentheses = outer > priority;
        if parentheses {
            out.push('(');
        }
        self.print(out, x, priority, depth);
        out.push_str(op);
        self.print(out, y, priority + 1, depth);
        if parentheses {
            out.push(')');
        }
    }

    fn call(&mut self, out: &mut String, name: &str, arguments: &[SigId], depth: usize) {
        out.push_str(name);
        self.list(out, arguments, ",", depth);
    }

    fn list(&mut self, out: &mut String, items: &[SigId], separator: &str, depth: usize) {
        out.push('(');
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push_str(separator);
            }
            self.print(out, *item, 0, depth);
        }
        out.push(')');
    }

    /// Writes a UI signal as C++, whose signals hold the description of their
    /// control: its label and the groups around it, the innermost first.
    fn control(&mut self, out: &mut String, control: u32, displayed: Option<SigId>, depth: usize) {
        let ctx = self.ctx;
        let Some(control) = ctx.signal_controls().get(control as usize) else {
            let _ = write!(out, "control({control})");
            return;
        };
        out.push_str(match control.kind {
            FfiSignalControlKind::Button => "button(",
            FfiSignalControlKind::Checkbox => "checkbox(",
            FfiSignalControlKind::VSlider => "vslider(",
            FfiSignalControlKind::HSlider => "hslider(",
            FfiSignalControlKind::NumEntry => "nentry(",
            FfiSignalControlKind::VBargraph => "vbargraph(",
            FfiSignalControlKind::HBargraph => "hbargraph(",
            FfiSignalControlKind::Soundfile => "soundfile(",
        });
        let path = control_path(ctx, control);
        let _ = write!(out, "\"{}", path.raw_label);
        for group in path.groups.iter().rev() {
            let _ = write!(out, "/{}", group.raw_label);
        }
        out.push('"');
        let range = [control.init, control.min, control.max, control.step];
        for value in range.into_iter().chain([displayed]).flatten() {
            out.push(',');
            self.print(out, value, 0, depth);
        }
        out.push(')');
    }
}

/// The text of a signal: an expression cut below `max_depth` levels, or a list
/// of definitions.
pub(crate) fn signal_text(
    ctx: &FfiTreeContext,
    signal: SigId,
    shared: bool,
    max_depth: usize,
) -> String {
    let mut printer = SignalPrinter {
        ctx,
        shared,
        numbers: HashMap::new(),
        definitions: Vec::new(),
        open_groups: Vec::new(),
    };
    let depth = if shared { usize::MAX } else { max_depth };
    let mut root = String::new();
    tlib::on_compile_stack(|| printer.print(&mut root, signal, 0, depth));
    if !shared {
        return root + "\n";
    }
    let mut text = format!("// Size = {}\n", printer.definitions.len());
    for definition in &printer.definitions {
        text.push_str(definition);
        text.push('\n');
    }
    let _ = writeln!(text, "SIG = {root};");
    text
}

/// Runs `print` on the tree of a handle, and returns its text for C.
fn print_tree(
    tree: *mut c_void,
    print: impl FnOnce(&FfiTreeContext, SigId) -> String,
) -> *mut c_char {
    with_ctx(|ctx| {
        ctx.decode(tree).map_or(std::ptr::null_mut(), |id| {
            ffi_common::alloc_c_string(&print(ctx, id))
        })
    })
}

#[unsafe(no_mangle)]
/// Prints a box as Faust source (the caller frees the text with
/// `freeCMemory`).
///
/// With `shared`, one definition per sub-diagram, then `process = ID_n;`.
/// Otherwise one expression, cut after `max_size` characters. Null for a null
/// handle.
///
/// # Safety
/// `box_ptr` may be null or a valid tree handle.
pub extern "C" fn CprintBox(box_ptr: *mut c_void, shared: bool, max_size: c_int) -> *mut c_char {
    print_tree(box_ptr, |ctx, id| {
        let (arena, size) = (&ctx.arena, FloatSize::Single);
        let text = if shared {
            box_pp_shared(arena, id, size).map(|program| program.render("process"))
        } else {
            let max_size = usize::try_from(max_size).unwrap_or(0);
            box_pp_bounded(arena, id, 0, size, max_size).map(|text| text + "\n")
        };
        // C++ throws on a tree that is not a box.
        text.unwrap_or_else(|error| format!("ERROR : {error}\n"))
    })
}

#[unsafe(no_mangle)]
/// Prints a signal as an expression (the caller frees the text with
/// `freeCMemory`).
///
/// With `shared`, one definition per sub-signal, then `SIG = ID_n;`. Otherwise
/// one expression, where `...` stands for what lies under `max_size` levels.
/// Null for a null handle.
///
/// # Safety
/// `sig_ptr` may be null or a valid tree handle.
pub extern "C" fn CprintSignal(sig_ptr: *mut c_void, shared: bool, max_size: c_int) -> *mut c_char {
    print_tree(sig_ptr, |ctx, id| {
        signal_text(ctx, id, shared, usize::try_from(max_size).unwrap_or(0))
    })
}
