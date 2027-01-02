#ifndef LIBFAUST_SIGNAL_H
#define LIBFAUST_SIGNAL_H

/*
 * C++ convenience interface for the libfaust Signal API.
 *
 * The reference Faust C++ header exposes named C++ functions over the same tree
 * API. This Rust-port header keeps that shape as thin inline wrappers over
 * `libfaust-signal-c.h`, preserving the C ABI as the single implementation
 * boundary.
 */

#include "libfaust-signal-c.h"

#ifdef __cplusplus
#include <cstdint>
#include <cstring>
#include <limits>
#include <ostream>
#include <string>
#include <vector>

/*
 * Types and helpers of both C++ headers, libfaust-box.h and libfaust-signal.h:
 * the same text in each, which the tests of signal-ffi compare.
 */
#ifndef LIBFAUST_COMMON_CPP_WRAPPERS_H
#define LIBFAUST_COMMON_CPP_WRAPPERS_H

typedef CTree* Tree;
typedef std::vector<CTree*> tvec;
typedef std::vector<SType> svec;
typedef std::vector<std::string> nvec;

/* Signal constructors by number of arguments: what a primitive box applies. */
typedef Tree (*prim0)();
typedef Tree (*prim1)(Tree x);
typedef Tree (*prim2)(Tree x, Tree y);
typedef Tree (*prim3)(Tree x, Tree y, Tree z);
typedef Tree (*prim4)(Tree w, Tree x, Tree y, Tree z);
typedef Tree (*prim5)(Tree v, Tree w, Tree x, Tree y, Tree z);

/* Base class of the factories the reference returns from some generators. */
struct dsp_factory_base {
    virtual ~dsp_factory_base() {}
    virtual void write(std::ostream* /*out*/, bool /*binary*/ = false, bool /*compact*/ = false) {}
};

namespace libfaust_rs_detail {

/* The handles of a null-terminated array allocated by the library, then freed. */
inline tvec take_trees(CTree** trees)
{
    tvec result;
    for (CTree** tree = trees; tree && *tree; tree++) result.push_back(*tree);
    freeCMemory(trees);
    return result;
}

/* A string allocated by the library, then freed. */
inline std::string take_string(char* text)
{
    std::string result(text ? text : "");
    freeCMemory(text);
    return result;
}

/* The null-terminated array of names that the C functions read. */
inline std::vector<const char*> c_names(const nvec& names)
{
    std::vector<const char*> result;
    for (const std::string& name : names) result.push_back(name.c_str());
    result.push_back(nullptr);
    return result;
}

/*
 * The text of a failure: what its buffer received, whole. `complete` is the
 * last error of the thread, which a success does not reset, so it is taken only
 * when it extends the buffer of this failure.
 */
inline std::string error_text(const char* buffer, const char* complete)
{
    const size_t length = std::strlen(buffer);
    std::string  text =
        (complete && length > 0 && std::strncmp(complete, buffer, length) == 0) ? complete : buffer;
    while (!text.empty() && text.back() == '\n') text.pop_back();
    return text;
}

}  // namespace libfaust_rs_detail

inline bool isNil(Tree t) { return CisNil(t); }
inline const char* tree2str(Tree t) { return Ctree2str(t); }
inline void* getUserData(Tree t) { return CgetUserData(t); }

/* The name and the arity of the foreign function that isBoxFFun and isSigFFun give. */
inline const char* ffname(Signal s) { return Cffname(s); }
inline int ffarity(Signal s) { return Cffarity(s); }

/*
 * The name of the primitive that a signal constructor builds: "+" for sigAdd.
 * isBoxPrim2 and the like give the constructor of the C API, CsigAdd: compare
 * names, or with that one, since the C++ sigAdd is a function of its own.
 */
inline const char* prim0name(prim0 foo) { return Cprim0name(foo); }
inline const char* prim1name(prim1 foo) { return Cprim1name(foo); }
inline const char* prim2name(prim2 foo) { return Cprim2name(foo); }
inline const char* prim3name(prim3 foo) { return Cprim3name(foo); }
inline const char* prim4name(prim4 foo) { return Cprim4name(foo); }
inline const char* prim5name(prim5 foo) { return Cprim5name(foo); }

inline std::string printBox(Box box, bool shared = true, int max_size = 4096)
{
    return libfaust_rs_detail::take_string(CprintBox(box, shared, max_size));
}
inline std::string printSignal(Signal sig, bool shared = true, int max_size = 4096)
{
    return libfaust_rs_detail::take_string(CprintSignal(sig, shared, max_size));
}

#endif

/* The interval of a signal, for getSigInterval and setSigInterval. */
struct Interval {
    double fLo  = std::numeric_limits<double>::lowest();
    double fHi  = (std::numeric_limits<double>::max)();
    int    fLSB = -24;

    Interval(double lo, double hi, int lsb) : fLo(lo), fHi(hi), fLSB(lsb) {}
    /* To set the LSB only: the default bounds keep those of the signal. */
    Interval(int lsb) : fLSB(lsb) {}
};

inline std::ostream& operator<<(std::ostream& dst, const Interval& it)
{
    return dst << "Interval [" << it.fLo << ", " << it.fHi << ", " << it.fLSB << "]";
}

/*
 * Types. A signal that simplifyToNormalForm did not return is typed on demand;
 * one that cannot be typed has the default interval and the nature kSReal. The
 * code generation of this port does not read an interval that was set.
 */
inline Interval getSigInterval(Signal s)
{
    Interval it(-24);
    CgetSigInterval(s, &it.fLo, &it.fHi, &it.fLSB);
    return it;
}
inline void setSigInterval(Signal s, const Interval& inter) { CsetSigInterval(s, inter.fLo, inter.fHi, inter.fLSB); }
inline SType getSigNature(Signal s) { return CgetSigNature(s); }

/* The extended function (pow, sin...) of a signal for which getUserData is not null. */
inline unsigned int xtendedArity(Signal s) { return (unsigned int)CxtendedArity(s); }
inline const char* xtendedName(Signal s) { return CxtendedName(s); }

/* The branches of a signal tree (see CsigBranches). */
inline tvec sigBranches(Signal s) { return libfaust_rs_detail::take_trees(CsigBranches(s)); }

/* Core Signal constructors: constants, inputs, delays, casts, and tables. */
inline Signal sigInt(int n) { return CsigInt(n); }
inline Signal sigInt64(int64_t n) { return CsigInt64(n); }
inline Signal sigReal(double n) { return CsigReal(n); }
inline Signal sigInput(int idx) { return CsigInput(idx); }
inline Signal sigDelay(Signal s, Signal del) { return CsigDelay(s, del); }
inline Signal sigDelay1(Signal s) { return CsigDelay1(s); }
inline Signal sigIntCast(Signal s) { return CsigIntCast(s); }
inline Signal sigFloatCast(Signal s) { return CsigFloatCast(s); }
inline Signal sigReadOnlyTable(Signal n, Signal init, Signal ridx) { return CsigReadOnlyTable(n, init, ridx); }
inline Signal sigWriteReadTable(Signal n, Signal init, Signal widx, Signal wsig, Signal ridx) { return CsigWriteReadTable(n, init, widx, wsig, ridx); }
inline Signal sigWaveform(Signal* wf) { return CsigWaveform(wf); }
inline Signal sigWaveform(const tvec& wf) { tvec values(wf); values.push_back(nullptr); return CsigWaveform(values.data()); }

/* Soundfile selectors and buffer accessors. */
inline Signal sigSoundfile(const std::string& label) { return CsigSoundfile(label.c_str()); }
inline Signal sigSoundfileLength(Signal sf, Signal part) { return CsigSoundfileLength(sf, part); }
inline Signal sigSoundfileRate(Signal sf, Signal part) { return CsigSoundfileRate(sf, part); }
inline Signal sigSoundfileBuffer(Signal sf, Signal chan, Signal part, Signal ridx) { return CsigSoundfileBuffer(sf, chan, part, ridx); }
inline Signal sigSelect2(Signal selector, Signal s1, Signal s2) { return CsigSelect2(selector, s1, s2); }
inline Signal sigSelect3(Signal selector, Signal s1, Signal s2, Signal s3) { return CsigSelect3(selector, s1, s2, s3); }
inline Signal sigFFun(enum SType rtype, const char** names, enum SType* atypes, const char* incfile, const char* libfile, Signal* largs) { return CsigFFun(rtype, names, atypes, incfile, libfile, largs); }
inline Signal sigFFun(SType rtype, nvec names, svec atypes, const std::string& incfile, const std::string& libfile, tvec largs) {
    largs.push_back(nullptr);
    return CsigFFunN(rtype, libfaust_rs_detail::c_names(names).data(), atypes.data(), int(atypes.size()),
                     incfile.c_str(), libfile.c_str(), largs.data());
}
inline Signal sigFConst(SType type, const std::string& name, const std::string& incfile) { return CsigFConst(type, name.c_str(), incfile.c_str()); }
inline Signal sigFVar(SType type, const std::string& name, const std::string& incfile) { return CsigFVar(type, name.c_str(), incfile.c_str()); }
inline Signal sigBinOp(enum SOperator op, Signal x, Signal y) { return CsigBinOp(op, x, y); }

/* Unary and binary math wrappers generated from the C API names. */
#define FAUST_SIGNAL_WRAP_1(name) inline Signal name(Signal x) { return C##name(x); }
#define FAUST_SIGNAL_WRAP_2(name) inline Signal name(Signal x, Signal y) { return C##name(x, y); }

FAUST_SIGNAL_WRAP_2(sigAdd)
FAUST_SIGNAL_WRAP_2(sigSub)
FAUST_SIGNAL_WRAP_2(sigMul)
FAUST_SIGNAL_WRAP_2(sigDiv)
FAUST_SIGNAL_WRAP_2(sigRem)
FAUST_SIGNAL_WRAP_2(sigLeftShift)
FAUST_SIGNAL_WRAP_2(sigLRightShift)
FAUST_SIGNAL_WRAP_2(sigARightShift)
FAUST_SIGNAL_WRAP_2(sigGT)
FAUST_SIGNAL_WRAP_2(sigLT)
FAUST_SIGNAL_WRAP_2(sigGE)
FAUST_SIGNAL_WRAP_2(sigLE)
FAUST_SIGNAL_WRAP_2(sigEQ)
FAUST_SIGNAL_WRAP_2(sigNE)
FAUST_SIGNAL_WRAP_2(sigAND)
FAUST_SIGNAL_WRAP_2(sigOR)
FAUST_SIGNAL_WRAP_2(sigXOR)
FAUST_SIGNAL_WRAP_1(sigAbs)
FAUST_SIGNAL_WRAP_1(sigAcos)
FAUST_SIGNAL_WRAP_1(sigTan)
FAUST_SIGNAL_WRAP_1(sigSqrt)
FAUST_SIGNAL_WRAP_1(sigSin)
FAUST_SIGNAL_WRAP_1(sigRint)
FAUST_SIGNAL_WRAP_1(sigLog)
FAUST_SIGNAL_WRAP_1(sigLog10)
FAUST_SIGNAL_WRAP_1(sigFloor)
FAUST_SIGNAL_WRAP_1(sigExp)
FAUST_SIGNAL_WRAP_1(sigExp10)
FAUST_SIGNAL_WRAP_1(sigCos)
FAUST_SIGNAL_WRAP_1(sigCeil)
FAUST_SIGNAL_WRAP_1(sigAtan)
FAUST_SIGNAL_WRAP_1(sigAsin)
FAUST_SIGNAL_WRAP_2(sigRemainder)
FAUST_SIGNAL_WRAP_2(sigPow)
FAUST_SIGNAL_WRAP_2(sigMin)
FAUST_SIGNAL_WRAP_2(sigMax)
FAUST_SIGNAL_WRAP_2(sigFmod)
FAUST_SIGNAL_WRAP_2(sigAtan2)
FAUST_SIGNAL_WRAP_2(sigAttach)

#undef FAUST_SIGNAL_WRAP_1
#undef FAUST_SIGNAL_WRAP_2

/* Recursion, UI, and attachment wrappers. */
inline Signal sigSelf() { return CsigSelf(); }
inline Signal sigSelfN(int id) { return CsigSelfN(id); }
inline Signal sigRecursion(Signal s) { return CsigRecursion(s); }
inline Signal* sigRecursionN(Signal* rf) { return CsigRecursionN(rf); }
inline tvec sigRecursionN(const tvec& rf) { tvec bodies(rf); bodies.push_back(nullptr); return libfaust_rs_detail::take_trees(CsigRecursionN(bodies.data())); }
inline Signal sigButton(const std::string& label) { return CsigButton(label.c_str()); }
inline Signal sigCheckbox(const std::string& label) { return CsigCheckbox(label.c_str()); }
inline Signal sigVSlider(const std::string& label, Signal init, Signal min, Signal max, Signal step) { return CsigVSlider(label.c_str(), init, min, max, step); }
inline Signal sigHSlider(const std::string& label, Signal init, Signal min, Signal max, Signal step) { return CsigHSlider(label.c_str(), init, min, max, step); }
inline Signal sigNumEntry(const std::string& label, Signal init, Signal min, Signal max, Signal step) { return CsigNumEntry(label.c_str(), init, min, max, step); }
inline Signal sigVBargraph(const std::string& label, Signal min, Signal max, Signal s) { return CsigVBargraph(label.c_str(), min, max, s); }
inline Signal sigHBargraph(const std::string& label, Signal min, Signal max, Signal s) { return CsigHBargraph(label.c_str(), min, max, s); }

/*
 * Structural Signal matchers. Output references receive context-owned handles.
 * A scalar goes to a pointer, as in the reference, or to a reference.
 */
inline bool isSigInt(Signal s, int* i) { return CisSigInt(s, i); }
inline bool isSigInt(Signal s, int& i) { return CisSigInt(s, &i); }
inline bool isSigInt64(Signal s, int64_t* i) { return CisSigInt64(s, i); }
inline bool isSigInt64(Signal s, int64_t& i) { return CisSigInt64(s, &i); }
inline bool isSigReal(Signal s, double* r) { return CisSigReal(s, r); }
inline bool isSigReal(Signal s, double& r) { return CisSigReal(s, &r); }
inline bool isSigInput(Signal s, int* i) { return CisSigInput(s, i); }
inline bool isSigInput(Signal s, int& i) { return CisSigInput(s, &i); }
inline bool isSigOutput(Signal s, int* i, Signal& t0) { return CisSigOutput(s, i, &t0); }
inline bool isSigOutput(Signal s, int& i, Signal& t0) { return CisSigOutput(s, &i, &t0); }
inline bool isSigBinOp(Signal s, int* op, Signal& x, Signal& y) { return CisSigBinOp(s, op, &x, &y); }
inline bool isSigBinOp(Signal s, int& op, Signal& x, Signal& y) { return CisSigBinOp(s, &op, &x, &y); }
inline bool isProj(Signal s, int* i, Signal& rgroup) { return CisProj(s, i, &rgroup); }
inline bool isProj(Signal s, int& i, Signal& rgroup) { return CisProj(s, &i, &rgroup); }
inline bool isRec(Signal s, Signal& var, Signal& body) { return CisRec(s, &var, &body); }
inline bool isSigDelay1(Signal s, Signal& t0) { return CisSigDelay1(s, &t0); }
inline bool isSigDelay(Signal s, Signal& t0, Signal& t1) { return CisSigDelay(s, &t0, &t1); }
inline bool isSigPrefix(Signal s, Signal& t0, Signal& t1) { return CisSigPrefix(s, &t0, &t1); }
inline bool isSigRDTbl(Signal s, Signal& t, Signal& i) { return CisSigRDTbl(s, &t, &i); }
inline bool isSigWRTbl(Signal s, Signal& id, Signal& t, Signal& i, Signal& w) { return CisSigWRTbl(s, &id, &t, &i, &w); }
inline bool isSigGen(Signal s, Signal& x) { return CisSigGen(s, &x); }
inline bool isSigDocConstantTbl(Signal s, Signal& n, Signal& sig) { return CisSigDocConstantTbl(s, &n, &sig); }
inline bool isSigDocWriteTbl(Signal s, Signal& n, Signal& sig, Signal& widx, Signal& wsig) { return CisSigDocWriteTbl(s, &n, &sig, &widx, &wsig); }
inline bool isSigDocAccessTbl(Signal s, Signal& tbl, Signal& ridx) { return CisSigDocAccessTbl(s, &tbl, &ridx); }
inline bool isSigSelect2(Signal s, Signal& selector, Signal& s1, Signal& s2) { return CisSigSelect2(s, &selector, &s1, &s2); }
inline bool isSigAssertBounds(Signal s, Signal& s1, Signal& s2, Signal& s3) { return CisSigAssertBounds(s, &s1, &s2, &s3); }
inline bool isSigHighest(Signal s, Signal& x) { return CisSigHighest(s, &x); }
inline bool isSigLowest(Signal s, Signal& x) { return CisSigLowest(s, &x); }
inline bool isSigFFun(Signal s, Signal& ff, Signal& largs) { return CisSigFFun(s, &ff, &largs); }
inline bool isSigFConst(Signal s, Signal& type, Signal& name, Signal& file) { return CisSigFConst(s, &type, &name, &file); }
inline bool isSigFVar(Signal s, Signal& type, Signal& name, Signal& file) { return CisSigFVar(s, &type, &name, &file); }
inline bool isSigIntCast(Signal s, Signal& x) { return CisSigIntCast(s, &x); }
inline bool isSigFloatCast(Signal s, Signal& x) { return CisSigFloatCast(s, &x); }
inline bool isSigButton(Signal s, Signal& lbl) { return CisSigButton(s, &lbl); }
inline bool isSigCheckbox(Signal s, Signal& lbl) { return CisSigCheckbox(s, &lbl); }
inline bool isSigHSlider(Signal s, Signal& lbl, Signal& init, Signal& min, Signal& max, Signal& step) { return CisSigHSlider(s, &lbl, &init, &min, &max, &step); }
inline bool isSigVSlider(Signal s, Signal& lbl, Signal& init, Signal& min, Signal& max, Signal& step) { return CisSigVSlider(s, &lbl, &init, &min, &max, &step); }
inline bool isSigNumEntry(Signal s, Signal& lbl, Signal& init, Signal& min, Signal& max, Signal& step) { return CisSigNumEntry(s, &lbl, &init, &min, &max, &step); }
inline bool isSigHBargraph(Signal s, Signal& lbl, Signal& min, Signal& max, Signal& x) { return CisSigHBargraph(s, &lbl, &min, &max, &x); }
inline bool isSigVBargraph(Signal s, Signal& lbl, Signal& min, Signal& max, Signal& x) { return CisSigVBargraph(s, &lbl, &min, &max, &x); }
inline bool isSigAttach(Signal s, Signal& s0, Signal& s1) { return CisSigAttach(s, &s0, &s1); }
inline bool isSigEnable(Signal s, Signal& s0, Signal& s1) { return CisSigEnable(s, &s0, &s1); }
inline bool isSigControl(Signal s, Signal& s0, Signal& s1) { return CisSigControl(s, &s0, &s1); }
inline bool isSigSoundfile(Signal s, Signal& label) { return CisSigSoundfile(s, &label); }
inline bool isSigSoundfileLength(Signal s, Signal& sf, Signal& part) { return CisSigSoundfileLength(s, &sf, &part); }
inline bool isSigSoundfileRate(Signal s, Signal& sf, Signal& part) { return CisSigSoundfileRate(s, &sf, &part); }
inline bool isSigSoundfileBuffer(Signal s, Signal& sf, Signal& chan, Signal& part, Signal& ridx) { return CisSigSoundfileBuffer(s, &sf, &chan, &part, &ridx); }
inline bool isSigWaveform(Signal s) { return CisSigWaveform(s); }

/* Normal form. */
inline Signal simplifyToNormalForm(Signal s) { return CsimplifyToNormalForm(s); }
inline Signal* simplifyToNormalForm2(Signal* siglist) { return CsimplifyToNormalForm2(siglist); }
inline tvec simplifyToNormalForm2(tvec siglist)
{
    siglist.push_back(nullptr);
    return libfaust_rs_detail::take_trees(CsimplifyToNormalForm2(siglist.data()));
}

/*
 * Source generation. The second form is the one of the reference: `error_msg`
 * receives the whole text of a failure, which returns an empty string, and is
 * empty after a success.
 */
inline char* createSourceFromSignals(const char* name_app, Signal* osigs, const char* lang,
                                     int argc, const char* argv[], char* error_msg)
{
    return CcreateSourceFromSignals(name_app, osigs, lang, argc, argv, error_msg);
}
inline std::string createSourceFromSignals(const std::string& name_app, tvec osigs, const std::string& lang,
                                           int argc, const char* argv[], std::string& error_msg)
{
    char buffer[4096] = {0};
    osigs.push_back(nullptr);
    char* source = CcreateSourceFromSignals(name_app.c_str(), osigs.data(), lang.c_str(), argc, argv, buffer);
    error_msg = source ? std::string() : libfaust_rs_detail::error_text(buffer, getCCompleteSignalError());
    return libfaust_rs_detail::take_string(source);
}

#endif

#endif
