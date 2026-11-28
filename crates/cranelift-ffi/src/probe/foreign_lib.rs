//! `faustprobe --foreign-lib`: foreign functions bound from shared libraries.
//!
//! Phase J4 of `porting/nffunction-jit-support-plan-2026-11-28-en.md`
//! (decision D2(a)). A JIT does not compile the header an `ffunction` or an
//! `nffunction` names, so a program calling one runs only when a host binds
//! the function. A stand-alone probe has no host: the user builds the adapter
//! once as a shared library (`cc -shared -O3 adapter.c -o libnf.dylib`), and
//! the probe loads it and binds every foreign function of the program it
//! exports, on both engines, before the factory is created:
//!
//! - Cranelift: by address, `registerCCraneliftForeignFunction`;
//! - LLVM: by name, `registerCForeignFunction`, the LLVM JIT then finding the
//!   symbol among the process's, where loading the library with
//!   `RTLD_GLOBAL` (Unix) put it.
//!
//! No C entry point is added (decision D1). The libraries stay loaded for
//! the life of the process: a JIT factory keeps calling their addresses.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::factory::registerCCraneliftForeignFunction;

/// Every library loaded, never unloaded: the bound addresses must stay valid
/// while any factory may call them.
static LOADED: Mutex<Vec<libloading::Library>> = Mutex::new(Vec::new());

/// The shared libraries of `--foreign-lib`, loaded.
#[derive(Debug)]
pub struct ForeignLibraries {
    paths: Vec<PathBuf>,
    /// Indexes into [`LOADED`], one per path.
    slots: Vec<usize>,
}

impl ForeignLibraries {
    /// Loads each library, in order.
    ///
    /// # Errors
    /// The path and the loader's reason, for the first library that does not
    /// load.
    pub fn open(paths: &[PathBuf]) -> Result<Self, String> {
        let mut loaded = LOADED
            .lock()
            .map_err(|_| "foreign library registry poisoned")?;
        let mut slots = Vec::with_capacity(paths.len());
        for path in paths {
            let library =
                load(path).map_err(|error| format!("--foreign-lib {}: {error}", path.display()))?;
            slots.push(loaded.len());
            loaded.push(library);
        }
        Ok(Self {
            paths: paths.to_vec(),
            slots,
        })
    }

    /// The libraries, as the user named them, for a message.
    #[must_use]
    pub fn describe(&self) -> String {
        let names: Vec<String> = self.paths.iter().map(|p| p.display().to_string()).collect();
        names.join(", ")
    }

    /// The address of `name` in the first library that exports it.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<*const c_void> {
        let loaded = LOADED.lock().ok()?;
        self.slots.iter().find_map(|&slot| {
            // SAFETY: the symbol is only read as an address, never called
            // here; the library stays loaded (`LOADED`).
            unsafe {
                loaded[slot]
                    .get::<unsafe extern "C" fn()>(name.as_bytes())
                    .ok()
                    .map(|symbol| *symbol as *const c_void)
            }
        })
    }

    /// Binds every name of `names` one of the libraries exports, for both
    /// engines, and returns the others. A name the JITs already resolve (a
    /// math function of the backends or of the C library) is left alone.
    pub fn bind(&self, names: &[String]) -> Vec<String> {
        let native: std::collections::HashSet<&str> =
            codegen::backends::cranelift::native_host_symbols()
                .into_iter()
                .map(|(symbol, _)| symbol)
                .collect();
        let mut unresolved = Vec::new();
        for name in names.iter().filter(|name| !native.contains(name.as_str())) {
            let Some(address) = self.lookup(name) else {
                unresolved.push(name.clone());
                continue;
            };
            let Ok(c_name) = std::ffi::CString::new(name.as_str()) else {
                unresolved.push(name.clone());
                continue;
            };
            // SAFETY: a C string and the address of the exported function.
            unsafe { registerCCraneliftForeignFunction(c_name.as_ptr(), address.cast_mut()) };
            #[cfg(feature = "llvm")]
            // SAFETY: a C string.
            unsafe {
                llvm_ffi::capi::factory::registerCForeignFunction(c_name.as_ptr());
            }
        }
        unresolved
    }
}

/// Loads `path`, its symbols global on Unix so that the LLVM JIT's lookup
/// among the process's symbols finds them.
fn load(path: &Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(unix)]
    {
        use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
        // SAFETY: loading runs the library's initializers, which the user
        // asked for by naming it.
        unsafe { Library::open(Some(path), RTLD_NOW | RTLD_GLOBAL) }.map(Into::into)
    }
    #[cfg(not(unix))]
    {
        // SAFETY: as above.
        unsafe { libloading::Library::new(path) }
    }
}
