/************************** BEGIN llvm-dsp-c.h ****************************
 * C API of the Faust LLVM backend — faust-rs port (crates/llvm-ffi).
 *
 * The declarations and symbol names are those of the C++ libfaust
 * `faust/dsp/llvm-dsp-c.h` (decision D4 of
 * porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md), so a C
 * host written for libfaust-LLVM builds unchanged against libfaust-rs. A
 * process cannot load C++ libfaust and an LLVM-enabled libfaust-rs together.
 *
 * `-mem0` factories take their storage from a host memory manager, bound
 * with the C++ `setCMemoryManager` (MemoryManagerGlue) or with the versioned
 * `setCLLVMMemoryManager` (a faust-rs extension; see faust-memory-manager.h).
 *
 * Serialized factories (phase L4): bitcode and machine-code strings are
 * base64, files hold the raw bytes, IR is text. `target` is NULL, "" or the
 * host target: the backend does not cross-compile. A -mem0 factory, or one
 * read from machine code for the bitcode and IR writers, is not written
 * (NULL / false). The mapping status of each family is in
 * porting/llvm-dsp-ffi-parity-matrix-en.md.
 *
 * Every string and string array returned must be freed with freeCMemory.
 ***************************************************************************/

#ifndef LLVM_DSP_C_H
#define LLVM_DSP_C_H

#include <stdbool.h>
#include "faust/gui/CInterface.h"
#include "libfaust-signal-c.h"
#include "faust-memory-manager.h"

#ifndef FAUSTFLOAT
#define FAUSTFLOAT float
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* Opaque types. */
#ifdef _MSC_VER
typedef void llvm_dsp_factory;
typedef void llvm_dsp;
#else
typedef struct llvm_dsp_factory llvm_dsp_factory;
typedef struct llvm_dsp llvm_dsp;
#endif

/* The library version, a static string. */
const char* getCLibFaustVersion(void);

/* The host target, `<triple>:<cpu>`. */
char* getCDSPMachineTarget(void);

/* The cached factory of a SHA key, with one more reference, or NULL. */
llvm_dsp_factory* getCDSPFactoryFromSHAKey(const char* sha_key);

/* Factory creation. `target` is NULL, "" or the host target (the JIT only
 * compiles for the host); `error_msg` holds 4096 bytes; `opt_level` is 0 to 3,
 * -1 for the maximum. An identical factory comes from the cache. */
llvm_dsp_factory* createCDSPFactoryFromFile(const char* filename,
                                            int argc, const char* argv[],
                                            const char* target,
                                            char* error_msg,
                                            int opt_level);

llvm_dsp_factory* createCDSPFactoryFromString(const char* name_app,
                                              const char* dsp_content,
                                              int argc, const char* argv[],
                                              const char* target,
                                              char* error_msg,
                                              int opt_level);

llvm_dsp_factory* createCDSPFactoryFromSignals(const char* name_app,
                                               Signal* signals,
                                               int argc, const char* argv[],
                                               const char* target,
                                               char* error_msg,
                                               int opt_level);

llvm_dsp_factory* createCDSPFactoryFromBoxes(const char* name_app,
                                             Box box,
                                             int argc, const char* argv[],
                                             const char* target,
                                             char* error_msg,
                                             int opt_level);

/* Releases one reference; true when the factory (and its instances) was
 * deleted. */
bool deleteCDSPFactory(llvm_dsp_factory* factory);

char* getCName(llvm_dsp_factory* factory);
char* getCSHAKey(llvm_dsp_factory* factory);
char* getCDSPCode(llvm_dsp_factory* factory);
char* getCDSPFactoryJSON(llvm_dsp_factory* factory);
char* getCDSPFactoryCompileOptions(llvm_dsp_factory* factory);
char* getCTarget(llvm_dsp_factory* factory);
const char** getCDSPFactoryLibraryList(llvm_dsp_factory* factory);
const char** getCDSPFactoryIncludePathnames(llvm_dsp_factory* factory);
const char** getCWarningMessages(llvm_dsp_factory* factory);

void deleteAllCDSPFactories(void);
const char** getAllCDSPFactories(void);

/* Static tables initialization. */
void classCInit(llvm_dsp_factory* factory, int sample_rate);

bool startMTDSPFactories(void);
void stopMTDSPFactories(void);

/* Instances. */
int getNumInputsCDSPInstance(llvm_dsp* dsp);
int getNumOutputsCDSPInstance(llvm_dsp* dsp);
void buildUserInterfaceCDSPInstance(llvm_dsp* dsp, UIGlue* interface);
int getSampleRateCDSPInstance(llvm_dsp* dsp);
void initCDSPInstance(llvm_dsp* dsp, int sample_rate);
void instanceInitCDSPInstance(llvm_dsp* dsp, int sample_rate);
void instanceConstantsCDSPInstance(llvm_dsp* dsp, int sample_rate);
void instanceResetUserInterfaceCDSPInstance(llvm_dsp* dsp);
void instanceClearCDSPInstance(llvm_dsp* dsp);
llvm_dsp* cloneCDSPInstance(llvm_dsp* dsp);
void metadataCDSPInstance(llvm_dsp* dsp, MetaGlue* meta);
void computeCDSPInstance(llvm_dsp* dsp, int count, FAUSTFLOAT** input, FAUSTFLOAT** output);

/* Binds the C++ MemoryManagerGlue to a -mem0 factory (allocate/destroy only;
 * the zones are not described to it). Ignored for a factory without -mem0. */
void setCMemoryManager(llvm_dsp_factory* factory, MemoryManagerGlue* manager);

/* Binds the versioned faust-rs memory manager to a -mem0 factory and
 * describes its zones to it; false, with `error_msg` (4096 bytes) filled, for
 * a factory without -mem0, an invalid table, or a replacement after
 * allocation. A -mem0 factory creates no instance before a manager is bound. */
bool setCLLVMMemoryManager(llvm_dsp_factory* factory,
                           const faust_memory_manager* manager,
                           char* error_msg);

llvm_dsp* createCDSPInstance(llvm_dsp_factory* factory);
void deleteCDSPInstance(llvm_dsp* dsp);

/* Serialized factories. A factory read back is keyed by the SHA-1 of what was
 * read; reading the same code twice returns the cached factory. */
llvm_dsp_factory* readCDSPFactoryFromBitcode(const char* bit_code, const char* target,
                                             char* error_msg, int opt_level);
char* writeCDSPFactoryToBitcode(llvm_dsp_factory* factory);
llvm_dsp_factory* readCDSPFactoryFromBitcodeFile(const char* bit_code_path, const char* target,
                                                 char* error_msg, int opt_level);
bool writeCDSPFactoryToBitcodeFile(llvm_dsp_factory* factory, const char* bit_code_path);

llvm_dsp_factory* readCDSPFactoryFromIR(const char* ir_code, const char* target,
                                        char* error_msg, int opt_level);
char* writeCDSPFactoryToIR(llvm_dsp_factory* factory);
llvm_dsp_factory* readCDSPFactoryFromIRFile(const char* ir_code_path, const char* target,
                                            char* error_msg, int opt_level);
bool writeCDSPFactoryToIRFile(llvm_dsp_factory* factory, const char* ir_code_path);

/* Note the argument order of the C++ API: `error_msg` before `target`. */
llvm_dsp_factory* readCDSPFactoryFromMachine(const char* machine_code, char* error_msg,
                                             const char* target);
char* writeCDSPFactoryToMachine(llvm_dsp_factory* factory, const char* target);
llvm_dsp_factory* readCDSPFactoryFromMachineFile(const char* machine_code_path,
                                                 const char* target, char* error_msg);
bool writeCDSPFactoryToMachineFile(llvm_dsp_factory* factory, const char* machine_code_path,
                                   const char* target);

/* Registers a foreign function name, resolved among the process's symbols
 * with the types of its `ffunction` declaration. */
void registerCForeignFunction(const char* function_name);

void freeCMemory(void* ptr);

#ifdef __cplusplus
}
#endif

#endif
/************************** END llvm-dsp-c.h ******************************/
