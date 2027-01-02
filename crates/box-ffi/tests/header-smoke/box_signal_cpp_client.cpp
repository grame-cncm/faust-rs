// A C++ host of libfaust-box.h and libfaust-signal.h together, written with the
// names and the signatures of the reference headers
// (faust/architecture/faust/dsp/libfaust-box.h, libfaust-signal.h): it compiles
// against those too. `cargo run -p xtask -- libfaust-export-check` builds it and
// runs it against the distributed library.

#ifdef SIGNALS_FIRST
#include "libfaust-signal.h"
#include "libfaust-box.h"
#else
#include "libfaust-box.h"
#include "libfaust-signal.h"
#endif

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <sstream>
#include <string>
#ifdef WITH_INTERPRETER
#include "interpreter-dsp.h"
#endif

using std::string;

#define CHECK(condition)                                                 \
    if (!(condition)) {                                                  \
        std::fprintf(stderr, "line %d: %s\n", __LINE__, #condition);     \
        std::exit(1);                                                    \
    }

static bool contains(const string& text, const string& part) { return text.find(part) != string::npos; }

// Constructors and matchers of boxes, with and without their fields.
static void boxes()
{
    Box x = boxWire();
    Box a, b, c, d;
    CHECK(isBoxWire(x) && !isBoxCut(x));
    Box seq = boxSeq(boxPar(x, boxReal(0.5)), boxMul());
    CHECK(isBoxSeq(seq, a, b) && isBoxPar(a, c, d) && c == x);
    int    i = 0;
    double r = 0;
    CHECK(isBoxReal(d, &r) && r == 0.5 && isBoxInt(boxInt(3), &i) && i == 3);

    // A primitive gives the constructor of its signal.
    prim2 p2 = nullptr;
    CHECK(isBoxPrim2(b, &p2) && string(prim2name(p2)) == prim2name(sigMul));
    CHECK(boxPrim2(sigMul) == boxMul());

    Box slider = boxHSlider("h:Osc/freq [unit:Hz]", boxReal(440), boxReal(20), boxReal(2000), boxReal(1));
    Box label, init, min, max, step;
    CHECK(isBoxHSlider(slider, label, init, min, max, step));
    CHECK(isBoxReal(max, &r) && r == 2000 && contains(extractName(label), "freq"));

    // Foreign functions of one argument and of two, with an int among them.
    Box f = boxFFun(kSReal, nvec{"sinhf", "sinh", "sinhl", "sinhfx"}, svec{kSReal}, "<math.h>", "\"\"");
    CHECK(isBoxFFun(f, a) && string(ffname(a)) == "sinhf" && ffarity(a) == 1);
    Box g = boxFFun(kSReal, nvec{"ldexpf", "ldexp", "ldexpl", "ldexpfx"}, svec{kSReal, kSInt}, "<math.h>", "\"\"");
    CHECK(isBoxFFun(g, a) && ffarity(a) == 2);

    int ins = 0, outs = 0;
    CHECK(getBoxType(seq, &ins, &outs) && ins == 1 && outs == 1);
    CHECK(!getBoxType(boxSeq(boxPar(x, x), x), &ins, &outs));

    CHECK(contains(printBox(seq, false, 256), "_,0.5f : *"));
    CHECK(contains(printBox(seq, true, 256), "process = "));
}

// Constructors, types and matchers of signals.
static void signals()
{
    Signal x = sigInput(0);
    Signal a, b;
    int    i = -1, op = -1;
    CHECK(isSigInput(x, &i) && i == 0);
    CHECK(isSigBinOp(sigSub(x, sigReal(0.5)), &op, a, b) && op == kSub && a == x);
    CHECK(contains(printSignal(sigMul(x, sigAdd(x, sigReal(0.5))), false, 64), "IN[0]*(IN[0]+0.5f)"));

    Signal slider = sigHSlider("gain", sigReal(0.25), sigReal(0), sigReal(1), sigReal(0.01));
    Interval it = getSigInterval(slider);
    CHECK(it.fLo == 0 && it.fHi == 1 && getSigNature(slider) == kSReal);
    Interval half(0, 0.5, -10);
    setSigInterval(slider, half);
    it = getSigInterval(slider);
    CHECK(it.fLo == 0 && it.fHi == 0.5 && it.fLSB == -10);
    std::ostringstream text;
    text << it;
    CHECK(text.str() == "Interval [0, 0.5, -10]");

    Signal power = sigPow(x, sigReal(2.5));
    CHECK(getUserData(power) != nullptr && xtendedArity(power) == 2 && string(xtendedName(power)) == "pow");
    CHECK(sigBranches(power).size() == 2);

    Signal call = sigFFun(kSReal, nvec{"ldexpf", "ldexp", "ldexpl", "ldexpfx"}, svec{kSReal, kSInt}, "<math.h>", "\"\"",
                          tvec{x, sigInt(2)});
    CHECK(isSigFFun(call, a, b) && ffarity(a) == 2);

    // A simplified recursion, by both forms of the function.
    Signal counter = sigRecursion(sigAdd(sigSelf(), sigInt(1)));
    Signal group, var, body;
    CHECK(isProj(simplifyToNormalForm(counter), &i, group) && isRec(group, var, body));
    CHECK(simplifyToNormalForm2(tvec{counter, x}).size() == 2);
    CHECK(contains(printSignal(simplifyToNormalForm(sigDelay(sigDelay(x, sigInt(500)), sigInt(200))), false, 64), "@700"));
}

// From a source to boxes, signals, and the text of other languages.
static void sources(const string& library_dir)
{
    const string program = "import(\"gain.lib\"); process = _ : *(gain) : + ~ *(0.5);";
    const char*  argv[]  = {"-I", library_dir.c_str()};
    const char*  wide[]  = {"-double"};
    int          ins = 0, outs = 0;
    string       error;
    Box          process = DSPToBoxes("prog", program, 2, argv, &ins, &outs, error);
    if (!process) std::fprintf(stderr, "%s\n", error.c_str());
    CHECK(process && ins == 1 && outs == 1);
    Box name;
    CHECK(getDefNameProperty(process, name) && string(tree2str(name)) == "process");

    tvec list = boxesToSignals(process, error);
    CHECK(list.size() == 1 && boxesToSignals2(process, error).size() == 1);
    for (const char* lang : {"c", "cpp", "rust", "wast", "fir", "interp"}) {
        string from_boxes   = createSourceFromBoxes("prog", process, lang, 0, nullptr, error);
        string from_signals = createSourceFromSignals("prog", list, lang, 0, nullptr, error);
        if (from_boxes.empty() || from_signals.empty()) std::fprintf(stderr, "%s: %s\n", lang, error.c_str());
        CHECK(!from_boxes.empty() && !from_signals.empty());
    }
    string source = createSourceFromSignals("prog", list, "cpp", 1, wide, error);
    CHECK(contains(source, "addHorizontalSlider(\"gain\"") && contains(source, "double fRec0"));

    CHECK(!DSPToBoxes("bad", "process = ;", 0, nullptr, &ins, &outs, error) && contains(error, "syntax error"));
    CHECK(boxesToSignals(boxSeq(boxWire(), boxAdd()), error).empty() && !error.empty());

#ifdef WITH_INTERPRETER
    // Both factories render y(n) = 0.25 x(n) + 0.5 y(n-1).
    interpreter_dsp_factory* factories[] = {createInterpreterDSPFactoryFromBoxes("box", process, 0, nullptr, error),
                                            createInterpreterDSPFactoryFromSignals("signal", list, 0, nullptr, error)};
    for (interpreter_dsp_factory* factory : factories) {
        if (!factory) std::fprintf(stderr, "%s\n", error.c_str());
        CHECK(factory);
        dsp* instance = factory->createDSPInstance();
        instance->init(48000);
        FAUSTFLOAT  input[4] = {1, 0, 0, 0}, output[4] = {0, 0, 0, 0};
        FAUSTFLOAT* inputs[] = {input};
        FAUSTFLOAT* outputs[] = {output};
        instance->compute(4, inputs, outputs);
        for (int n = 0; n < 4; n++) CHECK(std::fabs(output[n] - 0.25 * std::pow(0.5, n)) < 1e-6);
        delete instance;
        deleteInterpreterDSPFactory(factory);
    }
#endif
}

int main(int argc, char** argv)
{
    CHECK(argc == 2);
    createLibContext();
    boxes();
    signals();
    sources(argv[1]);
    destroyLibContext();
    std::printf("ok\n");
    return 0;
}
