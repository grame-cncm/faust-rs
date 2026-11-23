// A C++ host of llvm-dsp.h, as one written for C++ libfaust-LLVM would be,
// built and run against an LLVM-enabled libfaust-rs by
// `cargo run -p xtask -- libfaust-export-check` (when LLVM_SYS_211_PREFIX is
// set and the Faust architecture headers are found).
//
// It checks: factory creation and the cache, MapUI zones, global `declare`s
// in metadata(), compute, and -mem0 through llvm_dsp_factory::setMemoryManager
// (no instance before a manager, the same output after, every allocation
// given back).

#include <cstdio>
#include <cstdlib>
#include <map>

#include "llvm-dsp.h"
#include "faust/gui/MapUI.h"

#define CHECK(cond)                                                          \
    do {                                                                     \
        if (!(cond)) {                                                       \
            std::fprintf(stderr, "llvm_cpp_client: failed: %s (line %d)\n",  \
                         #cond, __LINE__);                                   \
            return 1;                                                        \
        }                                                                    \
    } while (0)

static const char* kProgram =
    "declare author \"client\";\n"
    "process = _ <: @(100), *(hslider(\"gain\", 0.5, 0, 1, 0.01)) :> _;\n";

struct AuthorMeta : Meta {
    std::string author;
    void declare(const char* key, const char* value)
    {
        if (std::string(key) == "author") author = value;
    }
};

struct CountingManager : dsp_memory_manager {
    std::map<void*, size_t> live;
    size_t described = 0;
    void begin(size_t) { described = 0; }
    void info(const char*, MemType, size_t, size_t, size_t, size_t) { described++; }
    void end() {}
    void* allocate(size_t size)
    {
        void* ptr = std::calloc(1, size);
        live[ptr] = size;
        return ptr;
    }
    void destroy(void* ptr)
    {
        live.erase(ptr);
        std::free(ptr);
    }
};

static float render(llvm_dsp* dsp)
{
    dsp->init(44100);
    FAUSTFLOAT in[256], out[256];
    for (int i = 0; i < 256; i++) in[i] = (i % 13) / 13.f;
    FAUSTFLOAT* ins[] = {in};
    FAUSTFLOAT* outs[] = {out};
    dsp->compute(256, ins, outs);
    float sum = 0;
    for (int i = 0; i < 256; i++) sum += out[i] * (i + 1);
    return sum;
}

int main()
{
    std::string error;
    llvm_dsp_factory* factory = createDSPFactoryFromString("client", kProgram, 0, nullptr, "", error);
    CHECK(factory);
    CHECK(factory->getTarget() == getDSPMachineTarget());

    llvm_dsp* dsp = factory->createDSPInstance();
    CHECK(dsp);
    dsp->init(44100);
    MapUI ui;
    dsp->buildUserInterface(&ui);
    CHECK(ui.getParamValue("gain") == 0.5f);
    AuthorMeta meta;
    dsp->metadata(&meta);
    CHECK(meta.author == "client");
    float plain = render(dsp);
    delete dsp;

    llvm_dsp_factory* again = createDSPFactoryFromString("client", kProgram, 0, nullptr, "", error);
    CHECK(again && again->getSHAKey() == factory->getSHAKey());
    CHECK(!deleteDSPFactory(again));

    const char* argv[] = {"-mem0"};
    llvm_dsp_factory* managed = createDSPFactoryFromString("client", kProgram, 1, argv, "", error);
    CHECK(managed);
    CHECK(managed->createDSPInstance() == nullptr);
    CountingManager manager;
    managed->setMemoryManager(&manager);
    CHECK(managed->getMemoryManager() == &manager);
    CHECK(manager.described >= 2);
    llvm_dsp* mdsp = managed->createDSPInstance();
    CHECK(mdsp);
    CHECK(render(mdsp) == plain);
    delete mdsp;
    CHECK(deleteDSPFactory(managed));
    CHECK(manager.live.empty());

    // Phase L4: the three serialized forms read back compute the same.
    std::string bitcode = writeDSPFactoryToBitcode(factory);
    std::string ir = writeDSPFactoryToIR(factory);
    std::string machine = writeDSPFactoryToMachine(factory, "");
    CHECK(!bitcode.empty() && !ir.empty() && !machine.empty());
    llvm_dsp_factory* read[] = {
        readDSPFactoryFromBitcode(bitcode, "", error),
        readDSPFactoryFromIR(ir, "", error),
        readDSPFactoryFromMachine(machine, "", error),
    };
    for (llvm_dsp_factory* r : read) {
        CHECK(r);
        CHECK(r->getName() == factory->getName());
        llvm_dsp* rdsp = r->createDSPInstance();
        CHECK(rdsp);
        CHECK(render(rdsp) == plain);
        delete rdsp;
        CHECK(deleteDSPFactory(r));
    }
    CHECK(writeDSPFactoryToMachine(factory, "wasm32-unknown-unknown:generic").empty());

    CHECK(deleteDSPFactory(factory));
    CHECK(getAllDSPFactories().empty());
    std::printf("llvm_cpp_client: ok\n");
    return 0;
}
