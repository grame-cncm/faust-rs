/************************** BEGIN llvm-dsp.h *******************************
 * C++ API of the Faust LLVM backend — faust-rs port (crates/llvm-ffi).
 *
 * The classes and functions are those of the C++ libfaust
 * `faust/dsp/llvm-dsp.h` (`llvm_dsp_factory`, `llvm_dsp`,
 * `createDSPFactoryFromString`, ...), so a host written for libfaust-LLVM
 * builds unchanged against libfaust-rs (decision D4). They are implemented
 * inline over the C API of `llvm-dsp-c.h`, which this header declares itself
 * under private opaque type names, as `cranelift-dsp.h` does.
 *
 * Adapted from the reference (porting/llvm-dsp-ffi-parity-matrix-en.md):
 * - each factory function returns a new wrapper object holding one cache
 *   reference: two calls returning the same cached factory give two wrapper
 *   pointers. Release each with deleteDSPFactory, never with `delete`;
 * - deleting a factory deletes its instances, as in C++: an `llvm_dsp` must
 *   not be deleted after its factory;
 * - setMemoryManager binds the manager through the versioned faust-rs ABI
 *   (setCLLVMMemoryManager), so its begin/info/end receive the -mem0 zones,
 *   as the cranelift_dsp_factory wrapper does; the faust-rs Int64/Bool
 *   categories map to the generic object categories of
 *   dsp_memory_manager::MemType;
 * - not declared yet (phase L4): the bitcode, IR and machine-code families.
 ***************************************************************************/

#ifndef LLVM_DSP_H
#define LLVM_DSP_H

#include <cstring>
#include <string>
#include <vector>

#include "faust/dsp/dsp.h"
#include "faust/gui/meta.h"
#include "faust/gui/CInterface.h"
#include "faust/gui/CGlue.h"
#include "libfaust-signal-c.h"
#include "faust-memory-manager.h"

#ifndef FAUSTFLOAT
#define FAUSTFLOAT float
#endif

/* The signal vector of the C++ Signal API (`faust/dsp/libfaust-signal.h`). */
typedef std::vector<Signal> tvec;

extern "C" {
/* The C API, under private opaque type names (see llvm-dsp-c.h). */
typedef struct llvm_rs_cfactory llvm_rs_cfactory;
typedef struct llvm_rs_cdsp llvm_rs_cdsp;

const char* getCLibFaustVersion(void);
char* getCDSPMachineTarget(void);
llvm_rs_cfactory* getCDSPFactoryFromSHAKey(const char* sha_key);
llvm_rs_cfactory* createCDSPFactoryFromFile(const char* filename, int argc, const char* argv[],
                                            const char* target, char* error_msg, int opt_level);
llvm_rs_cfactory* createCDSPFactoryFromString(const char* name_app, const char* dsp_content,
                                              int argc, const char* argv[], const char* target,
                                              char* error_msg, int opt_level);
llvm_rs_cfactory* createCDSPFactoryFromSignals(const char* name_app, Signal* signals, int argc,
                                               const char* argv[], const char* target,
                                               char* error_msg, int opt_level);
llvm_rs_cfactory* createCDSPFactoryFromBoxes(const char* name_app, Box box, int argc,
                                             const char* argv[], const char* target,
                                             char* error_msg, int opt_level);
bool deleteCDSPFactory(llvm_rs_cfactory* factory);
char* getCName(llvm_rs_cfactory* factory);
char* getCSHAKey(llvm_rs_cfactory* factory);
char* getCDSPCode(llvm_rs_cfactory* factory);
char* getCDSPFactoryJSON(llvm_rs_cfactory* factory);
char* getCDSPFactoryCompileOptions(llvm_rs_cfactory* factory);
char* getCTarget(llvm_rs_cfactory* factory);
const char** getCDSPFactoryLibraryList(llvm_rs_cfactory* factory);
const char** getCDSPFactoryIncludePathnames(llvm_rs_cfactory* factory);
const char** getCWarningMessages(llvm_rs_cfactory* factory);
void deleteAllCDSPFactories(void);
const char** getAllCDSPFactories(void);
void classCInit(llvm_rs_cfactory* factory, int sample_rate);
bool startMTDSPFactories(void);
void stopMTDSPFactories(void);
int getNumInputsCDSPInstance(llvm_rs_cdsp* dsp);
int getNumOutputsCDSPInstance(llvm_rs_cdsp* dsp);
void buildUserInterfaceCDSPInstance(llvm_rs_cdsp* dsp, UIGlue* interface);
int getSampleRateCDSPInstance(llvm_rs_cdsp* dsp);
void initCDSPInstance(llvm_rs_cdsp* dsp, int sample_rate);
void instanceInitCDSPInstance(llvm_rs_cdsp* dsp, int sample_rate);
void instanceConstantsCDSPInstance(llvm_rs_cdsp* dsp, int sample_rate);
void instanceResetUserInterfaceCDSPInstance(llvm_rs_cdsp* dsp);
void instanceClearCDSPInstance(llvm_rs_cdsp* dsp);
llvm_rs_cdsp* cloneCDSPInstance(llvm_rs_cdsp* dsp);
void metadataCDSPInstance(llvm_rs_cdsp* dsp, MetaGlue* meta);
void computeCDSPInstance(llvm_rs_cdsp* dsp, int count, FAUSTFLOAT** input, FAUSTFLOAT** output);
bool setCLLVMMemoryManager(llvm_rs_cfactory* factory, const faust_memory_manager* manager,
                           char* error_msg);
llvm_rs_cdsp* createCDSPInstance(llvm_rs_cfactory* factory);
void deleteCDSPInstance(llvm_rs_cdsp* dsp);
void registerCForeignFunction(const char* function_name);
void freeCMemory(void* ptr);
}

namespace llvm_rs_detail {

inline std::string take(char* raw)
{
    if (!raw) {
        return std::string();
    }
    std::string result(raw);
    freeCMemory(raw);
    return result;
}

inline std::vector<std::string> strings(const char** items, bool owned)
{
    std::vector<std::string> result;
    if (!items) {
        return result;
    }
    for (const char** it = items; *it; ++it) {
        result.emplace_back(*it);
        if (owned) {
            freeCMemory(const_cast<char*>(*it));
        }
    }
    if (owned) {
        freeCMemory(const_cast<char**>(items));
    }
    return result;
}

inline std::vector<const char*> argv(int argc, const char* argv[])
{
    return std::vector<const char*>(argv, argv + (argc > 0 ? argc : 0));
}

} // namespace llvm_rs_detail

class llvm_dsp_factory;

/* A DSP instance, to be deleted with C++ `delete` (before its factory). */
class LIBFAUST_API llvm_dsp : public dsp {

    private:

        llvm_rs_cdsp* fImpl;

    public:

        explicit llvm_dsp(llvm_rs_cdsp* impl) : fImpl(impl) {}

        virtual ~llvm_dsp()
        {
            if (fImpl) {
                deleteCDSPInstance(fImpl);
            }
        }

        int getNumInputs() { return getNumInputsCDSPInstance(fImpl); }

        int getNumOutputs() { return getNumOutputsCDSPInstance(fImpl); }

        void buildUserInterface(UI* ui_interface)
        {
            UIGlue glue;
            buildUIGlue(&glue, ui_interface, sizeof(FAUSTFLOAT) == sizeof(double));
            buildUserInterfaceCDSPInstance(fImpl, &glue);
        }

        int getSampleRate() { return getSampleRateCDSPInstance(fImpl); }

        void init(int sample_rate) { initCDSPInstance(fImpl, sample_rate); }

        void instanceInit(int sample_rate) { instanceInitCDSPInstance(fImpl, sample_rate); }

        void instanceConstants(int sample_rate) { instanceConstantsCDSPInstance(fImpl, sample_rate); }

        void instanceResetUserInterface() { instanceResetUserInterfaceCDSPInstance(fImpl); }

        void instanceClear() { instanceClearCDSPInstance(fImpl); }

        llvm_dsp* clone()
        {
            llvm_rs_cdsp* cloned = cloneCDSPInstance(fImpl);
            return cloned ? new llvm_dsp(cloned) : nullptr;
        }

        void metadata(Meta* m)
        {
            MetaGlue glue;
            buildMetaGlue(&glue, m);
            metadataCDSPInstance(fImpl, &glue);
        }

        void compute(int count, FAUSTFLOAT** inputs, FAUSTFLOAT** outputs)
        {
            computeCDSPInstance(fImpl, count, inputs, outputs);
        }
};

/* A compiled factory, to be released with deleteDSPFactory. */
class LIBFAUST_API llvm_dsp_factory : public dsp_factory {

    private:

        llvm_rs_cfactory* fImpl;
        dsp_memory_manager* fManager;
        faust_memory_manager fManagerApi;

        static llvm_dsp_factory* self(void* context) { return static_cast<llvm_dsp_factory*>(context); }

        static void managerBegin(void* context, size_t count) { self(context)->fManager->begin(count); }

        static void managerInfo(void* context, const char* name, faust_memory_type type, size_t count,
                                size_t size_bytes, size_t, uint64_t reads, uint64_t writes)
        {
            self(context)->fManager->info(name, legacyType(type), count, size_bytes,
                                          static_cast<size_t>(reads), static_cast<size_t>(writes));
        }

        static dsp_memory_manager::MemType legacyType(faust_memory_type type)
        {
            switch (type) {
                case kMemInt64:
                case kMemBool:
                    return dsp_memory_manager::kObj;
                case kMemInt64Ptr:
                case kMemBoolPtr:
                    return dsp_memory_manager::kObj_ptr;
                default:
                    return static_cast<dsp_memory_manager::MemType>(type);
            }
        }

        static void managerEnd(void* context) { self(context)->fManager->end(); }

        static void* managerAllocate(void* context, size_t size_bytes, size_t)
        {
            return self(context)->fManager->allocate(size_bytes);
        }

        static void managerDestroy(void* context, void* address, size_t, size_t)
        {
            self(context)->fManager->destroy(address);
        }

    public:

        explicit llvm_dsp_factory(llvm_rs_cfactory* impl) : fImpl(impl), fManager(nullptr)
        {
            fManagerApi.abi_version = FAUST_MEMORY_MANAGER_ABI_VERSION;
            fManagerApi.struct_size = sizeof(fManagerApi);
            fManagerApi.context = this;
            fManagerApi.begin = managerBegin;
            fManagerApi.info = managerInfo;
            fManagerApi.end = managerEnd;
            fManagerApi.allocate = managerAllocate;
            fManagerApi.destroy = managerDestroy;
        }

        virtual ~llvm_dsp_factory() {}

        llvm_rs_cfactory* get() const { return fImpl; }

        std::string getName() { return llvm_rs_detail::take(getCName(fImpl)); }

        /* The target the factory was compiled for, `<triple>:<cpu>`. */
        std::string getTarget() { return llvm_rs_detail::take(getCTarget(fImpl)); }

        std::string getSHAKey() { return llvm_rs_detail::take(getCSHAKey(fImpl)); }

        std::string getDSPCode() { return llvm_rs_detail::take(getCDSPCode(fImpl)); }

        std::string getJSON() { return llvm_rs_detail::take(getCDSPFactoryJSON(fImpl)); }

        std::string getCompileOptions() { return llvm_rs_detail::take(getCDSPFactoryCompileOptions(fImpl)); }

        std::vector<std::string> getLibraryList()
        {
            return llvm_rs_detail::strings(getCDSPFactoryLibraryList(fImpl), false);
        }

        std::vector<std::string> getIncludePathnames()
        {
            return llvm_rs_detail::strings(getCDSPFactoryIncludePathnames(fImpl), false);
        }

        std::vector<std::string> getWarningMessages()
        {
            return llvm_rs_detail::strings(getCWarningMessages(fImpl), true);
        }

        llvm_dsp* createDSPInstance()
        {
            llvm_rs_cdsp* dsp = createCDSPInstance(fImpl);
            return dsp ? new llvm_dsp(dsp) : nullptr;
        }

        void classInit(int sample_rate) { classCInit(fImpl, sample_rate); }

        /* Binds `manager` to a -mem0 factory (ignored otherwise, as a failed
         * binding is: the previous manager stays). */
        void setMemoryManager(dsp_memory_manager* manager)
        {
            char error[4096] = {0};
            dsp_memory_manager* previous = fManager;
            fManager = manager;
            if (!manager || !setCLLVMMemoryManager(fImpl, &fManagerApi, error)) {
                fManager = previous;
            }
        }

        dsp_memory_manager* getMemoryManager() { return fManager; }
};

inline std::string getDSPMachineTarget()
{
    return llvm_rs_detail::take(getCDSPMachineTarget());
}

inline llvm_dsp_factory* llvm_rs_wrap(llvm_rs_cfactory* impl)
{
    return impl ? new llvm_dsp_factory(impl) : nullptr;
}

inline llvm_dsp_factory* getDSPFactoryFromSHAKey(const std::string& sha_key)
{
    return llvm_rs_wrap(getCDSPFactoryFromSHAKey(sha_key.c_str()));
}

inline llvm_dsp_factory* createDSPFactoryFromFile(const std::string& filename,
                                                  int argc, const char* argv[],
                                                  const std::string& target,
                                                  std::string& error_msg,
                                                  int opt_level = -1)
{
    char error[4096] = {0};
    std::vector<const char*> args = llvm_rs_detail::argv(argc, argv);
    llvm_rs_cfactory* impl = createCDSPFactoryFromFile(filename.c_str(), argc, args.data(),
                                                       target.c_str(), error, opt_level);
    error_msg = error;
    return llvm_rs_wrap(impl);
}

inline llvm_dsp_factory* createDSPFactoryFromString(const std::string& name_app,
                                                    const std::string& dsp_content,
                                                    int argc, const char* argv[],
                                                    const std::string& target,
                                                    std::string& error_msg,
                                                    int opt_level = -1)
{
    char error[4096] = {0};
    std::vector<const char*> args = llvm_rs_detail::argv(argc, argv);
    llvm_rs_cfactory* impl = createCDSPFactoryFromString(name_app.c_str(), dsp_content.c_str(),
                                                         argc, args.data(), target.c_str(),
                                                         error, opt_level);
    error_msg = error;
    return llvm_rs_wrap(impl);
}

inline llvm_dsp_factory* createDSPFactoryFromSignals(const std::string& name_app,
                                                     tvec signals_vec,
                                                     int argc, const char* argv[],
                                                     const std::string& target,
                                                     std::string& error_msg,
                                                     int opt_level = -1)
{
    char error[4096] = {0};
    signals_vec.push_back(nullptr);
    std::vector<const char*> args = llvm_rs_detail::argv(argc, argv);
    llvm_rs_cfactory* impl = createCDSPFactoryFromSignals(name_app.c_str(), signals_vec.data(),
                                                          argc, args.data(), target.c_str(),
                                                          error, opt_level);
    error_msg = error;
    return llvm_rs_wrap(impl);
}

inline llvm_dsp_factory* createDSPFactoryFromBoxes(const std::string& name_app, Box box,
                                                   int argc, const char* argv[],
                                                   const std::string& target,
                                                   std::string& error_msg,
                                                   int opt_level = -1)
{
    char error[4096] = {0};
    std::vector<const char*> args = llvm_rs_detail::argv(argc, argv);
    llvm_rs_cfactory* impl = createCDSPFactoryFromBoxes(name_app.c_str(), box, argc,
                                                        args.data(), target.c_str(), error,
                                                        opt_level);
    error_msg = error;
    return llvm_rs_wrap(impl);
}

/* Releases the wrapper's cache reference and the wrapper; true when the
 * factory itself was deleted. */
inline bool deleteDSPFactory(llvm_dsp_factory* factory)
{
    if (!factory) {
        return false;
    }
    bool deleted = deleteCDSPFactory(factory->get());
    delete factory;
    return deleted;
}

inline void deleteAllDSPFactories() { deleteAllCDSPFactories(); }

inline std::vector<std::string> getAllDSPFactories()
{
    return llvm_rs_detail::strings(getAllCDSPFactories(), true);
}

inline void registerForeignFunction(const std::string& function_name)
{
    registerCForeignFunction(function_name.c_str());
}

#endif
/************************** END llvm-dsp.h ********************************/
