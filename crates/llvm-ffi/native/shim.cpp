// LLVM target initialization for the faust-rs LLVM backend.
//
// `LLVMInitializeNative*` are `static inline` in `llvm-c/Target.h`, so they
// need a compiled unit; `llvm-sys` would provide one, but it is disabled
// (`disable-alltargets-init`) so that this archive is emitted before the LLVM
// archives on the link line, which GNU ld requires for static LLVM builds.
// Later phases add the resolved-CPU-feature queries the C API lacks here.
#include <llvm-c/Target.h>

extern "C" int faust_llvm_initialize_native_target(void) {
  if (LLVMInitializeNativeTarget()) {
    return 1;
  }
  if (LLVMInitializeNativeAsmPrinter()) {
    return 2;
  }
  if (LLVMInitializeNativeAsmParser()) {
    return 3;
  }
  return 0;
}
