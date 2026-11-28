//! The JIT-compiled factory, and the text of a compilation that failed.

use std::ffi::{CStr, CString, c_char, c_int};

use super::backend::{Engine, FactoryHandle, engine};
use crate::factory::{
    createCCraneliftDSPFactoryFromFile, createCCraneliftDSPFactoryFromString,
    getCCompleteCraneliftDSPFactoryError, getCCraneliftDSPFactoryErrorDiagnostics,
};

/// A JIT-compiled DSP factory, shared by every [`Probe`](super::Probe) instantiated from
/// it.
///
/// Split out from [`Probe`](super::Probe) so a caller — chiefly [`PolyProbe`](super::PolyProbe) — can create
/// several independent instances from one compile. `double` is recorded here
/// rather than per-instance because it is a compile-time argument (`-double`
/// on the front end's own `argv`, `Probe::compile`'s doc), fixed for every
/// instance the factory produces.
pub struct Factory {
    pub(super) factory: FactoryHandle,
    pub(super) double: bool,
}

/// What a factory is compiled from.
#[derive(Clone, Copy)]
enum Source<'a> {
    File(&'a CString),
    Text {
        name: &'a CString,
        source: &'a CString,
    },
}

/// The text of a factory creation that just failed on this thread.
///
/// `error_msg` holds the one-line summary, which for a syntax error is a
/// count; the complete text adds the compiler's rendered diagnostics (location,
/// source snippet, notes, fixes), so the probe prints what `faust-rs` prints.
/// The complete text is not reset by a success, so it is taken only when it
/// extends what the buffer of *this* failure received, an empty buffer being
/// extended by nothing.
fn compile_error(error_msg: &[c_char; 4096]) -> String {
    let summary = unsafe { CStr::from_ptr(error_msg.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    compile_failure(summary)
}

/// [`compile_error`] for a failure whose summary is already a string: the
/// complete text, recorded as the last compile failure of this thread.
pub(crate) fn compile_failure(summary: String) -> String {
    let complete = getCCompleteCraneliftDSPFactoryError();
    let text = if complete.is_null() {
        summary
    } else {
        let complete = unsafe { CStr::from_ptr(complete) }.to_string_lossy();
        if !summary.is_empty() && complete.starts_with(summary.as_str()) {
            complete.trim_end().to_owned()
        } else {
            summary
        }
    };
    // The typed channel of the same failure, through the entry point any host
    // of the C API has, and read here because here is where the failure is
    // known to be this one: the report is per thread and a later failure
    // replaces it (or clears it, when it has none).
    let report = getCCraneliftDSPFactoryErrorDiagnostics();
    let diagnostics_json = (!report.is_null()).then(|| {
        unsafe { CStr::from_ptr(report) }
            .to_string_lossy()
            .into_owned()
    });
    LAST_COMPILE_FAILURE.with(|last| {
        *last.borrow_mut() = Some(CompileFailure {
            text: text.clone(),
            diagnostics_json,
        });
    });
    text
}

/// A factory creation that failed: the text the caller was given and the
/// compiler's diagnostics-v2 JSON report of the same failure, when it had
/// typed diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileFailure {
    /// What `Factory::compile*` returned as its error.
    pub text: String,
    /// Code, ranges, facts and machine-applicable fixes, as one JSON document.
    pub diagnostics_json: Option<String>,
}

thread_local! {
    static LAST_COMPILE_FAILURE: std::cell::RefCell<Option<CompileFailure>> =
        const { std::cell::RefCell::new(None) };
}

/// The last factory creation that failed on this thread.
///
/// Errors travel through this module as strings, and a failure may be
/// recovered from (the polyphonic wrapper tries to extract an `effect` and
/// carries on without one): a caller that ends on an error decides whether it
/// is this failure by looking for [`CompileFailure::text`] in it.
#[must_use]
pub fn last_compile_failure() -> Option<CompileFailure> {
    LAST_COMPILE_FAILURE.with(|last| last.borrow().clone())
}

/// Whether the last failure recorded on this thread is a code-generation one
/// (`FRS-CODEGEN-0001`, the backend refusing a construct), not a front-end
/// one: the LLVM engine's recompilation through Cranelift reads it to tell
/// "the program is wrong" from "this JIT cannot lower it".
#[cfg(feature = "llvm")]
fn cranelift_backend_failed() -> bool {
    last_compile_failure()
        .and_then(|failure| failure.diagnostics_json)
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        .is_some_and(|report| report["diagnostics"][0]["code"] == "FRS-CODEGEN-0001")
}

impl Factory {
    /// JIT-compile `path`.
    ///
    /// # Errors
    /// Returns the compiler's own diagnostic text when the front end or the
    /// JIT rejects the source.
    pub fn compile(
        path: &str,
        import_dirs: &[String],
        double: bool,
        opt_level: i32,
    ) -> Result<Self, String> {
        Self::compile_with_args(path, import_dirs, &[], double, opt_level)
    }

    /// [`Factory::compile`] with extra compiler arguments appended verbatim
    /// (`-bra-tape 32768`, `-mcd 64`, ...), for the options the probe does
    /// not model as flags of its own.
    ///
    /// # Errors
    /// As [`Factory::compile`].
    pub fn compile_with_args(
        path: &str,
        import_dirs: &[String],
        extra_args: &[String],
        double: bool,
        opt_level: i32,
    ) -> Result<Self, String> {
        let c_path = CString::new(path).map_err(|e| e.to_string())?;
        Self::create(
            import_dirs,
            extra_args,
            double,
            Source::File(&c_path),
            opt_level,
        )
    }

    /// [`Factory::create_unchecked`], then [`Factory::require_executable`]:
    /// every probe compiles through here, so no mode renders a no-op body.
    fn create(
        import_dirs: &[String],
        extra_args: &[String],
        double: bool,
        source: Source<'_>,
        opt_level: i32,
    ) -> Result<Self, String> {
        match engine() {
            Engine::Cranelift => {
                Self::create_unchecked(import_dirs, extra_args, double, |argc, argv, err| unsafe {
                    cranelift_factory(source, argc, argv, err, opt_level)
                })?
                .require_executable()
            }
            Engine::Llvm => Self::create_llvm(import_dirs, extra_args, double, source, opt_level),
        }
    }

    /// [`Factory::create`] on the LLVM engine.
    ///
    /// The LLVM C API fills only the 4096-byte summary of a failure. The front
    /// end is the one Cranelift uses, so a failed program is compiled once
    /// more through Cranelift: when the front end fails there too, its
    /// complete text and diagnostics are this failure's; otherwise, Cranelift
    /// compiling it or failing in its own code generation
    /// (`FRS-CODEGEN-0001`), the failure is LLVM's own, reported as its
    /// summary. An LLVM factory never
    /// has a no-op `compute` (the backend refuses what it cannot lower), so
    /// there is no [`Factory::require_executable`] check.
    #[cfg(feature = "llvm")]
    fn create_llvm(
        import_dirs: &[String],
        extra_args: &[String],
        double: bool,
        source: Source<'_>,
        opt_level: i32,
    ) -> Result<Self, String> {
        let mut summary = String::new();
        let created = Self::create_unchecked(import_dirs, extra_args, double, |argc, argv, err| {
            let factory = unsafe { llvm_factory(source, argc, argv, err, opt_level) };
            if factory.is_null() {
                summary = unsafe { CStr::from_ptr(err) }
                    .to_string_lossy()
                    .into_owned();
            }
            factory
        });
        match created {
            Ok(factory) => Ok(factory),
            Err(_) => {
                match Self::create_unchecked(
                    import_dirs,
                    extra_args,
                    double,
                    |argc, argv, err| unsafe { cranelift_factory(source, argc, argv, err, 0) },
                ) {
                    // The front end failed: its own diagnostics. Cranelift's
                    // code generation failing too (a construct neither JIT
                    // takes, such as an unbound `nffunction`) is not the
                    // front end: LLVM's own message is the one to report.
                    Err(front_end) if !cranelift_backend_failed() => Err(front_end),
                    // The front end accepts the program: LLVM refused it.
                    _ => {
                        let text = format!("LLVM: {summary}");
                        LAST_COMPILE_FAILURE.with(|last| {
                            *last.borrow_mut() = Some(CompileFailure {
                                text: text.clone(),
                                diagnostics_json: None,
                            });
                        });
                        Err(text)
                    }
                }
            }
        }
    }

    #[cfg(not(feature = "llvm"))]
    fn create_llvm(
        _import_dirs: &[String],
        _extra_args: &[String],
        _double: bool,
        _source: Source<'_>,
        _opt_level: i32,
    ) -> Result<Self, String> {
        Err(super::backend::set_engine(Engine::Llvm)
            .err()
            .unwrap_or_else(|| "the LLVM engine is not in this build".to_owned()))
    }

    /// Fails unless the factory's `compute` was lowered.
    ///
    /// A `compute` the JIT cannot lower (a foreign function with no registered
    /// host binding, a JIT panic on a huge body) has a no-op body that writes
    /// nothing, so a render of it reads as silence, a plausible result. The C
    /// constructors already refuse it; this check keeps every probe mode safe
    /// on its own. The failure is recorded as the last compile failure,
    /// without typed diagnostics, the backend having none for it.
    ///
    /// # Errors
    /// The backend's `[FRS-CGEN-CLIF-0002] Cranelift cannot lower `compute`: ...`,
    /// naming the first construct it could not lower.
    fn require_executable(self) -> Result<Self, String> {
        #[cfg_attr(not(feature = "llvm"), allow(irrefutable_let_patterns))]
        let FactoryHandle::Cranelift(raw) = self.factory else {
            return Ok(self);
        };
        // SAFETY: `raw` is live for as long as `self`.
        let ready = match unsafe { (*raw).compiled_jit.as_ref() } {
            Some(jit) => jit
                .require_lowered_compute()
                .map_err(|error| error.to_string()),
            None => Err("the Cranelift factory has no JIT-compiled code".to_owned()),
        };
        let Err(error) = ready else {
            return Ok(self);
        };
        let text = format!(
            "{error}\n  the factory's `compute` would be a no-op that writes no output, \
             so it is not rendered"
        );
        LAST_COMPILE_FAILURE.with(|last| {
            *last.borrow_mut() = Some(CompileFailure {
                text: text.clone(),
                diagnostics_json: None,
            });
        });
        Err(text)
    }

    /// Builds the compiler's `argv` (`-I DIR`..., `-double`, the extra
    /// arguments verbatim), calls `create` with it and with the buffer the
    /// error summary goes to, and owns the factory that comes back, executable
    /// or not.
    fn create_unchecked<H: Into<FactoryHandle> + IsNull>(
        import_dirs: &[String],
        extra_args: &[String],
        double: bool,
        create: impl FnOnce(c_int, *const *const c_char, *mut c_char) -> H,
    ) -> Result<Self, String> {
        let mut argv: Vec<CString> = Vec::new();
        for dir in import_dirs {
            argv.push(CString::new("-I").map_err(|e| e.to_string())?);
            argv.push(CString::new(dir.as_str()).map_err(|e| e.to_string())?);
        }
        if double {
            argv.push(CString::new("-double").map_err(|e| e.to_string())?);
        }
        for arg in extra_args {
            argv.push(CString::new(arg.as_str()).map_err(|e| e.to_string())?);
        }
        let argv_ptrs: Vec<*const c_char> = argv.iter().map(|a| a.as_ptr()).collect();
        let mut err = [0 as c_char; 4096];
        let factory = create(
            c_int::try_from(argv_ptrs.len()).map_err(|_| "too many -I arguments")?,
            if argv_ptrs.is_empty() {
                std::ptr::null()
            } else {
                argv_ptrs.as_ptr()
            },
            err.as_mut_ptr(),
        );
        if factory.is_null() {
            return Err(compile_error(&err));
        }
        Ok(Self {
            factory: factory.into(),
            double,
        })
    }

    /// JIT-compile `source` directly, without reading a file.
    ///
    /// Used to compile the `environment{}`-wrapped effect extraction
    /// ([`PolyProbe::compile`](super::PolyProbe::compile)'s doc): the wrapper is synthesised text, not
    /// something on disk.
    ///
    /// # Errors
    /// Returns the compiler's own diagnostic text when the front end or the
    /// JIT rejects the source.
    pub fn compile_from_string(
        name: &str,
        source: &str,
        import_dirs: &[String],
        double: bool,
        opt_level: i32,
    ) -> Result<Self, String> {
        Self::compile_from_string_with_args(name, source, import_dirs, &[], double, opt_level)
    }

    /// [`Factory::compile_from_string`] with extra compiler arguments
    /// appended verbatim, as [`Factory::compile_with_args`] does for a file.
    ///
    /// `name` is more than a label: a caller that read the source from a file
    /// passes that file's path, against whose directory the compiler resolves
    /// the source's relative imports, and which diagnostics cite.
    ///
    /// # Errors
    /// As [`Factory::compile`].
    pub fn compile_from_string_with_args(
        name: &str,
        source: &str,
        import_dirs: &[String],
        extra_args: &[String],
        double: bool,
        opt_level: i32,
    ) -> Result<Self, String> {
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let c_source = CString::new(source).map_err(|e| e.to_string())?;
        Self::create(
            import_dirs,
            extra_args,
            double,
            Source::Text {
                name: &c_name,
                source: &c_source,
            },
            opt_level,
        )
    }

    /// Whether instances from this factory were compiled for double-precision
    /// samples.
    #[must_use]
    pub const fn is_double(&self) -> bool {
        self.double
    }

    /// The key of the compiled program: a digest of its canonical FIR and of
    /// the options that shape the code.
    ///
    /// Two compilations of one source give the same key when the compiler is
    /// deterministic, and then share one cached factory within a process.
    /// `--check determinism` uses a separate process so its second render
    /// executes an independent JIT even when the keys agree.
    #[must_use]
    pub fn sha_key(&self) -> String {
        // SAFETY: `self.factory` is live for as long as `self`.
        unsafe { self.factory.sha_key() }
    }

    /// The engine that compiled this factory.
    #[must_use]
    pub fn engine(&self) -> Engine {
        match self.factory {
            FactoryHandle::Cranelift(_) => Engine::Cranelift,
            #[cfg(feature = "llvm")]
            FactoryHandle::Llvm(_) => Engine::Llvm,
        }
    }
}

/// A raw factory pointer a constructor returned, null on failure.
trait IsNull {
    fn is_null(&self) -> bool;
}

impl IsNull for *mut crate::types::CraneliftDspFactory {
    fn is_null(&self) -> bool {
        <*mut _>::is_null(*self)
    }
}

impl From<*mut crate::types::CraneliftDspFactory> for FactoryHandle {
    fn from(raw: *mut crate::types::CraneliftDspFactory) -> Self {
        Self::Cranelift(raw)
    }
}

#[cfg(feature = "llvm")]
impl IsNull for *mut llvm_ffi::capi::CFactory {
    fn is_null(&self) -> bool {
        <*mut _>::is_null(*self)
    }
}

#[cfg(feature = "llvm")]
impl From<*mut llvm_ffi::capi::CFactory> for FactoryHandle {
    fn from(raw: *mut llvm_ffi::capi::CFactory) -> Self {
        Self::Llvm(raw)
    }
}

/// The Cranelift constructor of `source`.
///
/// # Safety
///
/// `argv` must hold `argc` C strings and `err` 4096 writable bytes.
unsafe fn cranelift_factory(
    source: Source<'_>,
    argc: c_int,
    argv: *const *const c_char,
    err: *mut c_char,
    opt_level: i32,
) -> *mut crate::types::CraneliftDspFactory {
    // SAFETY: the caller's contract; the strings of `source` outlive the call.
    unsafe {
        match source {
            Source::File(path) => {
                createCCraneliftDSPFactoryFromFile(path.as_ptr(), argc, argv, err, opt_level)
            }
            Source::Text { name, source } => createCCraneliftDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                argc,
                argv,
                err,
                opt_level,
            ),
        }
    }
}

/// The LLVM constructor of `source`, for the host target.
///
/// # Safety
///
/// As [`cranelift_factory`].
#[cfg(feature = "llvm")]
unsafe fn llvm_factory(
    source: Source<'_>,
    argc: c_int,
    argv: *const *const c_char,
    err: *mut c_char,
    opt_level: i32,
) -> *mut llvm_ffi::capi::CFactory {
    use llvm_ffi::capi::factory::{createCDSPFactoryFromFile, createCDSPFactoryFromString};
    // SAFETY: the caller's contract; a null target is the host's.
    unsafe {
        match source {
            Source::File(path) => createCDSPFactoryFromFile(
                path.as_ptr(),
                argc,
                argv,
                std::ptr::null(),
                err,
                opt_level,
            ),
            Source::Text { name, source } => createCDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                argc,
                argv,
                std::ptr::null(),
                err,
                opt_level,
            ),
        }
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        // SAFETY: `self.factory` was produced by this module and is freed
        // exactly once, after every `Probe` referencing it (via `Rc`) has
        // already freed its own instance.
        unsafe {
            self.factory.delete();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Factory, c_char, compile_error};

    /// The complete text survives a success and any failure that does not
    /// report through `error_msg`, so it may be stale: it is used only when
    /// it extends the summary of the failure at hand.
    #[test]
    fn a_stale_complete_text_is_not_attributed_to_another_failure() {
        let stale = Factory::compile_from_string("stale", "process = _ : *(0.5 ;", &[], true, 0)
            .err()
            .expect("a syntax error");
        assert!(stale.contains("FRS-PARSE-0001"));

        let mut error_msg = [0 as c_char; 4096];
        for (slot, byte) in error_msg.iter_mut().zip(b"some other failure") {
            *slot = *byte as c_char;
        }
        assert_eq!(compile_error(&error_msg), "some other failure");

        // A failure that wrote nothing to its buffer: every text extends the
        // empty one, and none of them is about this failure.
        assert_eq!(compile_error(&[0 as c_char; 4096]), "");
    }
}
