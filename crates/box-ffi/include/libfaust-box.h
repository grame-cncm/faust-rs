#ifndef LIBFAUST_BOX_H
#define LIBFAUST_BOX_H

/*
 * C++ convenience interface for the libfaust Box API.
 *
 * The reference Faust C++ header exposes named C++ functions over the same tree
 * API. This Rust-port header keeps that shape as thin inline wrappers over
 * `libfaust-box-c.h`, preserving the C ABI as the single implementation
 * boundary.
 */

#include "libfaust-box-c.h"

#ifdef __cplusplus
#include <cstring>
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
inline int tree2int(Box b) { return Ctree2int(b); }

/* The name of the definition a box was evaluated from (DSPToBoxes). */
inline bool getDefNameProperty(Box b, Box& id) { return CgetDefNameProperty(b, &id); }
/* The text of a label without its metadata. */
inline std::string extractName(Box full_label) { return libfaust_rs_detail::take_string(CextractName(full_label)); }

/* Core Box constructors: constants and block-diagram composition. */
inline Box boxInt(int n) { return CboxInt(n); }
inline Box boxReal(double n) { return CboxReal(n); }
inline Box boxWire() { return CboxWire(); }
inline Box boxCut() { return CboxCut(); }
inline Box boxSeq(Box x, Box y) { return CboxSeq(x, y); }
inline Box boxPar(Box x, Box y) { return CboxPar(x, y); }
inline Box boxPar3(Box x, Box y, Box z) { return CboxPar3(x, y, z); }
inline Box boxPar4(Box a, Box b, Box c, Box d) { return CboxPar4(a, b, c, d); }
inline Box boxPar5(Box a, Box b, Box c, Box d, Box e) { return CboxPar5(a, b, c, d, e); }
inline Box boxSplit(Box x, Box y) { return CboxSplit(x, y); }
inline Box boxMerge(Box x, Box y) { return CboxMerge(x, y); }
inline Box boxRec(Box x, Box y) { return CboxRec(x, y); }
inline Box boxFad(Box exp, Box seed) { return CboxFad(exp, seed); }
inline Box boxRad(Box exp, Box seed) { return CboxRad(exp, seed); }
inline Box boxRoute(Box n, Box m, Box r) { return CboxRoute(n, m, r); }

/*
 * Primitive Box constructors. As in the reference header, each primitive has
 * an unapplied form (`boxDelay()`) and an applied overload of the same name
 * (`boxDelay(b, d)`). The applied forms are also available under the C API
 * spelling, `boxDelayAux(b, d)`, which earlier faust-rs releases offered
 * instead of the overloads.
 */
inline Box boxDelay() { return CboxDelay(); }
inline Box boxDelayAux(Box b, Box d) { return CboxDelayAux(b, d); }
inline Box boxDelay(Box b, Box d) { return CboxDelayAux(b, d); }
inline Box boxIntCast() { return CboxIntCast(); }
inline Box boxIntCastAux(Box b) { return CboxIntCastAux(b); }
inline Box boxIntCast(Box b) { return CboxIntCastAux(b); }
inline Box boxFloatCast() { return CboxFloatCast(); }
inline Box boxFloatCastAux(Box b) { return CboxFloatCastAux(b); }
inline Box boxFloatCast(Box b) { return CboxFloatCastAux(b); }
inline Box boxReadOnlyTable() { return CboxReadOnlyTable(); }
inline Box boxReadOnlyTableAux(Box n, Box i, Box r) { return CboxReadOnlyTableAux(n, i, r); }
inline Box boxReadOnlyTable(Box n, Box i, Box r) { return CboxReadOnlyTableAux(n, i, r); }
inline Box boxWriteReadTable() { return CboxWriteReadTable(); }
inline Box boxWriteReadTableAux(Box n, Box i, Box widx, Box wsig, Box ridx) { return CboxWriteReadTableAux(n, i, widx, wsig, ridx); }
inline Box boxWriteReadTable(Box n, Box i, Box widx, Box wsig, Box ridx) { return CboxWriteReadTableAux(n, i, widx, wsig, ridx); }
inline Box boxWaveform(Box* wf) { return CboxWaveform(wf); }
inline Box boxWaveform(const tvec& wf) { tvec values(wf); values.push_back(nullptr); return CboxWaveform(values.data()); }
inline Box boxSoundfile(const std::string& label, Box chan) { return CboxSoundfile(label.c_str(), chan); }
inline Box boxSoundfile(const std::string& label, Box chan, Box part, Box ridx) { return boxSeq(boxPar(part, ridx), CboxSoundfile(label.c_str(), chan)); }
inline Box boxSelect2() { return CboxSelect2(); }
inline Box boxSelect2Aux(Box s, Box b1, Box b2) { return CboxSelect2Aux(s, b1, b2); }
inline Box boxSelect2(Box s, Box b1, Box b2) { return CboxSelect2Aux(s, b1, b2); }
inline Box boxSelect3() { return CboxSelect3(); }
inline Box boxSelect3Aux(Box s, Box b1, Box b2, Box b3) { return CboxSelect3Aux(s, b1, b2, b3); }
inline Box boxSelect3(Box s, Box b1, Box b2, Box b3) { return CboxSelect3Aux(s, b1, b2, b3); }
inline Box boxFFun(enum SType r, const char** n, enum SType* a, const char* i, const char* l) { return CboxFFun(r, n, a, i, l); }
inline Box boxFFun(SType rtype, nvec names, svec atypes, const std::string& incfile, const std::string& libfile) {
    return CboxFFunN(rtype, libfaust_rs_detail::c_names(names).data(), atypes.data(), int(atypes.size()),
                     incfile.c_str(), libfile.c_str());
}
inline Box boxFConst(SType type, const std::string& name, const std::string& incfile) { return CboxFConst(type, name.c_str(), incfile.c_str()); }
inline Box boxFVar(SType type, const std::string& name, const std::string& incfile) { return CboxFVar(type, name.c_str(), incfile.c_str()); }
inline Box boxBinOp(enum SOperator op) { return CboxBinOp(op); }
inline Box boxBinOpAux(enum SOperator op, Box b1, Box b2) { return CboxBinOpAux(op, b1, b2); }
inline Box boxBinOp(enum SOperator op, Box b1, Box b2) { return CboxBinOpAux(op, b1, b2); }

/*
 * Unary and binary math wrappers generated from the C API names: the
 * unapplied form, the applied overload of the same name (the reference
 * spelling), and the applied form under its C spelling (`boxAddAux`).
 */
#define FAUST_BOX_WRAP_0(name) inline Box name() { return C##name(); }
#define FAUST_BOX_WRAP_1(name)                                    \
    inline Box name##Aux(Box x) { return C##name##Aux(x); }       \
    inline Box name(Box x) { return C##name##Aux(x); }
#define FAUST_BOX_WRAP_2(name)                                    \
    inline Box name##Aux(Box x, Box y) { return C##name##Aux(x, y); } \
    inline Box name(Box x, Box y) { return C##name##Aux(x, y); }

FAUST_BOX_WRAP_0(boxAdd) FAUST_BOX_WRAP_2(boxAdd)
FAUST_BOX_WRAP_0(boxSub) FAUST_BOX_WRAP_2(boxSub)
FAUST_BOX_WRAP_0(boxMul) FAUST_BOX_WRAP_2(boxMul)
FAUST_BOX_WRAP_0(boxDiv) FAUST_BOX_WRAP_2(boxDiv)
FAUST_BOX_WRAP_0(boxRem) FAUST_BOX_WRAP_2(boxRem)
FAUST_BOX_WRAP_0(boxLeftShift) FAUST_BOX_WRAP_2(boxLeftShift)
FAUST_BOX_WRAP_0(boxLRightShift) FAUST_BOX_WRAP_2(boxLRightShift)
FAUST_BOX_WRAP_0(boxARightShift) FAUST_BOX_WRAP_2(boxARightShift)
FAUST_BOX_WRAP_0(boxGT) FAUST_BOX_WRAP_2(boxGT)
FAUST_BOX_WRAP_0(boxLT) FAUST_BOX_WRAP_2(boxLT)
FAUST_BOX_WRAP_0(boxGE) FAUST_BOX_WRAP_2(boxGE)
FAUST_BOX_WRAP_0(boxLE) FAUST_BOX_WRAP_2(boxLE)
FAUST_BOX_WRAP_0(boxEQ) FAUST_BOX_WRAP_2(boxEQ)
FAUST_BOX_WRAP_0(boxNE) FAUST_BOX_WRAP_2(boxNE)
FAUST_BOX_WRAP_0(boxAND) FAUST_BOX_WRAP_2(boxAND)
FAUST_BOX_WRAP_0(boxOR) FAUST_BOX_WRAP_2(boxOR)
FAUST_BOX_WRAP_0(boxXOR) FAUST_BOX_WRAP_2(boxXOR)
FAUST_BOX_WRAP_0(boxAbs) FAUST_BOX_WRAP_1(boxAbs)
FAUST_BOX_WRAP_0(boxAcos) FAUST_BOX_WRAP_1(boxAcos)
FAUST_BOX_WRAP_0(boxTan) FAUST_BOX_WRAP_1(boxTan)
FAUST_BOX_WRAP_0(boxSqrt) FAUST_BOX_WRAP_1(boxSqrt)
FAUST_BOX_WRAP_0(boxSin) FAUST_BOX_WRAP_1(boxSin)
FAUST_BOX_WRAP_0(boxRint) FAUST_BOX_WRAP_1(boxRint)
FAUST_BOX_WRAP_0(boxRound) FAUST_BOX_WRAP_1(boxRound)
FAUST_BOX_WRAP_0(boxLog) FAUST_BOX_WRAP_1(boxLog)
FAUST_BOX_WRAP_0(boxLog10) FAUST_BOX_WRAP_1(boxLog10)
FAUST_BOX_WRAP_0(boxFloor) FAUST_BOX_WRAP_1(boxFloor)
FAUST_BOX_WRAP_0(boxExp) FAUST_BOX_WRAP_1(boxExp)
FAUST_BOX_WRAP_0(boxExp10) FAUST_BOX_WRAP_1(boxExp10)
FAUST_BOX_WRAP_0(boxCos) FAUST_BOX_WRAP_1(boxCos)
FAUST_BOX_WRAP_0(boxCeil) FAUST_BOX_WRAP_1(boxCeil)
FAUST_BOX_WRAP_0(boxAtan) FAUST_BOX_WRAP_1(boxAtan)
FAUST_BOX_WRAP_0(boxAsin) FAUST_BOX_WRAP_1(boxAsin)
FAUST_BOX_WRAP_0(boxRemainder) FAUST_BOX_WRAP_2(boxRemainder)
FAUST_BOX_WRAP_0(boxPow) FAUST_BOX_WRAP_2(boxPow)
FAUST_BOX_WRAP_0(boxMin) FAUST_BOX_WRAP_2(boxMin)
FAUST_BOX_WRAP_0(boxMax) FAUST_BOX_WRAP_2(boxMax)
FAUST_BOX_WRAP_0(boxFmod) FAUST_BOX_WRAP_2(boxFmod)
FAUST_BOX_WRAP_0(boxAtan2) FAUST_BOX_WRAP_2(boxAtan2)

#undef FAUST_BOX_WRAP_0
#undef FAUST_BOX_WRAP_1
#undef FAUST_BOX_WRAP_2

/* UI, grouping, and attachment wrappers. */
inline Box boxButton(const std::string& label) { return CboxButton(label.c_str()); }
inline Box boxCheckbox(const std::string& label) { return CboxCheckbox(label.c_str()); }
inline Box boxVSlider(const std::string& l, Box i, Box mn, Box mx, Box st) { return CboxVSlider(l.c_str(), i, mn, mx, st); }
inline Box boxHSlider(const std::string& l, Box i, Box mn, Box mx, Box st) { return CboxHSlider(l.c_str(), i, mn, mx, st); }
inline Box boxNumEntry(const std::string& l, Box i, Box mn, Box mx, Box st) { return CboxNumEntry(l.c_str(), i, mn, mx, st); }
inline Box boxVBargraph(const std::string& l, Box mn, Box mx) { return CboxVBargraph(l.c_str(), mn, mx); }
inline Box boxVBargraphAux(const std::string& l, Box mn, Box mx, Box x) { return CboxVBargraphAux(l.c_str(), mn, mx, x); }
inline Box boxVBargraph(const std::string& l, Box mn, Box mx, Box x) { return CboxVBargraphAux(l.c_str(), mn, mx, x); }
inline Box boxHBargraph(const std::string& l, Box mn, Box mx) { return CboxHBargraph(l.c_str(), mn, mx); }
inline Box boxHBargraphAux(const std::string& l, Box mn, Box mx, Box x) { return CboxHBargraphAux(l.c_str(), mn, mx, x); }
inline Box boxHBargraph(const std::string& l, Box mn, Box mx, Box x) { return CboxHBargraphAux(l.c_str(), mn, mx, x); }
inline Box boxVGroup(const std::string& l, Box g) { return CboxVGroup(l.c_str(), g); }
inline Box boxHGroup(const std::string& l, Box g) { return CboxHGroup(l.c_str(), g); }
inline Box boxTGroup(const std::string& l, Box g) { return CboxTGroup(l.c_str(), g); }
inline Box boxAttach() { return CboxAttach(); }
inline Box boxAttachAux(Box b1, Box b2) { return CboxAttachAux(b1, b2); }
inline Box boxAttach(Box b1, Box b2) { return CboxAttachAux(b1, b2); }

/* The box of the primitive that a signal constructor builds: boxPrim2(sigAdd) is boxAdd(). */
inline Box boxPrim2(prim2 foo) { return CboxPrim2(foo); }

/*
 * Structural Box matchers. The output references receive context-owned handles;
 * the forms without them only test the kind of the box.
 */
inline bool isBoxAbstr(Box b) { return CisBoxAbstr(b, nullptr, nullptr); }
inline bool isBoxAbstr(Box b, Box& x, Box& y) { return CisBoxAbstr(b, &x, &y); }
inline bool isBoxAccess(Box b, Box& exp, Box& id) { return CisBoxAccess(b, &exp, &id); }
inline bool isBoxAppl(Box b) { return CisBoxAppl(b, nullptr, nullptr); }
inline bool isBoxAppl(Box b, Box& x, Box& y) { return CisBoxAppl(b, &x, &y); }
inline bool isBoxButton(Box b) { return CisBoxButton(b, nullptr); }
inline bool isBoxButton(Box b, Box& lbl) { return CisBoxButton(b, &lbl); }
inline bool isBoxCase(Box b) { return CisBoxCase(b, nullptr); }
inline bool isBoxCase(Box b, Box& rules) { return CisBoxCase(b, &rules); }
inline bool isBoxCheckbox(Box b) { return CisBoxCheckbox(b, nullptr); }
inline bool isBoxCheckbox(Box b, Box& lbl) { return CisBoxCheckbox(b, &lbl); }
inline bool isBoxComponent(Box b, Box& filename) { return CisBoxComponent(b, &filename); }
inline bool isBoxCut(Box b) { return CisBoxCut(b); }
inline bool isBoxEnvironment(Box b) { return CisBoxEnvironment(b); }
inline bool isBoxError(Box b) { return CisBoxError(b); }
inline bool isBoxFConst(Box b) { return CisBoxFConst(b, nullptr, nullptr, nullptr); }
inline bool isBoxFConst(Box b, Box& type, Box& name, Box& file) { return CisBoxFConst(b, &type, &name, &file); }
inline bool isBoxFFun(Box b) { return CisBoxFFun(b, nullptr); }
inline bool isBoxFFun(Box b, Box& ff) { return CisBoxFFun(b, &ff); }
inline bool isBoxFVar(Box b) { return CisBoxFVar(b, nullptr, nullptr, nullptr); }
inline bool isBoxFVar(Box b, Box& type, Box& name, Box& file) { return CisBoxFVar(b, &type, &name, &file); }
inline bool isBoxHBargraph(Box b) { return CisBoxHBargraph(b, nullptr, nullptr, nullptr); }
inline bool isBoxHBargraph(Box b, Box& lbl, Box& min, Box& max) { return CisBoxHBargraph(b, &lbl, &min, &max); }
inline bool isBoxHGroup(Box b) { return CisBoxHGroup(b, nullptr, nullptr); }
inline bool isBoxHGroup(Box b, Box& lbl, Box& x) { return CisBoxHGroup(b, &lbl, &x); }
inline bool isBoxHSlider(Box b) { return CisBoxHSlider(b, nullptr, nullptr, nullptr, nullptr, nullptr); }
inline bool isBoxHSlider(Box b, Box& lbl, Box& cur, Box& min, Box& max, Box& step) { return CisBoxHSlider(b, &lbl, &cur, &min, &max, &step); }
inline bool isBoxIdent(Box b) { return CisBoxIdent(b, nullptr); }
inline bool isBoxIdent(Box b, const char** str) { return CisBoxIdent(b, str); }
inline bool isBoxInputs(Box b, Box& x) { return CisBoxInputs(b, &x); }
inline bool isBoxInt(Box b) { return CisBoxInt(b, nullptr); }
inline bool isBoxInt(Box b, int* i) { return CisBoxInt(b, i); }
inline bool isBoxIPar(Box b, Box& x, Box& y, Box& z) { return CisBoxIPar(b, &x, &y, &z); }
inline bool isBoxIProd(Box b, Box& x, Box& y, Box& z) { return CisBoxIProd(b, &x, &y, &z); }
inline bool isBoxISeq(Box b, Box& x, Box& y, Box& z) { return CisBoxISeq(b, &x, &y, &z); }
inline bool isBoxISum(Box b, Box& x, Box& y, Box& z) { return CisBoxISum(b, &x, &y, &z); }
inline bool isBoxLibrary(Box b, Box& filename) { return CisBoxLibrary(b, &filename); }
inline bool isBoxMerge(Box b, Box& x, Box& y) { return CisBoxMerge(b, &x, &y); }
inline bool isBoxMetadata(Box b, Box& exp, Box& mdlist) { return CisBoxMetadata(b, &exp, &mdlist); }
inline bool isBoxNumEntry(Box b) { return CisBoxNumEntry(b, nullptr, nullptr, nullptr, nullptr, nullptr); }
inline bool isBoxNumEntry(Box b, Box& lbl, Box& cur, Box& min, Box& max, Box& step) { return CisBoxNumEntry(b, &lbl, &cur, &min, &max, &step); }
inline bool isBoxOutputs(Box b, Box& x) { return CisBoxOutputs(b, &x); }
inline bool isBoxPar(Box b, Box& x, Box& y) { return CisBoxPar(b, &x, &y); }
inline bool isBoxReal(Box b) { return CisBoxReal(b, nullptr); }
inline bool isBoxReal(Box b, double* r) { return CisBoxReal(b, r); }
inline bool isBoxRec(Box b, Box& x, Box& y) { return CisBoxRec(b, &x, &y); }
inline bool isBoxRoute(Box b, Box& n, Box& m, Box& r) { return CisBoxRoute(b, &n, &m, &r); }
inline bool isBoxSeq(Box b, Box& x, Box& y) { return CisBoxSeq(b, &x, &y); }
inline bool isBoxSlot(Box b) { return CisBoxSlot(b, nullptr); }
inline bool isBoxSlot(Box b, int* id) { return CisBoxSlot(b, id); }
inline bool isBoxSoundfile(Box b) { return CisBoxSoundfile(b, nullptr, nullptr); }
inline bool isBoxSoundfile(Box b, Box& label, Box& chan) { return CisBoxSoundfile(b, &label, &chan); }
inline bool isBoxSplit(Box b, Box& x, Box& y) { return CisBoxSplit(b, &x, &y); }
inline bool isBoxSymbolic(Box b) { return CisBoxSymbolic(b, nullptr, nullptr); }
inline bool isBoxSymbolic(Box b, Box& slot, Box& body) { return CisBoxSymbolic(b, &slot, &body); }
inline bool isBoxTGroup(Box b) { return CisBoxTGroup(b, nullptr, nullptr); }
inline bool isBoxTGroup(Box b, Box& lbl, Box& x) { return CisBoxTGroup(b, &lbl, &x); }
inline bool isBoxVBargraph(Box b) { return CisBoxVBargraph(b, nullptr, nullptr, nullptr); }
inline bool isBoxVBargraph(Box b, Box& lbl, Box& min, Box& max) { return CisBoxVBargraph(b, &lbl, &min, &max); }
inline bool isBoxVGroup(Box b) { return CisBoxVGroup(b, nullptr, nullptr); }
inline bool isBoxVGroup(Box b, Box& lbl, Box& x) { return CisBoxVGroup(b, &lbl, &x); }
inline bool isBoxVSlider(Box b) { return CisBoxVSlider(b, nullptr, nullptr, nullptr, nullptr, nullptr); }
inline bool isBoxVSlider(Box b, Box& lbl, Box& cur, Box& min, Box& max, Box& step) { return CisBoxVSlider(b, &lbl, &cur, &min, &max, &step); }
inline bool isBoxWaveform(Box b) { return CisBoxWaveform(b); }
inline bool isBoxWire(Box b) { return CisBoxWire(b); }
inline bool isBoxWithLocalDef(Box b, Box& body, Box& ldef) { return CisBoxWithLocalDef(b, &body, &ldef); }

/* Primitive boxes, with the signal constructor each applies (see prim2name). */
inline bool isBoxPrim0(Box b) { return CisBoxPrim0(b); }
inline bool isBoxPrim0(Box b, prim0* p) { return CisBoxPrim0Fun(b, p); }
inline bool isBoxPrim1(Box b) { return CisBoxPrim1(b); }
inline bool isBoxPrim1(Box b, prim1* p) { return CisBoxPrim1Fun(b, p); }
inline bool isBoxPrim2(Box b) { return CisBoxPrim2(b); }
inline bool isBoxPrim2(Box b, prim2* p) { return CisBoxPrim2Fun(b, p); }
inline bool isBoxPrim3(Box b) { return CisBoxPrim3(b); }
inline bool isBoxPrim3(Box b, prim3* p) { return CisBoxPrim3Fun(b, p); }
inline bool isBoxPrim4(Box b) { return CisBoxPrim4(b); }
inline bool isBoxPrim4(Box b, prim4* p) { return CisBoxPrim4Fun(b, p); }
inline bool isBoxPrim5(Box b) { return CisBoxPrim5(b); }
inline bool isBoxPrim5(Box b, prim5* p) { return CisBoxPrim5Fun(b, p); }

/*
 * Front-end and lowering wrappers. `error_msg` receives the whole text of a
 * failure, with the compiler's diagnostics when it has some, and is empty after
 * a success. A failure returns a null box, an empty vector or an empty string.
 */
inline Box DSPToBoxes(const std::string& name_app, const std::string& dsp_content, int argc,
                      const char* argv[], int* inputs, int* outputs, std::string& error_msg)
{
    char buffer[4096] = {0};
    Box  box = CDSPToBoxes(name_app.c_str(), dsp_content.c_str(), argc, argv, inputs, outputs, buffer);
    error_msg = box ? std::string() : libfaust_rs_detail::error_text(buffer, getCCompleteBoxError());
    return box;
}
inline bool getBoxType(Box box, int* inputs, int* outputs) { return CgetBoxType(box, inputs, outputs); }
inline tvec boxesToSignals(Box box, std::string& error_msg)
{
    char    buffer[4096] = {0};
    Signal* signals = CboxesToSignals(box, buffer);
    error_msg = signals ? std::string() : libfaust_rs_detail::error_text(buffer, getCCompleteBoxError());
    return libfaust_rs_detail::take_trees(signals);
}
inline tvec boxesToSignals2(Box box, std::string& error_msg)
{
    char    buffer[4096] = {0};
    Signal* signals = CboxesToSignals2(box, buffer);
    error_msg = signals ? std::string() : libfaust_rs_detail::error_text(buffer, getCCompleteBoxError());
    return libfaust_rs_detail::take_trees(signals);
}
inline std::string createSourceFromBoxes(const std::string& name_app, Box box, const std::string& lang,
                                         int argc, const char* argv[], std::string& error_msg)
{
    char  buffer[4096] = {0};
    char* source = CcreateSourceFromBoxes(name_app.c_str(), box, lang.c_str(), argc, argv, buffer);
    error_msg = source ? std::string() : libfaust_rs_detail::error_text(buffer, getCCompleteBoxError());
    return libfaust_rs_detail::take_string(source);
}

#endif

#endif
