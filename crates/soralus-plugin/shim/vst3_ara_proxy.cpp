/**
 * Self-contained VST3 + ARA 2.3 COM proxy for Soralus.
 *
 * Wraps the published `truce-vst3` 7.0.2 `IPluginFactory3` without modifying
 * `truce` itself:
 *   1. Exposes class index 0 ("Audio Module Class") delegated to `truce-vst3`,
 *      wrapped in a thin COM proxy so `QueryInterface` answers
 *      `ARA::IPlugInEntryPoint` and `ARA::IPlugInEntryPoint2`.
 *   2. Exposes class index 1 ("ARA Main Factory Class") implementing
 *      `ARA::IMainFactory::getFactory()` backed by `soralus-ara`.
 */

#include <atomic>
#include <cstdint>
#include <cstring>
#include <new>

#define I8(x) static_cast<int8_t>(x)

#if defined(_WIN32)
#define MAKE_IID(l1, l2, l3, l4) { \
    I8((l1) & 0xFF), I8(((l1) >> 8) & 0xFF), I8(((l1) >> 16) & 0xFF), I8(((l1) >> 24) & 0xFF), \
    I8(((l2) >> 16) & 0xFF), I8(((l2) >> 24) & 0xFF), I8((l2) & 0xFF), I8(((l2) >> 8) & 0xFF), \
    I8(((l3) >> 24) & 0xFF), I8(((l3) >> 16) & 0xFF), I8(((l3) >> 8) & 0xFF), I8((l3) & 0xFF), \
    I8(((l4) >> 24) & 0xFF), I8(((l4) >> 16) & 0xFF), I8(((l4) >> 8) & 0xFF), I8((l4) & 0xFF) \
}
static constexpr int32_t kNoInterface     = (int32_t)0x80004002L;
static constexpr int32_t kResultOk        = (int32_t)0x00000000L;
static constexpr int32_t kResultFalse     = (int32_t)0x00000001L;
static constexpr int32_t kInvalidArgument = (int32_t)0x80070057L;
#else
#define MAKE_IID(l1, l2, l3, l4) { \
    I8(((l1) >> 24) & 0xFF), I8(((l1) >> 16) & 0xFF), I8(((l1) >> 8) & 0xFF), I8((l1) & 0xFF), \
    I8(((l2) >> 24) & 0xFF), I8(((l2) >> 16) & 0xFF), I8(((l2) >> 8) & 0xFF), I8((l2) & 0xFF), \
    I8(((l3) >> 24) & 0xFF), I8(((l3) >> 16) & 0xFF), I8(((l3) >> 8) & 0xFF), I8((l3) & 0xFF), \
    I8(((l4) >> 24) & 0xFF), I8(((l4) >> 16) & 0xFF), I8(((l4) >> 8) & 0xFF), I8((l4) & 0xFF) \
}
static constexpr int32_t kNoInterface     = -1;
static constexpr int32_t kResultOk        = 0;
static constexpr int32_t kResultFalse     = 1;
static constexpr int32_t kInvalidArgument = 2;
#endif

typedef int32_t tresult;
typedef int32_t int32;
typedef uint32_t uint32;
typedef int16_t char16;
typedef char char8;
typedef int8_t TBool;
typedef int8_t TUID[16];
typedef const char* FIDString;

static const TUID FUnknown_iid        = MAKE_IID(0x00000000, 0x00000000, 0xC0000000, 0x00000046);
static const TUID IPluginBase_iid     = MAKE_IID(0x22888DDB, 0x156E45AE, 0x8358B348, 0x08190625);
static const TUID IComponent_iid      = MAKE_IID(0xE831FF31, 0xF2D54301, 0x928EBBEE, 0x25697802);
static const TUID IAudioProcessor_iid = MAKE_IID(0x42043F99, 0xB7DA453C, 0xA569E79D, 0x9AAEC33D);
static const TUID IEditController_iid = MAKE_IID(0xDCD7BBE3, 0x7742448D, 0xA874AACC, 0x979C759E);
static const TUID IPluginFactory_iid  = MAKE_IID(0x7A4D811C, 0x52114A1F, 0xAED9D2EE, 0x0B43BF9F);
static const TUID IPluginFactory2_iid = MAKE_IID(0x0007B650, 0xF24B4C0B, 0xA464EDB9, 0xF00B2ABB);
static const TUID IPluginFactory3_iid = MAKE_IID(0x4555A2AB, 0xC1234E57, 0x9B122910, 0x36878931);

// Celemony ARA 2.3 VST3 COM IIDs (verified against ARA SDK 2.3).
static const TUID ARA_IMainFactory_iid =
    MAKE_IID(0xDB2A1669, 0xFAFD42A5, 0xA82F864F, 0x7B6872EA);
static const TUID ARA_IPlugInEntryPoint_iid =
    MAKE_IID(0x12814E54, 0xA1CE4076, 0x82B96813, 0x16950BD6);
static const TUID ARA_IPlugInEntryPoint2_iid =
    MAKE_IID(0xCD9A5913, 0xC9EB46D7, 0x96CA53AD, 0xD1DB89F5);

static const char* kAraMainFactoryCategory = "ARA Main Factory Class";

static bool iid_equal(const TUID a, const TUID b) {
    return memcmp(a, b, 16) == 0;
}

static void copy_c8(char8* dst, const char* src, int maxLen) {
    int i = 0;
    for (; src[i] && i < maxLen - 1; ++i) dst[i] = src[i];
    dst[i] = 0;
}

// Rust ARA callbacks implemented in soralus-plugin
extern "C" {
    const void* soralus_ara_get_factory(void);
    const void* soralus_ara_bind_document_controller(
        void* document_controller_ref,
        uint32_t known_roles,
        uint32_t assigned_roles);
}

// --- Minimal VST3 struct mirrors ---

struct PFactoryInfo {
    char8 vendor[64];
    char8 url[256];
    char8 email[128];
    int32 flags;
};

struct PClassInfo {
    TUID cid;
    int32 cardinality;
    char8 category[32];
    char8 name[64];
};

struct PClassInfo2 {
    TUID cid;
    int32 cardinality;
    char8 category[32];
    char8 name[64];
    uint32 classFlags;
    char8 subCategories[128];
    char8 vendor[64];
    char8 version[64];
    char8 sdkVersion[64];
};

struct PClassInfoW {
    TUID cid;
    int32 cardinality;
    char8 category[32];
    char16 name[64];
    uint32 classFlags;
    char8 subCategories[128];
    char16 vendor[64];
    char16 version[64];
    char16 sdkVersion[64];
};

struct IPluginFactory3Vtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    tresult (*getFactoryInfo)(void*, PFactoryInfo*);
    int32   (*countClasses)(void*);
    tresult (*getClassInfo)(void*, int32, PClassInfo*);
    tresult (*createInstance)(void*, FIDString, FIDString, void**);
    tresult (*getClassInfo2)(void*, int32, PClassInfo2*);
    tresult (*getClassInfoUnicode)(void*, int32, PClassInfoW*);
    tresult (*setHostContext)(void*, void*);
};

struct IComponentVtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    tresult (*initialize)(void*, void*);
    tresult (*terminate)(void*);
    tresult (*getControllerClassId)(void*, TUID);
    tresult (*setIoMode)(void*, int32);
    int32   (*getBusCount)(void*, int32, int32);
    tresult (*getBusInfo)(void*, int32, int32, int32, void*);
    tresult (*getRoutingInfo)(void*, void*, void*);
    tresult (*activateBus)(void*, int32, int32, int32, TBool);
    tresult (*setActive)(void*, TBool);
    tresult (*setState)(void*, void*);
    tresult (*getState)(void*, void*);
};

struct IAudioProcessorVtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    tresult (*setBusArrangements)(void*, uint64_t*, int32, uint64_t*, int32);
    tresult (*getBusArrangement)(void*, int32, int32, uint64_t*);
    tresult (*canProcessSampleSize)(void*, int32);
    uint32  (*getLatencySamples)(void*);
    tresult (*setupProcessing)(void*, void*);
    tresult (*setProcessing)(void*, TBool);
    tresult (*process)(void*, void*);
    uint32  (*getTailSamples)(void*);
};

struct IEditControllerVtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    tresult (*initialize)(void*, void*);
    tresult (*terminate)(void*);
    tresult (*setComponentState)(void*, void*);
    tresult (*setState)(void*, void*);
    tresult (*getState)(void*, void*);
    int32   (*getParameterCount)(void*);
    tresult (*getParameterInfo)(void*, int32, void*);
    tresult (*getParamStringByValue)(void*, uint32, double, char16*);
    tresult (*getParamValueByString)(void*, uint32, char16*, double*);
    double  (*normalizedParamToPlain)(void*, uint32, double);
    double  (*plainParamToNormalized)(void*, uint32, double);
    double  (*getParamNormalized)(void*, uint32);
    tresult (*setParamNormalized)(void*, uint32, double);
    tresult (*setComponentHandler)(void*, void*);
    void*   (*createView)(void*, FIDString);
};

struct IAraMainFactoryVtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    const void* (*getFactory)(void*);
};

struct IAraPlugInEntryPointVtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    const void* (*getFactory)(void*);
    const void* (*bindToDocumentController)(void*, void*);
};

struct IAraPlugInEntryPoint2Vtbl {
    tresult (*queryInterface)(void*, const TUID, void**);
    uint32  (*addRef)(void*);
    uint32  (*release)(void*);
    const void* (*getFactory)(void*);
    const void* (*bindToDocumentControllerWithRoles)(void*, void*, uint32_t, uint32_t);
};

// Helper to invoke FUnknown::release on any COM pointer
static void com_release(void* obj) {
    if (!obj) return;
    auto** vtbl = *reinterpret_cast<void***>(obj);
    reinterpret_cast<uint32 (*)(void*)>(vtbl[2])(obj);
}

static tresult com_qi(void* obj, const TUID iid, void** out) {
    if (!obj) { *out = nullptr; return kNoInterface; }
    auto** vtbl = *reinterpret_cast<void***>(obj);
    return reinterpret_cast<tresult (*)(void*, const TUID, void**)>(vtbl[0])(obj, iid, out);
}

// ---------------------------------------------------------------------------
// ARA::IMainFactory COM object (Factory class index 1)
// ---------------------------------------------------------------------------

struct SoralusAraMainFactoryCOM {
    IAraMainFactoryVtbl* vtbl;
    std::atomic<int32> refCount{1};
};

static tresult amf_qi(void* self, const TUID iid, void** obj) {
    if (iid_equal(iid, FUnknown_iid) || iid_equal(iid, ARA_IMainFactory_iid)) {
        static_cast<SoralusAraMainFactoryCOM*>(self)->refCount++;
        *obj = self;
        return kResultOk;
    }
    *obj = nullptr;
    return kNoInterface;
}
static uint32 amf_addRef(void* self) {
    return ++(static_cast<SoralusAraMainFactoryCOM*>(self)->refCount);
}
static uint32 amf_release(void* self) {
    auto* f = static_cast<SoralusAraMainFactoryCOM*>(self);
    auto r = --f->refCount;
    if (r == 0) delete f;
    return r;
}
static const void* amf_getFactory(void*) {
    return soralus_ara_get_factory();
}

static IAraMainFactoryVtbl g_amf_vtbl = {
    amf_qi, amf_addRef, amf_release, amf_getFactory
};

// ---------------------------------------------------------------------------
// Delegating Component COM Proxy (IComponent + IAudioProcessor +
// IEditController + ARA::IPlugInEntryPoint + ARA::IPlugInEntryPoint2)
// ---------------------------------------------------------------------------

struct SoralusComponentProxy {
    IComponentVtbl*           vtbl_comp;
    IAudioProcessorVtbl*      vtbl_proc;
    IEditControllerVtbl*      vtbl_ctrl;
    IAraPlugInEntryPointVtbl* vtbl_ara1;
    IAraPlugInEntryPoint2Vtbl* vtbl_ara2;

    std::atomic<int32> refCount{1};
    void* inner_comp = nullptr;
    void* inner_proc = nullptr;
    void* inner_ctrl = nullptr;

    ~SoralusComponentProxy() {
        com_release(inner_ctrl);
        com_release(inner_proc);
        com_release(inner_comp);
    }
};

static SoralusComponentProxy* proxy_from_comp(void* s) { return reinterpret_cast<SoralusComponentProxy*>(s); }
static SoralusComponentProxy* proxy_from_proc(void* s) { return reinterpret_cast<SoralusComponentProxy*>(reinterpret_cast<char*>(s) - 1 * sizeof(void*)); }
static SoralusComponentProxy* proxy_from_ctrl(void* s) { return reinterpret_cast<SoralusComponentProxy*>(reinterpret_cast<char*>(s) - 2 * sizeof(void*)); }
static SoralusComponentProxy* proxy_from_ara1(void* s) { return reinterpret_cast<SoralusComponentProxy*>(reinterpret_cast<char*>(s) - 3 * sizeof(void*)); }
static SoralusComponentProxy* proxy_from_ara2(void* s) { return reinterpret_cast<SoralusComponentProxy*>(reinterpret_cast<char*>(s) - 4 * sizeof(void*)); }

static tresult proxy_qi_impl(SoralusComponentProxy* p, const TUID iid, void** obj) {
    if (iid_equal(iid, FUnknown_iid) || iid_equal(iid, IPluginBase_iid) || iid_equal(iid, IComponent_iid)) {
        p->refCount++;
        *obj = &p->vtbl_comp;
        return kResultOk;
    }
    if (iid_equal(iid, IAudioProcessor_iid) && p->inner_proc) {
        p->refCount++;
        *obj = &p->vtbl_proc;
        return kResultOk;
    }
    if (iid_equal(iid, IEditController_iid) && p->inner_ctrl) {
        p->refCount++;
        *obj = &p->vtbl_ctrl;
        return kResultOk;
    }
    if (iid_equal(iid, ARA_IPlugInEntryPoint_iid)) {
        p->refCount++;
        *obj = &p->vtbl_ara1;
        return kResultOk;
    }
    if (iid_equal(iid, ARA_IPlugInEntryPoint2_iid)) {
        p->refCount++;
        *obj = &p->vtbl_ara2;
        return kResultOk;
    }
    // Forward all secondary VST3 interfaces (IMidiMapping, IProcessContextRequirements,
    // IEditControllerHostEditing, IUnitInfo, INoteExpressionController, etc.) to truce-vst3.
    return com_qi(p->inner_comp, iid, obj);
}

static uint32 proxy_addRef_impl(SoralusComponentProxy* p) { return ++p->refCount; }
static uint32 proxy_release_impl(SoralusComponentProxy* p) {
    auto r = --p->refCount;
    if (r == 0) delete p;
    return r;
}

// --- IComponent forwarding ---
#define IC_VTBL(p) (*reinterpret_cast<IComponentVtbl**>((p)->inner_comp))
static tresult p_comp_qi(void* s, const TUID iid, void** obj) { return proxy_qi_impl(proxy_from_comp(s), iid, obj); }
static uint32  p_comp_ar(void* s) { return proxy_addRef_impl(proxy_from_comp(s)); }
static uint32  p_comp_rl(void* s) { return proxy_release_impl(proxy_from_comp(s)); }
static tresult p_comp_init(void* s, void* ctx) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->initialize(p->inner_comp, ctx); }
static tresult p_comp_term(void* s) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->terminate(p->inner_comp); }
static tresult p_comp_getCtrl(void* s, TUID id) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->getControllerClassId(p->inner_comp, id); }
static tresult p_comp_setIo(void* s, int32 m) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->setIoMode(p->inner_comp, m); }
static int32   p_comp_busCnt(void* s, int32 t, int32 d) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->getBusCount(p->inner_comp, t, d); }
static tresult p_comp_busInfo(void* s, int32 t, int32 d, int32 i, void* b) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->getBusInfo(p->inner_comp, t, d, i, b); }
static tresult p_comp_route(void* s, void* a, void* b) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->getRoutingInfo(p->inner_comp, a, b); }
static tresult p_comp_actBus(void* s, int32 t, int32 d, int32 i, TBool st) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->activateBus(p->inner_comp, t, d, i, st); }
static tresult p_comp_setAct(void* s, TBool st) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->setActive(p->inner_comp, st); }
static tresult p_comp_setSt(void* s, void* st) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->setState(p->inner_comp, st); }
static tresult p_comp_getSt(void* s, void* st) { auto* p = proxy_from_comp(s); return IC_VTBL(p)->getState(p->inner_comp, st); }

static IComponentVtbl g_proxy_comp_vtbl = {
    p_comp_qi, p_comp_ar, p_comp_rl, p_comp_init, p_comp_term, p_comp_getCtrl, p_comp_setIo,
    p_comp_busCnt, p_comp_busInfo, p_comp_route, p_comp_actBus, p_comp_setAct, p_comp_setSt, p_comp_getSt
};

// --- IAudioProcessor forwarding ---
#define AP_VTBL(p) (*reinterpret_cast<IAudioProcessorVtbl**>((p)->inner_proc))
static tresult p_proc_qi(void* s, const TUID iid, void** obj) { return proxy_qi_impl(proxy_from_proc(s), iid, obj); }
static uint32  p_proc_ar(void* s) { return proxy_addRef_impl(proxy_from_proc(s)); }
static uint32  p_proc_rl(void* s) { return proxy_release_impl(proxy_from_proc(s)); }
static tresult p_proc_setArr(void* s, uint64_t* i, int32 ni, uint64_t* o, int32 no) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->setBusArrangements(p->inner_proc, i, ni, o, no); }
static tresult p_proc_getArr(void* s, int32 d, int32 idx, uint64_t* a) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->getBusArrangement(p->inner_proc, d, idx, a); }
static tresult p_proc_canSz(void* s, int32 sz) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->canProcessSampleSize(p->inner_proc, sz); }
static uint32  p_proc_lat(void* s) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->getLatencySamples(p->inner_proc); }
static tresult p_proc_setup(void* s, void* sp) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->setupProcessing(p->inner_proc, sp); }
static tresult p_proc_setP(void* s, TBool st) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->setProcessing(p->inner_proc, st); }
static tresult p_proc_run(void* s, void* d) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->process(p->inner_proc, d); }
static uint32  p_proc_tail(void* s) { auto* p = proxy_from_proc(s); return AP_VTBL(p)->getTailSamples(p->inner_proc); }

static IAudioProcessorVtbl g_proxy_proc_vtbl = {
    p_proc_qi, p_proc_ar, p_proc_rl, p_proc_setArr, p_proc_getArr, p_proc_canSz,
    p_proc_lat, p_proc_setup, p_proc_setP, p_proc_run, p_proc_tail
};

// --- IEditController forwarding ---
#define EC_VTBL(p) (*reinterpret_cast<IEditControllerVtbl**>((p)->inner_ctrl))
static tresult p_ctrl_qi(void* s, const TUID iid, void** obj) { return proxy_qi_impl(proxy_from_ctrl(s), iid, obj); }
static uint32  p_ctrl_ar(void* s) { return proxy_addRef_impl(proxy_from_ctrl(s)); }
static uint32  p_ctrl_rl(void* s) { return proxy_release_impl(proxy_from_ctrl(s)); }
static tresult p_ctrl_init(void* s, void* c) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->initialize(p->inner_ctrl, c); }
static tresult p_ctrl_term(void* s) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->terminate(p->inner_ctrl); }
static tresult p_ctrl_setCS(void* s, void* st) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->setComponentState(p->inner_ctrl, st); }
static tresult p_ctrl_setSt(void* s, void* st) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->setState(p->inner_ctrl, st); }
static tresult p_ctrl_getSt(void* s, void* st) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getState(p->inner_ctrl, st); }
static int32   p_ctrl_pCnt(void* s) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getParameterCount(p->inner_ctrl); }
static tresult p_ctrl_pInfo(void* s, int32 i, void* info) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getParameterInfo(p->inner_ctrl, i, info); }
static tresult p_ctrl_pStr(void* s, uint32 id, double v, char16* o) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getParamStringByValue(p->inner_ctrl, id, v, o); }
static tresult p_ctrl_pVal(void* s, uint32 id, char16* str, double* v) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getParamValueByString(p->inner_ctrl, id, str, v); }
static double  p_ctrl_n2p(void* s, uint32 id, double n) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->normalizedParamToPlain(p->inner_ctrl, id, n); }
static double  p_ctrl_p2n(void* s, uint32 id, double v) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->plainParamToNormalized(p->inner_ctrl, id, v); }
static double  p_ctrl_getN(void* s, uint32 id) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->getParamNormalized(p->inner_ctrl, id); }
static tresult p_ctrl_setN(void* s, uint32 id, double v) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->setParamNormalized(p->inner_ctrl, id, v); }
static tresult p_ctrl_setH(void* s, void* h) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->setComponentHandler(p->inner_ctrl, h); }
static void*   p_ctrl_view(void* s, FIDString n) { auto* p = proxy_from_ctrl(s); return EC_VTBL(p)->createView(p->inner_ctrl, n); }

static IEditControllerVtbl g_proxy_ctrl_vtbl = {
    p_ctrl_qi, p_ctrl_ar, p_ctrl_rl, p_ctrl_init, p_ctrl_term, p_ctrl_setCS, p_ctrl_setSt,
    p_ctrl_getSt, p_ctrl_pCnt, p_ctrl_pInfo, p_ctrl_pStr, p_ctrl_pVal, p_ctrl_n2p, p_ctrl_p2n,
    p_ctrl_getN, p_ctrl_setN, p_ctrl_setH, p_ctrl_view
};

// --- ARA::IPlugInEntryPoint & ARA::IPlugInEntryPoint2 ---
static tresult p_ara1_qi(void* s, const TUID iid, void** obj) { return proxy_qi_impl(proxy_from_ara1(s), iid, obj); }
static uint32  p_ara1_ar(void* s) { return proxy_addRef_impl(proxy_from_ara1(s)); }
static uint32  p_ara1_rl(void* s) { return proxy_release_impl(proxy_from_ara1(s)); }
static const void* p_ara1_getF(void*) { return soralus_ara_get_factory(); }
static const void* p_ara1_bind(void*, void* docRef) {
    return soralus_ara_bind_document_controller(docRef, 0u, 0u);
}
static IAraPlugInEntryPointVtbl g_proxy_ara1_vtbl = {
    p_ara1_qi, p_ara1_ar, p_ara1_rl, p_ara1_getF, p_ara1_bind
};

static tresult p_ara2_qi(void* s, const TUID iid, void** obj) { return proxy_qi_impl(proxy_from_ara2(s), iid, obj); }
static uint32  p_ara2_ar(void* s) { return proxy_addRef_impl(proxy_from_ara2(s)); }
static uint32  p_ara2_rl(void* s) { return proxy_release_impl(proxy_from_ara2(s)); }
static const void* p_ara2_getF(void*) { return soralus_ara_get_factory(); }
static const void* p_ara2_bind(void*, void* docRef, uint32_t known, uint32_t assigned) {
    return soralus_ara_bind_document_controller(docRef, known, assigned);
}
static IAraPlugInEntryPoint2Vtbl g_proxy_ara2_vtbl = {
    p_ara2_qi, p_ara2_ar, p_ara2_rl, p_ara2_getF, p_ara2_bind
};

// ---------------------------------------------------------------------------
// IPluginFactory3 Wrapper (adds class index 1: "ARA Main Factory Class")
// ---------------------------------------------------------------------------

struct SoralusFactoryProxy {
    IPluginFactory3Vtbl* vtbl;
    std::atomic<int32> refCount{1};
    void* inner_factory = nullptr;
    TUID ara_cid{};
    bool has_ara_cid = false;
};

static SoralusFactoryProxy g_soralus_factory;

static void ensure_ara_cid(SoralusFactoryProxy* f) {
    if (f->has_ara_cid || !f->inner_factory) return;
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    PClassInfo ci{};
    if (iv->getClassInfo(f->inner_factory, 0, &ci) == kResultOk) {
        memcpy(f->ara_cid, ci.cid, 16);
        f->ara_cid[0] ^= 0x5A;
        f->ara_cid[15] ^= 0xA2;
        f->has_ara_cid = true;
    }
}

static tresult sf_qi(void* self, const TUID iid, void** obj) {
    if (iid_equal(iid, FUnknown_iid) || iid_equal(iid, IPluginFactory_iid) ||
        iid_equal(iid, IPluginFactory2_iid) || iid_equal(iid, IPluginFactory3_iid)) {
        static_cast<SoralusFactoryProxy*>(self)->refCount++;
        *obj = self;
        return kResultOk;
    }
    *obj = nullptr;
    return kNoInterface;
}
static uint32 sf_ar(void* self) { return ++(static_cast<SoralusFactoryProxy*>(self)->refCount); }
static uint32 sf_rl(void* self) { return --(static_cast<SoralusFactoryProxy*>(self)->refCount); }
static tresult sf_getInfo(void* self, PFactoryInfo* info) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    return iv->getFactoryInfo(f->inner_factory, info);
}
static int32 sf_countClasses(void* self) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    return iv->countClasses(f->inner_factory) + 1;
}
static tresult sf_getClassInfo(void* self, int32 index, PClassInfo* info) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    if (index == 0) return iv->getClassInfo(f->inner_factory, 0, info);
    if (index == 1 && info) {
        ensure_ara_cid(f);
        tresult r = iv->getClassInfo(f->inner_factory, 0, info);
        if (r != kResultOk) return r;
        memcpy(info->cid, f->ara_cid, 16);
        copy_c8(info->category, kAraMainFactoryCategory, 32);
        return kResultOk;
    }
    return kInvalidArgument;
}
static tresult sf_getClassInfo2(void* self, int32 index, PClassInfo2* info) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    if (index == 0) return iv->getClassInfo2(f->inner_factory, 0, info);
    if (index == 1 && info) {
        ensure_ara_cid(f);
        tresult r = iv->getClassInfo2(f->inner_factory, 0, info);
        if (r != kResultOk) return r;
        memcpy(info->cid, f->ara_cid, 16);
        copy_c8(info->category, kAraMainFactoryCategory, 32);
        info->subCategories[0] = 0;
        return kResultOk;
    }
    return kInvalidArgument;
}
static tresult sf_getClassInfoW(void* self, int32 index, PClassInfoW* info) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    if (index == 0) return iv->getClassInfoUnicode(f->inner_factory, 0, info);
    if (index == 1 && info) {
        ensure_ara_cid(f);
        tresult r = iv->getClassInfoUnicode(f->inner_factory, 0, info);
        if (r != kResultOk) return r;
        memcpy(info->cid, f->ara_cid, 16);
        copy_c8(info->category, kAraMainFactoryCategory, 32);
        info->subCategories[0] = 0;
        return kResultOk;
    }
    return kInvalidArgument;
}
static tresult sf_setHostCtx(void* self, void* ctx) {
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    return iv->setHostContext(f->inner_factory, ctx);
}
static tresult sf_createInstance(void* self, FIDString cid, FIDString iid, void** obj) {
    if (!cid || !iid || !obj) return kInvalidArgument;
    auto* f = static_cast<SoralusFactoryProxy*>(self);
    ensure_ara_cid(f);

    if (f->has_ara_cid && memcmp(cid, f->ara_cid, 16) == 0) {
        auto* mf = new (std::nothrow) SoralusAraMainFactoryCOM();
        if (!mf) return kResultFalse;
        mf->vtbl = &g_amf_vtbl;
        mf->refCount = 1;
        tresult r = amf_qi(mf, reinterpret_cast<const int8_t*>(iid), obj);
        amf_release(mf);
        return r;
    }

    auto* iv = *reinterpret_cast<IPluginFactory3Vtbl**>(f->inner_factory);
    void* inner_comp = nullptr;
    tresult r = iv->createInstance(
        f->inner_factory, cid, reinterpret_cast<FIDString>(IComponent_iid), &inner_comp);
    if (r != kResultOk || !inner_comp) return r;

    auto* proxy = new (std::nothrow) SoralusComponentProxy();
    if (!proxy) {
        com_release(inner_comp);
        return kResultFalse;
    }
    proxy->vtbl_comp = &g_proxy_comp_vtbl;
    proxy->vtbl_proc = &g_proxy_proc_vtbl;
    proxy->vtbl_ctrl = &g_proxy_ctrl_vtbl;
    proxy->vtbl_ara1 = &g_proxy_ara1_vtbl;
    proxy->vtbl_ara2 = &g_proxy_ara2_vtbl;
    proxy->inner_comp = inner_comp;
    com_qi(inner_comp, IAudioProcessor_iid, &proxy->inner_proc);
    com_qi(inner_comp, IEditController_iid, &proxy->inner_ctrl);

    tresult qr = proxy_qi_impl(proxy, reinterpret_cast<const int8_t*>(iid), obj);
    proxy_release_impl(proxy);
    return qr;
}

static IPluginFactory3Vtbl g_sf_vtbl = {
    sf_qi, sf_ar, sf_rl, sf_getInfo, sf_countClasses, sf_getClassInfo,
    sf_createInstance, sf_getClassInfo2, sf_getClassInfoW, sf_setHostCtx
};

extern "C" void* soralus_vst3_wrap_factory(void* inner_factory) {
    g_soralus_factory.vtbl = &g_sf_vtbl;
    g_soralus_factory.refCount = 1;
    g_soralus_factory.inner_factory = inner_factory;
    g_soralus_factory.has_ara_cid = false;
    return &g_soralus_factory;
}
