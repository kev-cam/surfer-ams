// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
// libsvcd-vlt-preload.so: Super-VCD recording for a stock Verilator model
// binary, without rebuilding it.
//
//   LD_PRELOAD=libsvcd-vlt-preload.so ./Vmodel +trace ...
//
// Verilator links its VCD runtime into the model, and calls inside an
// executable are bound locally, so LD_PRELOAD alone cannot replace them.
// At load time this library finds the runtime's functions in the
// executable's symbol table and patches their entries (ldx x86-64 entry
// patching, ldx_hook_x86.c) to the replacements below, which record into a
// store exactly as the drop-in runtime (verilator/include) does: same
// dialect, same exporter, `svcd export-vcd x.svcd` gives the stock VCD.
//
// Patched: VerilatedVcd::open, openNextImp, closePrev, closeErr, flush,
// declare; VerilatedTrace<VerilatedVcd>::dump (preChangeDump,
// emitTimeChange, runCallbacks, getTraceBuffer and commitTraceBuffer are
// inlined into it, so dump is re-implemented whole); the nine
// VerilatedTraceBuffer<VerilatedVcdBuffer>::full* per-change functions.
// A VerilatedVcd that is not recording goes through the originals.
//
// The library is built against the same Verilator version's headers as the
// model (it reads and writes the runtime's objects directly; compiled with
// -fno-access-control).  At start-up it checks the version string and every
// symbol, and leaves the model alone if anything is missing or different.
// Up to 16 stores open at once; more VerilatedVcd objects write plain VCD.
//
// Environment: as the drop-in (SVCD, SVCD_DIR, SVCD_VCD, SVCD_SEGMENT,
// SVCD_ZSTD, SVCD_SAVERS, SVCD_DEFER, SVCD_WORKERS, SVCD_WORKER_CPUS,
// SVCD_BLOCK, SVCD_RING_MB, SVCD_STREAM, SVCD_COPY_THREADS, SVCD_STATS,
// SVCD_INDEX, ...), plus
//   SVCD_PRELOAD_VERBOSE=1  report what was patched
//   SVCD_PRELOAD_FORCE=1    patch even if the Verilator version differs

// Standard headers first: Verilator's are compiled without access control
#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cinttypes>
#include <condition_variable>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <list>
#include <mutex>
#include <set>
#include <string>
#include <vector>

#include <dlfcn.h>
#include <elf.h>
#include <fcntl.h>
#include <link.h>
#include <malloc.h>
#include <sched.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#if defined(__SSE2__)
#include <emmintrin.h>
#endif

#include "verilated.h"
#include "verilated_threads.h"
#include "verilated_vcd_c.h"

extern "C" {
#include "ldx_hook_x86.h"
#include "svcd.h"
#include "svcd_ring.h"
#include "svcd_vlt.h"
}

using Vcd = VerilatedVcd;
using Base = VerilatedTrace<VerilatedVcd, VerilatedVcdBuffer>;
using Buf = VerilatedTraceBuffer<VerilatedVcdBuffer>;
using CbRec = Base::CallbackRecord;
using PWData = Base::ParallelWorkerData;

//=============================================================================
// Messages

static bool g_verbose = false;

static void svlog(const char* fmt, ...) __attribute__((format(printf, 1, 2)));
static void svlog(const char* fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    std::fflush(stdout);
    std::vfprintf(stderr, fmt, ap);
    va_end(ap);
}

//=============================================================================
// Originals (trampolines) and other runtime functions found by symbol

namespace orig {
void (*open)(Vcd*, const char*);
void (*openNextImp)(Vcd*, bool);
void (*closePrev)(Vcd*);
void (*closeErr)(Vcd*);
void (*flush)(Vcd*);
void (*declare)(Vcd*, uint32_t, const char*, const char*, bool, int, bool, int, int);
void (*dump)(Base*, uint64_t);
void (*fullBit)(Buf*, uint32_t*, CData);
void (*fullEvent)(Buf*, uint32_t*, const VlEventBase*);
void (*fullEventTriggered)(Buf*, uint32_t*);
void (*fullCData)(Buf*, uint32_t*, CData, int);
void (*fullSData)(Buf*, uint32_t*, SData, int);
void (*fullIData)(Buf*, uint32_t*, IData, int);
void (*fullQData)(Buf*, uint32_t*, QData, int);
void (*fullWData)(Buf*, uint32_t*, WDataInP, int);
void (*fullDouble)(Buf*, uint32_t*, double);
}  // namespace orig

namespace rt {
void (*bufCtor)(Buf*, Vcd&);  // VerilatedTraceBuffer(VerilatedVcd&)
void (*bufDelete)(Buf*);  // deleting destructor
void (*flushBase)(Base*);
void (*quiesce)();
VerilatedVirtualBase* (*threadPoolp)(VerilatedContext*);
void (*pwWait)(PWData*);
void (*parallelWorkerTask)(void*, bool);
const char* (*productVersion)();
void (*vcdCtor)(Vcd*, VerilatedVcdFile*);  // VerilatedVcd(VerilatedVcdFile*)
void (*vcdDtor)(Vcd*);
}  // namespace rt

// Does the model's VerilatedVcd have the layout of the headers this library
// was built with?  (Not if, say, the model was built with _GLIBCXX_DEBUG,
// whose containers differ in size.)  A forked child constructs one with the
// model's own constructor in a canary-filled buffer and checks the fields it
// sets where the headers put them, and that it wrote nothing past
// sizeof(VerilatedVcd).  In a child, a foreign layout can do no harm and
// nothing needs destroying (LeakSanitizer models would report it).
static bool layoutProbe() {
    const size_t size = sizeof(Vcd), room = size + 4096;
    unsigned char* const mem = static_cast<unsigned char*>(std::aligned_alloc(64, (room + 63) & ~size_t{63}));
    if (!mem) return false;
    std::memset(mem, 0xA5, room);
    VerilatedVcdFile* const dummy = reinterpret_cast<VerilatedVcdFile*>(mem + room - 64);
    Vcd* const v = reinterpret_cast<Vcd*>(mem);
    rt::vcdCtor(v, dummy);
    bool ok = v->m_filep == dummy && !v->m_fileNewed && !v->m_isOpen && v->m_wrChunkSize == 8 * 1024
              && v->m_wrBufp && v->m_writep == v->m_wrBufp
              && v->m_wrFlushp == v->m_wrBufp + v->m_wrChunkSize * 6 && v->m_wrTimeBeginp == nullptr
              && v->m_rolloverSize == 0 && v->m_filename.empty() && v->m_suffixes.empty()
              && v->m_prefixStack.size() == 1 && v->m_sigs_oldvalp == nullptr && !v->m_didSomeDump
              && v->m_fullDump && v->m_constDump && v->m_models.empty() && v->m_contextp == nullptr
              && v->nextCode() == 0;
    for (size_t i = size; ok && i < room - 64; ++i) ok = mem[i] == 0xA5;
    return ok;
}

static bool layoutMatches() {
    std::fflush(nullptr);
    const pid_t pid = fork();
    if (pid == 0) _exit(layoutProbe() ? 0 : 1);
    if (pid < 0) return false;
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

//=============================================================================
// Recording state: what the drop-in keeps in VerilatedVcd's m_sv* members

struct SvCb {
    Base::dumpCb_t fn;
    void* userp;
    uint32_t fidx;
};

struct Defer;

struct Rec {
    Vcd* vcd = nullptr;
    svcd_writer* sv = nullptr;
    char* writep = nullptr;  // Store log write pointer (serial tracing)
    char* growp = nullptr;
    size_t maxRec = 0;
    size_t segBytes = 0;
    bool full = false;
    bool any = false;
    uint64_t tFirst = 0, tLast = 0;
    std::string dir;
    std::vector<uint32_t> bits;
    std::vector<std::pair<char*, size_t>> freeBuffers;
    bool deferWanted = false;
    Defer* defer = nullptr;
    std::vector<std::pair<uint32_t, uint64_t>> preMarks;
    bool worker = false;
    char* privBufp = nullptr;
    size_t privCap = 0;

    bool parallel() const { return vcd->parallel() && !worker; }
    char* growLog(char* wp, size_t need);
    void reserve(size_t size) {
        if (VL_UNLIKELY(writep + size > growp)) writep = growLog(writep, size);
    }
    void mark(uint32_t id);
    void mark(uint32_t id, const void* payloadp, size_t size);
    void seal();
    void finish();
};

// The recording VerilatedVcd objects.  Lookups (every value change) scan
// the slots below g_nrecs without a lock; open and close take g_recsMutex.
static constexpr int MAX_RECS = 16;
static std::atomic<Rec*> g_recs[MAX_RECS];
static std::atomic<int> g_nrecs{0};
static std::mutex g_recsMutex;
static thread_local Vcd* g_opening = nullptr;  // open() in progress: collect declared widths
static thread_local std::vector<uint32_t> g_openBits;
static bool g_forceSeen = false;  // The model has force/release state

static inline Rec* recOf(const Vcd* vcdp) {
    const int n = g_nrecs.load(std::memory_order_acquire);
    for (int i = 0; i < n; ++i) {
        Rec* const r = g_recs[i].load(std::memory_order_acquire);
        if (r && r->vcd == vcdp) return r;
    }
    return nullptr;
}

static bool addRec(Rec* r) {
    const std::lock_guard<std::mutex> lock{g_recsMutex};
    for (int i = 0; i < MAX_RECS; ++i) {
        if (g_recs[i].load()) continue;
        g_recs[i].store(r, std::memory_order_release);
        if (i >= g_nrecs.load()) g_nrecs.store(i + 1, std::memory_order_release);
        return true;
    }
    return false;
}

static void removeRec(Rec* r) {
    const std::lock_guard<std::mutex> lock{g_recsMutex};
    for (int i = 0; i < MAX_RECS; ++i)
        if (g_recs[i].load() == r) g_recs[i].store(nullptr, std::memory_order_release);
}

//=============================================================================
// Store log

char* Rec::growLog(char* wp, size_t need) {
    if (worker) {
        const size_t used = wp - privBufp;
        const size_t cap = std::max(privCap * 2, used + need + 2 * maxRec);
        char* const newp = static_cast<char*>(std::realloc(privBufp, cap));
        if (!newp) std::abort();
        privBufp = newp;
        privCap = cap;
        growp = newp + cap - maxRec;
        return newp + used;
    }
    char* const np = svcd_writer_grow(sv, wp, need + maxRec);
    growp = svcd_writer_log_limit(sv) - maxRec;
    return np;
}

void Rec::mark(uint32_t id) {
    reserve(4);
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_MARK, id);
    std::memcpy(writep, &tag, 4);
    writep += 4;
}

void Rec::mark(uint32_t id, const void* payloadp, size_t size) {
    reserve(4 + size);
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_MARK, id);
    std::memcpy(writep, &tag, 4);
    std::memcpy(writep + 4, payloadp, size);
    writep += 4 + size;
}

void Rec::seal() {
    if (writep == svcd_writer_log_begin(sv)) return;
    svcd_writer_seal(sv, writep, tFirst, tLast, vcd->m_sigs_oldvalp,
                     vcd->m_sigs_oldvalp ? vcd->nextCode() * sizeof(uint32_t) : 0);
    writep = svcd_writer_log_begin(sv);
    growp = svcd_writer_log_limit(sv) - maxRec;
    any = false;
}

//=============================================================================
// Per-change functions: the record replaces the VCD text

static void bufGrow(Rec* r, Buf* b) {
    if (r->parallel()) {
        const size_t used = b->m_writep - b->m_bufp;
        b->m_size *= 2;
        char* const np = new char[b->m_size];
        std::memcpy(np, b->m_bufp, used);
        delete[] b->m_bufp;
        b->m_bufp = np;
        b->m_writep = np + used;
        b->m_growp = np + b->m_size - r->maxRec;
    } else {
        b->m_writep = r->growLog(b->m_writep, r->maxRec);
        b->m_growp = r->growp;
    }
}

// A raw record ends at wp
static VL_ATTR_ALWINLINE void bufFinish(Rec* r, Buf* b, char* wp) {
    b->m_writep = wp;
    if (VL_UNLIKELY(wp >= b->m_growp)) bufGrow(r, b);
}

template <typename T>
static VL_ATTR_ALWINLINE void emitRaw(Rec* r, Buf* b, uint32_t kind, uint32_t code, const T& v) {
    char* const wp = b->m_writep;
    const uint32_t tag = SVCD_VLT_TAG(kind, code);
    std::memcpy(wp, &tag, 4);
    std::memcpy(wp + 4, &v, sizeof(T));
    bufFinish(r, b, wp + 4 + sizeof(T));
}


static inline bool enabled(const Buf* b, uint32_t code) {
    return !b->m_sigs_enabledp || VL_BITISSET_W(b->m_sigs_enabledp, code);
}

static void h_fullBit(Buf* b, uint32_t* oldp, CData newval) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullBit(b, oldp, newval);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    *oldp = newval;
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_BIT, code, newval);
}

static void h_fullEvent(Buf* b, uint32_t* oldp, const VlEventBase* newvalp) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullEvent(b, oldp, newvalp);
    if (!newvalp->isTriggered()) return;
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    char* const wp = b->m_writep;
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_EV, code);
    std::memcpy(wp, &tag, 4);
    bufFinish(r, b, wp + 4);
}

static void h_fullEventTriggered(Buf* b, uint32_t* oldp) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullEventTriggered(b, oldp);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    char* const wp = b->m_writep;
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_EV, code);
    std::memcpy(wp, &tag, 4);
    bufFinish(r, b, wp + 4);
}

static void h_fullCData(Buf* b, uint32_t* oldp, CData newval, int bits) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullCData(b, oldp, newval, bits);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    *oldp = newval;
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_C, code, newval);
}

static void h_fullSData(Buf* b, uint32_t* oldp, SData newval, int bits) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullSData(b, oldp, newval, bits);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    *oldp = newval;
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_S, code, newval);
}

static void h_fullIData(Buf* b, uint32_t* oldp, IData newval, int bits) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullIData(b, oldp, newval, bits);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    *oldp = newval;
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_I, code, newval);
}

static void h_fullQData(Buf* b, uint32_t* oldp, QData newval, int bits) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullQData(b, oldp, newval, bits);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    std::memcpy(oldp, &newval, sizeof(newval));
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_Q, code, newval);
}

static void h_fullWData(Buf* b, uint32_t* oldp, WDataInP newval, int bits) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullWData(b, oldp, newval, bits);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    const int words = VL_WORDS_I(bits);
    for (int i = 0; i < words; ++i) oldp[i] = newval[i];
    if (VL_UNLIKELY(!enabled(b, code))) return;
    char* const wp = b->m_writep;
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_W, code);
    const size_t size = words * sizeof(EData);
    std::memcpy(wp, &tag, 4);
    std::memcpy(wp + 4, newval.datap(), size);
    bufFinish(r, b, wp + 4 + size);
}

static void h_fullDouble(Buf* b, uint32_t* oldp, double newval) {
    Rec* const r = recOf(&b->m_owner);
    if (VL_UNLIKELY(!r)) return orig::fullDouble(b, oldp, newval);
    const uint32_t code = oldp - b->m_sigs_oldvalp;
    std::memcpy(oldp, &newval, sizeof(newval));
    if (VL_UNLIKELY(!enabled(b, code))) return;
    emitRaw(r, b, SVCD_VLT_K_D, code, newval);
}

//=============================================================================
// Trace buffers (getTraceBuffer / commitTraceBuffer of the drop-in)

static Buf* getBuf(Rec* r) {
    Buf* const b = static_cast<Buf*>(::operator new(sizeof(Buf)));
    rt::bufCtor(b, *r->vcd);
    if (!r->parallel()) {
        b->m_writep = r->writep;
        b->m_growp = r->growp;
        return b;
    }
    r->mark(SVCD_VLT_M_GET);
    if (r->freeBuffers.empty()) {
        const size_t startingSize
            = vlstd::roundUpToMultipleOf<4096>(std::max<size_t>(65536, 8 * r->maxRec));
        r->freeBuffers.emplace_back(new char[startingSize], startingSize);
    }
    const auto pair = r->freeBuffers.back();
    r->freeBuffers.pop_back();
    b->m_writep = b->m_bufp = pair.first;
    b->m_size = pair.second;
    b->m_growp = pair.first + pair.second - r->maxRec;
    return b;
}

static void commitBuf(Rec* r, Buf* b) {
    if (r->parallel()) {
        const size_t used = b->m_writep - b->m_bufp;
        r->reserve(used + 8);
        std::memcpy(r->writep, b->m_bufp, used);
        r->writep += used;
        r->mark(SVCD_VLT_M_COMMIT);
        r->freeBuffers.emplace_back(b->m_bufp, b->m_size);
        b->m_bufp = nullptr;  // The runtime's destructor must not free it
    } else {
        r->writep = b->m_writep;
    }
    rt::bufDelete(b);
}

static void runCallbacks(Rec* r, const std::vector<CbRec>& cbVec) {
    Vcd* const v = r->vcd;
    if (r->parallel()) {
        VlThreadPool* const poolp = static_cast<VlThreadPool*>(rt::threadPoolp(v->m_contextp));
        std::list<PWData> workerData;
        const unsigned threads = poolp->numThreads() + 1;
        std::vector<PWData*> mainData;
        for (const CbRec& cbr : cbVec) {
            Buf* const bufp = getBuf(r);
            workerData.emplace_back(cbr.m_dumpCb, cbr.m_userp, bufp);
            PWData* const itemp = &workerData.back();
            if (const unsigned rem = cbr.m_fidx % threads) {
                poolp->workerp(rem - 1)->addTask(rt::parallelWorkerTask, itemp);
            } else {
                mainData.push_back(itemp);
            }
        }
        for (PWData* const itemp : mainData) rt::parallelWorkerTask(itemp, false);
        for (PWData& item : workerData) {
            rt::pwWait(&item);
            commitBuf(r, item.m_bufp);
        }
        return;
    }
    for (const CbRec& cbr : cbVec) {
        Buf* const bufp = getBuf(r);
        cbr.m_dumpCb(cbr.m_userp, bufp);
        commitBuf(r, bufp);
    }
}

//=============================================================================
// Deferred tracing (as the drop-in's; see its comments)

enum : uint32_t {
    DEFER_DUMP = 1,
    DEFER_CLOSE = 4,
    DEFER_FLUSH = 1 << 8,
    DEFER_OPENNEXT = 2 << 8
};
static constexpr int DEFER_MAX_MARKS = 6;

struct Defer {
    svcd_ring* ringp = nullptr;
    char* symsp = nullptr;
    size_t symsBytes = 0;
    std::vector<size_t> relocs;
    std::vector<SvCb> chg, full, cnst;
    std::vector<pid_t> workers;
    uint64_t entry = 0;
    unsigned nworkers = 0;
    uint64_t block = 0;
    bool streaming = true;
    VlThreadPool* poolp = nullptr;
    unsigned copiers = 1;
    bool stats = false;
    uint64_t waitNs = 0, copyNs = 0, dumps = 0;
};

static uint64_t nowNs() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<uint64_t>(ts.tv_sec) * 1000000000ULL + ts.tv_nsec;
}

static size_t envSize(const char* namep, size_t dflt) {
    const char* const envp = std::getenv(namep);
    if (!envp || !*envp) return dflt;
    const long long v = std::atoll(envp);
    return v > 0 ? static_cast<size_t>(v) : dflt;
}

static void pinFromEnv() {
    const char* envp = std::getenv("SVCD_WORKER_CPUS");
    if (!envp || !*envp) return;
    cpu_set_t set;
    CPU_ZERO(&set);
    while (*envp) {
        char* endp;
        const long a = std::strtol(envp, &endp, 10);
        long b = a;
        if (*endp == '-') b = std::strtol(endp + 1, &endp, 10);
        for (long c = a; c <= b && c < CPU_SETSIZE; ++c) CPU_SET(c, &set);
        if (endp == envp) break;
        envp = *endp == ',' ? endp + 1 : endp;
    }
    sched_setaffinity(0, sizeof(set), &set);
}

static void copySnapshot(void* dstp, const void* srcp, size_t bytes, bool streaming) {
#if defined(__SSE2__)
    if (streaming && !((reinterpret_cast<uintptr_t>(dstp) | reinterpret_cast<uintptr_t>(srcp)) & 15)) {
        __m128i* dp = static_cast<__m128i*>(dstp);
        const __m128i* sp = static_cast<const __m128i*>(srcp);
        size_t n = bytes / 16;
        for (; n >= 4; n -= 4, dp += 4, sp += 4) {
            const __m128i a = _mm_load_si128(sp), b = _mm_load_si128(sp + 1);
            const __m128i c = _mm_load_si128(sp + 2), d = _mm_load_si128(sp + 3);
            _mm_stream_si128(dp, a);
            _mm_stream_si128(dp + 1, b);
            _mm_stream_si128(dp + 2, c);
            _mm_stream_si128(dp + 3, d);
        }
        for (; n; --n, ++dp, ++sp) _mm_stream_si128(dp, _mm_load_si128(sp));
        if (bytes & 15) std::memcpy(reinterpret_cast<char*>(dp), sp, bytes & 15);
        _mm_sfence();
        return;
    }
#endif
    (void)streaming;
    std::memcpy(dstp, srcp, bytes);
}

struct CopyTask {
    void* dstp;
    const void* srcp;
    size_t bytes;
    bool streaming;
    std::atomic<int>* pendingp;
};

static void copyTask(void* datap, bool) {
    const CopyTask* const tp = static_cast<const CopyTask*>(datap);
    copySnapshot(tp->dstp, tp->srcp, tp->bytes, tp->streaming);
    tp->pendingp->fetch_sub(1, std::memory_order_release);
}

static void copyState(Defer* dp, void* slotp) {
    if (dp->copiers <= 1) {
        copySnapshot(slotp, dp->symsp, dp->symsBytes, dp->streaming);
        return;
    }
    CopyTask tasks[64];
    std::atomic<int> pending{static_cast<int>(dp->copiers - 1)};
    const size_t share = ((dp->symsBytes / dp->copiers) + 63) & ~size_t{63};
    for (unsigned i = 0; i < dp->copiers; ++i) {
        const size_t off = std::min(dp->symsBytes, i * share);
        const size_t n
            = i + 1 == dp->copiers ? dp->symsBytes - off : std::min(share, dp->symsBytes - off);
        tasks[i] = {static_cast<char*>(slotp) + off, dp->symsp + off, n, dp->streaming, &pending};
        if (i) dp->poolp->workerp(static_cast<int>(i - 1))->addTask(copyTask, &tasks[i]);
    }
    copySnapshot(tasks[0].dstp, tasks[0].srcp, tasks[0].bytes, tasks[0].streaming);
    while (pending.load(std::memory_order_acquire) > 0) VL_CPU_RELAX();
}

static bool deferPublish(Defer* dp, uint32_t kind, uint32_t flags, uint64_t time, uint64_t arg) {
    const uint64_t e = dp->entry++;
    const uint64_t t0 = dp->stats ? nowNs() : 0;
    void* const slotp = svcd_ring_acquire(dp->ringp, e);
    const uint64_t t1 = dp->stats ? nowNs() : 0;
    if (VL_UNLIKELY(!slotp)) return false;
    if (kind == DEFER_DUMP) copyState(dp, slotp);
    if (dp->stats) {
        const uint64_t t2 = nowNs();
        dp->waitNs += t1 - t0;
        dp->copyNs += t2 - t1;
        dp->dumps += kind == DEFER_DUMP;
    }
    svcd_ring_entry hdr;
    hdr.kind = kind;
    hdr.flags = flags;
    hdr.time = time;
    hdr.arg = arg;
    svcd_ring_publish(dp->ringp, e, &hdr, (e % dp->block == dp->block - 1) ? 2 : 1);
    return true;
}

static uint32_t packMarks(std::vector<std::pair<uint32_t, uint64_t>>& marks, uint64_t& arg) {
    uint32_t bits = 0;
    int n = 0;
    for (const auto& mark : marks) {
        if (n == DEFER_MAX_MARKS) {
            svlog("%%Warning: svcd: more than %d flush/openNext calls between dumps;"
                  " later ones dropped from the trace layout\n",
                  DEFER_MAX_MARKS);
            break;
        }
        bits |= (mark.first >> 8) << (8 + 4 * n++);
        if (mark.first == DEFER_OPENNEXT) arg = mark.second;
    }
    marks.clear();
    return bits;
}

static void flushPreMarks(Rec* r) {
    for (const auto& mark : r->preMarks) {
        if (mark.first == DEFER_FLUSH) r->mark(SVCD_VLT_M_FLUSH);
        if (mark.first == DEFER_OPENNEXT) {
            const uint32_t inc = static_cast<uint32_t>(mark.second);
            r->mark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
        }
    }
    r->preMarks.clear();
}

[[noreturn]] static void workerMain(Rec* r, unsigned worker);

static void deferStart(Rec* r, const VerilatedModel* modelp, const std::vector<SvCb>& chg,
                       const std::vector<SvCb>& full, const std::vector<SvCb>& cnst,
                       VerilatedVirtualBase* poolp) {
    const char* whyp = nullptr;
    Defer* const dp = new Defer;
    dp->chg = chg;
    dp->full = full;
    dp->cnst = cnst;
    if (!modelp) {
        whyp = "needs exactly one model";
    } else if (g_forceSeen) {
        whyp = "the model uses force/release, whose state is outside the model object";
    } else {
        const size_t off = (sizeof(VerilatedModel) + alignof(void*) - 1) & ~(alignof(void*) - 1);
        char* const symsp
            = *reinterpret_cast<char* const*>(reinterpret_cast<const char*>(modelp) + off);
        const size_t bytes = symsp ? malloc_usable_size(symsp) : 0;
        dp->symsp = symsp;
        dp->symsBytes = bytes & ~static_cast<size_t>(7);
        for (const auto* listp : {&chg, &full, &cnst}) {
            for (const SvCb& cb : *listp) {
                const char* const up = static_cast<const char*>(cb.userp);
                if (!bytes || up < symsp || up >= symsp + dp->symsBytes)
                    whyp = "model state not found";
            }
        }
    }
    if (!whyp) {
        for (size_t o = 0; o + 8 <= dp->symsBytes; o += 8) {
            uintptr_t v;
            std::memcpy(&v, dp->symsp + o, 8);
            if (v >= reinterpret_cast<uintptr_t>(dp->symsp)
                && v < reinterpret_cast<uintptr_t>(dp->symsp) + dp->symsBytes)
                dp->relocs.push_back(o);
        }
        const long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
        dp->nworkers = static_cast<unsigned>(envSize("SVCD_WORKERS", ncpu > 2 ? ncpu / 2 : 1));
        const size_t budget = envSize("SVCD_RING_MB", 512) << 20;
        const size_t perBlock = dp->symsBytes * (dp->nworkers + 1);
        dp->block = envSize("SVCD_BLOCK",
                            std::max<size_t>(4, std::min<size_t>(1024, budget / perBlock)));
        const char* const streamp = std::getenv("SVCD_STREAM");
        dp->streaming = !(streamp && std::strcmp(streamp, "0") == 0);
        const char* const statsp = std::getenv("SVCD_STATS");
        dp->stats = statsp && *statsp && std::strcmp(statsp, "0") != 0;
        dp->poolp = static_cast<VlThreadPool*>(poolp);
        if (dp->poolp && dp->symsBytes >= (256 << 10)) {
            const size_t maxc = std::min<size_t>(64, dp->poolp->numThreads() + 1);
            dp->copiers = static_cast<unsigned>(std::min(maxc, envSize("SVCD_COPY_THREADS", maxc)));
        }
        dp->ringp = svcd_ring_create((dp->nworkers + 1) * dp->block + 2, dp->symsBytes);
        if (!dp->ringp) whyp = "cannot map the snapshot ring";
    }
    if (whyp) {
        svlog("%%Warning: svcd: deferred tracing off (%s); tracing in-process\n", whyp);
        delete dp;
        r->deferWanted = false;
        flushPreMarks(r);
        return;
    }
    r->defer = dp;
    const pid_t parent = getpid();
    for (unsigned w = 0; w < dp->nworkers; ++w) {
        std::fflush(nullptr);
        const pid_t pid = fork();
        if (pid == 0) {
            if (getppid() != parent) _exit(1);
            workerMain(r, w);
        }
        if (pid > 0) {
            dp->workers.push_back(pid);
            svcd_ring_watch(dp->ringp, pid);
        }
    }
    if (dp->workers.size() != dp->nworkers) {
        svlog("%%Warning: svcd: cannot fork replay workers; tracing in-process\n");
        svcd_ring_fail(dp->ringp);
        svcd_ring_reap(dp->ringp);
        svcd_ring_destroy(dp->ringp);
        delete dp;
        r->defer = nullptr;
        r->deferWanted = false;
        flushPreMarks(r);
    }
}

static void deferAbort(Rec* r, const char* whyp) {
    Defer* const dp = r->defer;
    svcd_ring_fail(dp->ringp);
    svcd_ring_reap(dp->ringp);
    svlog("%%Warning: svcd: %s; dumps up to time %" PRIu64 " may be missing from %s,"
          " tracing in-process from here\n",
          whyp, r->tLast, r->dir.c_str());
    const uint64_t nblocks = (dp->entry + dp->block - 1) / dp->block;
    const auto segPath = [&](uint64_t seq) {
        char name[32];
        std::snprintf(name, sizeof(name), "/%06llu.seg", static_cast<unsigned long long>(seq));
        return r->dir + name;
    };
    uint64_t gap = 0;
    while (gap < nblocks && access(segPath(gap).c_str(), F_OK) == 0) ++gap;
    for (uint64_t b = gap + 1; b < nblocks; ++b) unlink(segPath(b).c_str());
    const uint32_t tag = (static_cast<uint32_t>(SVCD_VLT_K_MARK) << 28) | SVCD_VLT_M_GAP;
    const std::vector<uint32_t> kf(r->vcd->nextCode(), 0);
    if (svcd_writer_save_segment(r->sv, gap, &tag, sizeof(tag), kf.data(),
                                 kf.size() * sizeof(uint32_t), r->tLast, r->tLast)
        != 0)
        svlog("%%Warning: svcd: cannot write the gap marker to %s\n", r->dir.c_str());
    svcd_writer_set_seq(r->sv, gap + 1);
    svcd_ring_destroy(dp->ringp);
    delete dp;
    r->defer = nullptr;
    r->deferWanted = false;
}

static bool deferDump(Rec* r, uint64_t timeui, bool full, bool cnst) {
    uint64_t arg = 0;
    const uint32_t marks = packMarks(r->preMarks, arg);
    if (deferPublish(r->defer, DEFER_DUMP, (full ? 1 : 0) | (cnst ? 2 : 0) | marks, timeui, arg)) {
        r->tLast = timeui;
        return true;
    }
    deferAbort(r, "a replay worker failed");
    return false;
}

static void deferMark(Rec* r, uint32_t kind, uint64_t arg) {
    if (kind != DEFER_CLOSE) {
        if (kind == DEFER_FLUSH && !r->preMarks.empty() && r->preMarks.back().first == DEFER_FLUSH)
            return;
        r->preMarks.emplace_back(kind, arg);
        return;
    }
    uint64_t parg = 0;
    const uint32_t marks = packMarks(r->preMarks, parg);
    if (deferPublish(r->defer, DEFER_CLOSE, marks, r->tLast, parg)) return;
    deferAbort(r, "a replay worker failed");
    r->mark(SVCD_VLT_M_CLOSE);
}

static bool deferFinish(Rec* r) {
    Defer* const dp = r->defer;
    svcd_ring_close(dp->ringp, dp->entry);
    const uint64_t t0 = nowNs();
    bool ok = !svcd_ring_failed(dp->ringp);
    if (svcd_ring_reap(dp->ringp) != 0) ok = false;
    if (dp->stats) {
        svlog("svcd: %" PRIu64 " dumps of %zu bytes, %u workers, %" PRIu64 " per block, %u copiers;"
              " waiting for slots %.3f s, copying %.3f s (%.2f GB/s), waiting for workers at close"
              " %.3f s\n",
              dp->dumps, dp->symsBytes, dp->nworkers, dp->block, dp->copiers, dp->waitNs * 1e-9,
              dp->copyNs * 1e-9, dp->copyNs ? double(dp->dumps) * dp->symsBytes / dp->copyNs : 0.0,
              (nowNs() - t0) * 1e-9);
    }
    svcd_ring_destroy(dp->ringp);
    delete dp;
    r->defer = nullptr;
    return ok;
}

static void workerMain(Rec* r, unsigned worker) {
    pinFromEnv();
    Defer* const dp = r->defer;
    Vcd* const v = r->vcd;
    r->worker = true;
    r->privCap = std::max<size_t>(1 << 20, 4 * r->maxRec);
    r->privBufp = static_cast<char*>(std::malloc(r->privCap));
    char* const curp
        = static_cast<char*>(std::aligned_alloc(64, (dp->symsBytes + 63) & ~size_t{63}));
    if (!r->privBufp || !curp) {
        svcd_ring_fail(dp->ringp);
        _exit(1);
    }
    char* basep = nullptr;
    uint64_t held = ~uint64_t{0};
    const auto done = [&]() {
        if (held != ~uint64_t{0}) svcd_ring_release(dp->ringp, held);
        held = ~uint64_t{0};
    };
    const auto take = [&](uint64_t e, svcd_ring_entry& hdr, bool prime = false) -> bool {
        done();
        const void* const p = svcd_ring_wait(dp->ringp, e, &hdr);
        if (!p) _exit(1);
        if (hdr.kind == SVCD_RING_END) return false;
        if (hdr.kind != DEFER_DUMP) {
            svcd_ring_release(dp->ringp, e);
            return !prime;
        }
        if (e % dp->block == dp->block - 1) {
            std::memcpy(curp, p, dp->symsBytes);
            svcd_ring_release(dp->ringp, e);
            basep = curp;
        } else {
            basep = static_cast<char*>(const_cast<void*>(p));
            held = e;
        }
        const uintptr_t delta
            = reinterpret_cast<uintptr_t>(basep) - reinterpret_cast<uintptr_t>(dp->symsp);
        for (const size_t o : dp->relocs) {
            uintptr_t val;
            std::memcpy(&val, basep + o, 8);
            val += delta;
            std::memcpy(basep + o, &val, 8);
        }
        return true;
    };
    const auto run = [&](const std::vector<SvCb>& cbs) {
        for (const SvCb& cb : cbs) {
            Buf* const bufp = getBuf(r);
            cb.fn(basep + (static_cast<char*>(cb.userp) - dp->symsp), bufp);
            commitBuf(r, bufp);
        }
    };
    const char* const failp = std::getenv("SVCD_TEST_WORKER_FAIL");
    const long long failAt = failp && *failp ? std::atoll(failp) : -1;
    for (uint64_t b = worker;; b += dp->nworkers) {
        if (VL_UNLIKELY(failAt >= 0 && b == static_cast<uint64_t>(failAt))) _exit(3);
        const uint64_t e0 = b * dp->block;
        svcd_ring_entry hdr;
        r->writep = r->privBufp;
        r->growp = r->privBufp + r->privCap - r->maxRec;
        if (b > 0) {
            if (!take(e0 - 1, hdr, true)) break;
            run(dp->cnst);
            run(dp->full);
            r->writep = r->privBufp;
        }
        uint64_t t0 = 0, t1 = 0;
        bool any = false, ended = false;
        for (uint64_t e = e0; e < e0 + dp->block; ++e) {
            if (!take(e, hdr)) {
                ended = true;
                break;
            }
            for (int m = 0; m < DEFER_MAX_MARKS; ++m) {
                const uint32_t mark = ((hdr.flags >> (8 + 4 * m)) & 15) << 8;
                if (mark == DEFER_FLUSH) r->mark(SVCD_VLT_M_FLUSH);
                if (mark == DEFER_OPENNEXT) {
                    const uint32_t inc = static_cast<uint32_t>(hdr.arg);
                    r->mark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
                }
                if (!mark) break;
            }
            switch (hdr.kind) {
            case DEFER_DUMP: {
                const bool full = hdr.flags & 1;
                r->mark(full ? SVCD_VLT_M_TIME_FULL : SVCD_VLT_M_TIME_CHG, &hdr.time,
                        sizeof(hdr.time));
                if (!any) t0 = hdr.time;
                any = true;
                t1 = hdr.time;
                run(full ? dp->full : dp->chg);
                if (hdr.flags & 2) run(dp->cnst);
                break;
            }
            case DEFER_CLOSE:
                r->mark(SVCD_VLT_M_CLOSE);
                if (!any) t0 = t1 = hdr.time;
                break;
            default: break;
            }
        }
        done();
        if (r->writep != r->privBufp
            && svcd_writer_save_segment(r->sv, b, r->privBufp, r->writep - r->privBufp,
                                        v->m_sigs_oldvalp, v->nextCode() * sizeof(uint32_t), t0, t1)
                   != 0) {
            svcd_ring_fail(dp->ringp);
            _exit(1);
        }
        if (ended) break;
    }
    _exit(0);
}

//=============================================================================
// Opening and closing

// Takes what the stock open() writes (header and declarations).  A
// VerilatedVcdFile by layout: a vtable pointer (destructors, open, close,
// write, as the Itanium ABI lays out VerilatedVcdFile's) and its int; the
// runtime only calls through the vtable.  (Deriving from VerilatedVcdFile
// would need its typeinfo, which the model does not export.)
struct Capture {
    const void* const* vptr;
    int fd = 0;
    std::string data;
    Capture();
    VerilatedVcdFile* file() { return reinterpret_cast<VerilatedVcdFile*>(this); }
};
static void capDtor(Capture*) {}
static bool capOpen(Capture*, const std::string&) { return true; }
static void capClose(Capture*) {}
static ssize_t capWrite(Capture* c, const char* bufp, ssize_t len) {
    c->data.append(bufp, len);
    return len;
}
static const void* const g_capVtbl[] = {
    nullptr,  // offset to top
    nullptr,  // typeinfo (never asked for)
    reinterpret_cast<const void*>(capDtor),  // complete destructor
    reinterpret_cast<const void*>(capDtor),  // deleting destructor (never called)
    reinterpret_cast<const void*>(capOpen),
    reinterpret_cast<const void*>(capClose),
    reinterpret_cast<const void*>(capWrite),
};
Capture::Capture()
    : vptr{g_capVtbl + 2} {}

static bool wanted(const Vcd* v, const char* filename) {
    if (!v->m_fileNewed || v->m_rolloverSize) return false;
    if (!filename || !filename[0] || filename[0] == '|') return false;
    const char* const envp = std::getenv("SVCD");
    return !(envp && envp[0] == '0' && envp[1] == '\0');
}

static std::string storeName(const std::string& filename) {
    const char* const envp = std::getenv("SVCD_DIR");
    if (envp && *envp) return envp;
    const size_t n = filename.size();
    if (n > 4 && filename.compare(n - 4, 4, ".vcd") == 0) return filename.substr(0, n - 4) + ".svcd";
    return filename + ".svcd";
}

static Rec* start(Vcd* v, const std::string& flushed, std::vector<uint32_t>& bits) {
    if (v->nextCode() > SVCD_VLT_CODE_MAX) return nullptr;
    Rec* const r = new Rec;
    r->vcd = v;
    r->dir = storeName(v->m_filename);
    char err[512] = "";
    svcd_writer* const writerp = svcd_writer_open(r->dir.c_str(), nullptr, err, sizeof(err));
    if (!writerp) {
        svlog("%%Warning: %s; writing plain VCD\n", err);
        delete r;
        return nullptr;
    }
    std::string blob;
    const auto put = [&blob](uint32_t type, const void* datap, size_t size) {
        const uint32_t zero = 0;
        const uint64_t len = size;
        blob.append(reinterpret_cast<const char*>(&type), 4);
        blob.append(reinterpret_cast<const char*>(&zero), 4);
        blob.append(reinterpret_cast<const char*>(&len), 8);
        blob.append(reinterpret_cast<const char*>(datap), size);
    };
    put(SVCD_VLT_S_FILENAME, v->m_filename.data(), v->m_filename.size());
    put(SVCD_VLT_S_FLUSHED, flushed.data(), flushed.size());
    put(SVCD_VLT_S_PENDING, v->m_wrBufp, v->m_writep - v->m_wrBufp);
    svcd_vlt_state st;
    std::memset(&st, 0, sizeof(st));
    st.chunk = v->m_wrChunkSize;
    st.wrote = v->m_wroteBytes;
    st.max_signal_bytes = v->m_maxSignalBytes;
    st.next_code = v->nextCode();
    put(SVCD_VLT_S_STATE, &st, sizeof(st));
    put(SVCD_VLT_S_SUFFIXES, v->m_suffixes.data(), v->m_suffixes.size());
    bits.resize(v->nextCode(), 0);
    r->bits.swap(bits);
    put(SVCD_VLT_S_BITS, r->bits.data(), r->bits.size() * sizeof(uint32_t));
    const std::string info = std::string{"VerilatedVcd Super-VCD preload (stock runtime); Verilator "}
                             + rt::productVersion();
    put(SVCD_VLT_S_INFO, info.data(), info.size());
    if (svcd_writer_put_schema(writerp, SVCD_VLT_DIALECT, blob.data(), blob.size()) != 0) {
        svlog("%%Warning: svcd: cannot write %s/schema; writing plain VCD\n", r->dir.c_str());
        svcd_writer_close(writerp, nullptr, 0);
        delete r;
        return nullptr;
    }
    r->sv = writerp;
    const char* const deferp = std::getenv("SVCD_DEFER");
    r->deferWanted = deferp && *deferp && std::strcmp(deferp, "0") != 0;
    r->segBytes = svcd_writer_segment_bytes(writerp);
    r->maxRec = 32 + v->m_maxSignalBytes / 8 + sizeof(EData);
    r->writep = svcd_writer_log_begin(writerp);
    r->growp = svcd_writer_log_limit(writerp) - r->maxRec;
    v->m_writep = v->m_wrBufp;
    v->m_wrTimeBeginp = nullptr;
    v->m_wrTimeEndp = nullptr;
    return r;
}

static void h_open(Vcd* v, const char* filename) {
    if (!wanted(v, filename)) return orig::open(v, filename);
    VerilatedVcdFile* const realFilep = v->m_filep;
    Capture capture;
    v->m_filep = capture.file();
    g_openBits.clear();
    g_opening = v;
    orig::open(v, filename);
    g_opening = nullptr;
    v->m_filep = realFilep;
    if (!v->isOpen()) return;
    // The stock open() ran over the capture: check that this library and the
    // model agree on the object layout before recording through it
    if (v->m_filename != filename || v->m_wrBufp == nullptr || v->m_writep < v->m_wrBufp) {
        svlog("%%Warning: svcd preload: VerilatedVcd layout differs from the headers it was"
              " built with; writing plain VCD\n");
    } else if (Rec* const r = start(v, capture.data, g_openBits)) {
        if (addRec(r)) {
            if (g_verbose) svlog("svcd preload: recording %s into %s\n", filename, r->dir.c_str());
            return;
        }
        svlog("%%Warning: svcd preload: more than %d stores open; writing %s as plain VCD\n",
              MAX_RECS, filename);
        svcd_writer_close(r->sv, nullptr, 0);
        delete r;
    }
    // Could not start a store: write what was captured and carry on as stock
    if (!v->m_filep->open(v->m_filename)) {
        v->m_isOpen = false;
        return;
    }
    const char* wp = capture.data.data();
    ssize_t remaining = capture.data.size();
    while (remaining > 0) {
        const ssize_t got = v->m_filep->write(wp, remaining);
        if (got <= 0) break;
        wp += got;
        remaining -= got;
    }
}

static void h_declare(Vcd* v, uint32_t code, const char* name, const char* wirep, bool array,
                      int arraynum, bool bussed, int msb, int lsb) {
    if (v == g_opening) {
        const int bits = ((msb > lsb) ? (msb - lsb) : (lsb - msb)) + 1;
        if (g_openBits.size() <= code) g_openBits.resize(code + 1, 0);
        g_openBits[code] = bits;
    }
    orig::declare(v, code, name, wirep, array, arraynum, bussed, msb, lsb);
}

void Rec::finish() {
    char err[512] = "";
    if (defer) {
        deferMark(this, DEFER_CLOSE, 0);
        if (defer) {
            if (!deferFinish(this))
                svlog("%%Warning: svcd: replay failed; %s is incomplete\n", dir.c_str());
        } else {
            seal();
        }
    } else {
        flushPreMarks(this);
        mark(SVCD_VLT_M_CLOSE);
        seal();
    }
    deferWanted = false;
    if (svcd_writer_close(sv, err, sizeof(err)) != 0) svlog("%%Warning: %s\n", err);
    sv = nullptr;
    vcd->m_isOpen = false;
    const char* const envp = std::getenv("SVCD_VCD");
    if (envp && *envp && std::strcmp(envp, "0") != 0) {
        err[0] = '\0';
        svcd_store* const storep = svcd_store_open(dir.c_str(), err, sizeof(err));
        if (!storep || svcd_vlt_export_vcd(storep, nullptr, err, sizeof(err)) != 0)
            svlog("%%Warning: svcd export of %s failed: %s\n", dir.c_str(), err);
        svcd_store_close(storep);
    }
}

static void finishRec(Rec* r) {
    r->finish();
    for (auto& pair : r->freeBuffers) delete[] pair.first;
    r->freeBuffers.clear();
    removeRec(r);
    // Not deleted: another thread's lookup may still be reading r->vcd.
    // It no longer matches anything (a new VerilatedVcd at the same address
    // gets a new Rec in a slot of its own).
    r->vcd = nullptr;
}

static void h_closePrev(Vcd* v) {
    Rec* const r = recOf(v);
    if (!r) return orig::closePrev(v);
    if (!v->isOpen()) return;
    finishRec(r);
}

static void h_closeErr(Vcd* v) {
    Rec* const r = recOf(v);
    if (!r) return orig::closeErr(v);
    if (!v->isOpen()) return;
    finishRec(r);
}

static void h_flush(Vcd* v) {
    Rec* const r = recOf(v);
    if (!r) return orig::flush(v);
    const VerilatedLockGuard lock{v->m_mutex};
    rt::flushBase(v);
    if (r->deferWanted) {
        deferMark(r, DEFER_FLUSH, 0);
    } else {
        r->mark(SVCD_VLT_M_FLUSH);
    }
}

static void h_openNextImp(Vcd* v, bool incFilename) {
    Rec* const r = recOf(v);
    if (!r) return orig::openNextImp(v, incFilename);
    const uint32_t inc = incFilename;
    if (r->deferWanted) {
        deferMark(r, DEFER_OPENNEXT, inc);
    } else {
        r->mark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
    }
    v->constDump(true);
    v->fullDump(true);
    v->m_wroteBytes = 0;
}

//=============================================================================
// dump(): the stock one with the VCD hooks it inlines replaced

static void emitTimeChange(Rec* r, uint64_t timeui) {
    if (r->any && static_cast<size_t>(r->writep - svcd_writer_log_begin(r->sv)) >= r->segBytes)
        r->seal();
    r->mark(r->full ? SVCD_VLT_M_TIME_FULL : SVCD_VLT_M_TIME_CHG, &timeui, sizeof(timeui));
    if (!r->any) r->tFirst = timeui;
    r->any = true;
    r->tLast = timeui;
}

static void h_dump(Base* base, uint64_t timeui) {
    Vcd* const v = static_cast<Vcd*>(base);
    Rec* const r = recOf(v);
    if (!r) return orig::dump(base, timeui);
    const VerilatedLockGuard lock{v->m_mutex};
    if (VL_UNCOVERABLE(v->m_didSomeDump && timeui <= v->m_timeLastDump)) {
        svlog("%%Warning: previous dump at t=%" PRIu64 ", requesting t=%" PRIu64
              ", dump call ignored\n",
              v->m_timeLastDump, timeui);
        return;
    }
    v->m_timeLastDump = timeui;
    v->m_didSomeDump = true;
    rt::quiesce();

    if (VL_UNLIKELY(r->deferWanted)) {
        if (!r->defer) {
            std::vector<SvCb> chg, full, cnst;
            for (const CbRec& c : v->m_chgCbs) chg.push_back({c.m_dumpCb, c.m_userp, c.m_fidx});
            for (const CbRec& c : v->m_fullCbs) full.push_back({c.m_dumpCb, c.m_userp, c.m_fidx});
            for (const CbRec& c : v->m_constCbs) cnst.push_back({c.m_dumpCb, c.m_userp, c.m_fidx});
            deferStart(r, v->m_models.size() == 1 ? *v->m_models.begin() : nullptr, chg, full,
                       cnst, v->m_contextp ? rt::threadPoolp(v->m_contextp) : nullptr);
        }
        if (r->defer) {
            const bool full = v->m_fullDump;
            const bool cnst = v->m_constDump;
            if (!v->isOpen()) return;
            v->m_fullDump = false;
            v->m_constDump = false;
            if (!deferDump(r, timeui, full, cnst)) {
                v->m_fullDump = true;
                v->m_constDump = true;
            }
            for (const CbRec& c : v->m_cleanupCbs) c.m_cleanupCb(c.m_userp, v);
            return;
        }
    }

    // preFullDump / preChangeDump
    r->full = v->m_fullDump;
    if (!v->isOpen()) return;
    emitTimeChange(r, timeui);
    if (VL_UNLIKELY(v->m_fullDump)) {
        v->m_fullDump = false;
        runCallbacks(r, v->m_fullCbs);
    } else {
        runCallbacks(r, v->m_chgCbs);
    }
    if (VL_UNLIKELY(v->m_constDump)) {
        v->m_constDump = false;
        runCallbacks(r, v->m_constCbs);
    }
    for (const CbRec& c : v->m_cleanupCbs) c.m_cleanupCb(c.m_userp, v);
}

//=============================================================================
// Finding the runtime: the executable's symbol table (static functions of a
// PIE are not in the dynamic one), then the dynamic linker

struct SymTab {
    std::vector<std::pair<std::string, uintptr_t>> syms;
    std::vector<std::string> names;  // Every name, for the force/release probe
    uintptr_t find(const char* name) const {
        for (const auto& s : syms)
            if (s.first == name) return s.second;
        return 0;
    }
};

static uintptr_t exeBase() {
    uintptr_t base = 0;
    dl_iterate_phdr(
        [](dl_phdr_info* info, size_t, void* datap) -> int {
            *static_cast<uintptr_t*>(datap) = info->dlpi_addr;
            return 1;  // The first object is the executable
        },
        &base);
    return base;
}

static bool readSymtab(SymTab& tab, const std::vector<const char*>& wanted) {
    const int fd = ::open("/proc/self/exe", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    struct stat stbuf;
    if (fstat(fd, &stbuf) != 0) {
        ::close(fd);
        return false;
    }
    const size_t size = stbuf.st_size;
    void* const mp = mmap(nullptr, size, PROT_READ, MAP_PRIVATE, fd, 0);
    ::close(fd);
    if (mp == MAP_FAILED) return false;
    const char* const img = static_cast<const char*>(mp);
    const Elf64_Ehdr* const eh = reinterpret_cast<const Elf64_Ehdr*>(img);
    bool ok = size >= sizeof(Elf64_Ehdr) && std::memcmp(eh->e_ident, ELFMAG, SELFMAG) == 0
              && eh->e_ident[EI_CLASS] == ELFCLASS64 && eh->e_machine == EM_X86_64
              && eh->e_shoff && eh->e_shoff + eh->e_shnum * sizeof(Elf64_Shdr) <= size;
    const uintptr_t base = eh->e_type == ET_DYN ? exeBase() : 0;
    if (ok) {
        const Elf64_Shdr* const sh = reinterpret_cast<const Elf64_Shdr*>(img + eh->e_shoff);
        for (unsigned i = 0; i < eh->e_shnum; ++i) {
            if (sh[i].sh_type != SHT_SYMTAB) continue;
            if (sh[i].sh_link >= eh->e_shnum) break;
            const Elf64_Shdr& strs = sh[sh[i].sh_link];
            if (sh[i].sh_offset + sh[i].sh_size > size || strs.sh_offset + strs.sh_size > size)
                break;
            const Elf64_Sym* const sym = reinterpret_cast<const Elf64_Sym*>(img + sh[i].sh_offset);
            const size_t n = sh[i].sh_size / sizeof(Elf64_Sym);
            const char* const str = img + strs.sh_offset;
            for (size_t k = 0; k < n; ++k) {
                if (ELF64_ST_TYPE(sym[k].st_info) != STT_FUNC || !sym[k].st_value
                    || sym[k].st_name >= strs.sh_size)
                    continue;
                const char* const name = str + sym[k].st_name;
                if (std::strstr(name, "VlForce")) g_forceSeen = true;
                for (const char* w : wanted) {
                    if (std::strcmp(w, name) == 0) {
                        tab.syms.emplace_back(name, base + sym[k].st_value);
                        break;
                    }
                }
            }
        }
    }
    munmap(mp, size);
    return ok;
}

struct HookSpec {
    const char* name;
    void* repl;  // nullptr: only looked up
    void** origp;
};

#define HOOK(name, fn, o) {name, reinterpret_cast<void*>(fn), reinterpret_cast<void**>(&o)}
#define FIND(name, o) {name, nullptr, reinterpret_cast<void**>(&o)}

static const HookSpec g_specs[] = {
    HOOK("_ZN12VerilatedVcd4openEPKc", h_open, orig::open),
    HOOK("_ZN12VerilatedVcd11openNextImpEb", h_openNextImp, orig::openNextImp),
    HOOK("_ZN12VerilatedVcd9closePrevEv", h_closePrev, orig::closePrev),
    HOOK("_ZN12VerilatedVcd8closeErrEv", h_closeErr, orig::closeErr),
    HOOK("_ZN12VerilatedVcd5flushEv", h_flush, orig::flush),
    HOOK("_ZN12VerilatedVcd7declareEjPKcS1_bibii", h_declare, orig::declare),
    HOOK("_ZN14VerilatedTraceI12VerilatedVcd18VerilatedVcdBufferE4dumpEm", h_dump, orig::dump),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE7fullBitEPjh", h_fullBit, orig::fullBit),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullEventEPjPK11VlEventBase",
         h_fullEvent, orig::fullEvent),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE18fullEventTriggeredEPj",
         h_fullEventTriggered, orig::fullEventTriggered),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullCDataEPjhi", h_fullCData,
         orig::fullCData),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullSDataEPjti", h_fullSData,
         orig::fullSData),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullIDataEPjji", h_fullIData,
         orig::fullIData),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullQDataEPjmi", h_fullQData,
         orig::fullQData),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE9fullWDataEPj8WDataInPi", h_fullWData,
         orig::fullWData),
    HOOK("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferE10fullDoubleEPjd", h_fullDouble,
         orig::fullDouble),
    FIND("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferEC1ER12VerilatedVcd", rt::bufCtor),
    FIND("_ZN20VerilatedTraceBufferI18VerilatedVcdBufferED0Ev", rt::bufDelete),
    FIND("_ZN14VerilatedTraceI12VerilatedVcd18VerilatedVcdBufferE9flushBaseEv", rt::flushBase),
    FIND("_ZN9Verilated7quiesceEv", rt::quiesce),
    FIND("_ZN16VerilatedContext11threadPoolpEv", rt::threadPoolp),
    FIND("_ZN14VerilatedTraceI12VerilatedVcd18VerilatedVcdBufferE18ParallelWorkerData4waitEv",
         rt::pwWait),
    FIND("_ZN14VerilatedTraceI12VerilatedVcd18VerilatedVcdBufferE18parallelWorkerTaskEPvb",
         rt::parallelWorkerTask),
    FIND("_ZN12VerilatedVcdC1EP16VerilatedVcdFile", rt::vcdCtor),
    FIND("_ZN12VerilatedVcdD1Ev", rt::vcdDtor),
    FIND("_ZN9Verilated14productVersionEv", rt::productVersion),
};

__attribute__((constructor)) static void svcdPreloadInit() {
    const char* const vp = std::getenv("SVCD_PRELOAD_VERBOSE");
    g_verbose = vp && *vp && std::strcmp(vp, "0") != 0;
    // Child processes of the model (a shell started by $system, say) inherit
    // LD_PRELOAD; a program without Verilator's VCD runtime is left alone
    // without a word.
    std::vector<const char*> names;
    for (const HookSpec& s : g_specs) names.push_back(s.name);
    SymTab tab;
    readSymtab(tab, names);
    if (!tab.find(g_specs[0].name)) {
        if (g_verbose) svlog("svcd preload: no VerilatedVcd in this program\n");
        return;
    }
    std::vector<uintptr_t> addrs;
    for (const HookSpec& s : g_specs) {
        uintptr_t a = tab.find(s.name);
        if (!a) a = reinterpret_cast<uintptr_t>(dlsym(RTLD_DEFAULT, s.name));
        if (!a) {
            svlog("%%Warning: svcd preload: %s not found in the model (inlined or stripped);"
                  " the model writes plain VCD\n",
                  s.name);
            return;
        }
        addrs.push_back(a);
    }
    // Same Verilator as the headers this library was built with?
    rt::productVersion = reinterpret_cast<const char* (*)()>(addrs.back());
    const char* const mv = rt::productVersion();
    if (std::strcmp(mv, VERILATOR_VERSION) != 0) {
        const char* const fp = std::getenv("SVCD_PRELOAD_FORCE");
        if (!(fp && *fp && std::strcmp(fp, "0") != 0)) {
            svlog("%%Warning: svcd preload: model built with Verilator %s, this library with %s;"
                  " the model writes plain VCD (SVCD_PRELOAD_FORCE=1 to try anyway)\n",
                  mv, VERILATOR_VERSION);
            return;
        }
    }
    for (size_t i = 0; i < sizeof(g_specs) / sizeof(g_specs[0]); ++i) {
        if (!g_specs[i].repl) *g_specs[i].origp = reinterpret_cast<void*>(addrs[i]);
    }
    if (!layoutMatches()) {
        svlog("%%Warning: svcd preload: model not patched: its VerilatedVcd layout differs from the"
              " headers this library was built with (a debug runtime build?); the model writes"
              " plain VCD\n");
        return;
    }
    // Patch; on any failure put back what was done
    size_t done = 0;
    char err[256] = "";
    for (; done < sizeof(g_specs) / sizeof(g_specs[0]); ++done) {
        const HookSpec& s = g_specs[done];
        if (!s.repl) continue;
        void* const tramp = ldx_hook_x86(reinterpret_cast<void*>(addrs[done]), s.repl, err, sizeof err);
        if (!tramp) break;
        *s.origp = tramp;
    }
    if (done != sizeof(g_specs) / sizeof(g_specs[0])) {
        svlog("%%Warning: svcd preload: cannot patch %s: %s; the model writes plain VCD\n",
              g_specs[done].name, err);
        for (size_t i = 0; i < done; ++i)
            if (g_specs[i].repl) ldx_unhook_x86(reinterpret_cast<void*>(addrs[i]));
        return;
    }
    if (g_verbose)
        svlog("svcd preload: Verilator %s runtime patched (%zu functions)%s\n", mv,
              sizeof(g_specs) / sizeof(g_specs[0]), g_forceSeen ? "; model uses force/release" : "");
}
