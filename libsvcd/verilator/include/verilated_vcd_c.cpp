// -*- mode: C++; c-file-style: "cc-mode" -*-
//=============================================================================
//
// Code available from: https://verilator.org
//
// This program is free software; you can redistribute it and/or modify it
// under the terms of either the GNU Lesser General Public License Version 3
// or the Perl Artistic License Version 2.0.
// SPDX-FileCopyrightText: 2001-2026 Wilson Snyder
// SPDX-License-Identifier: LGPL-3.0-only OR Artistic-2.0
//
//=============================================================================
///
/// \file
/// \brief Verilated C++ tracing in VCD format implementation code
///
/// This file must be compiled and linked against all Verilated objects
/// that use --trace-vcd.
///
/// Use "verilator --trace-vcd" to add this to the Makefile for the linker.
///
/// Super-VCD drop-in (surfer-ams libsvcd).  Changes from Verilator 5.051:
/// with SVCD unset or non-zero, open("x.vcd") records raw changes into the
/// store x.svcd/ (segments saved by forked children) instead of writing
/// text; `svcd export-vcd x.svcd` writes the identical x.vcd.  SVCD=0, a
/// user-supplied VerilatedVcdFile, or rolloverSize() keep the stock path.
/// SVCD_VCD=1 also exports the VCD at close().  This file compiles in
/// libsvcd (GPL-3.0-or-later), so a runtime built from it is GPL.
///
//=============================================================================

// clang-format off

#include "verilatedos.h"
#include "verilated.h"
#include "verilated_vcd_c.h"

#include <algorithm>
#include <cerrno>
#include <cinttypes>
#include <cmath>
#include <cstdlib>
#include <fcntl.h>
#include <malloc.h>
#include <sched.h>
#include <signal.h>
#if defined(__SSE2__)
# include <emmintrin.h>
#endif
#include <sys/wait.h>

// Super-VCD: the whole library, so models need no extra sources or flags
#include "svcd_all.c"

// Super-VCD deferred tracing: ring entry kinds
// A DUMP entry holds the model state; CLOSE holds none and ends the stream.
// Flush/openNext markers raised since the previous entry ride in the next
// entry's header (flags bits 8..31, 4 bits each, in order; arg = openNext's
// increment), so no entry ever needs a state the model has moved past.
enum : uint32_t { SVCD_DEFER_DUMP = 1, SVCD_DEFER_CLOSE = 4, SVCD_DEFER_FLUSH = 1 << 8,
                  SVCD_DEFER_OPENNEXT = 2 << 8 };
static constexpr int SVCD_DEFER_MAX_MARKS = 6;

#if defined(_WIN32) && !defined(__MINGW32__) && !defined(__CYGWIN__)
# include <io.h>
#else
# include <unistd.h>
#endif

#ifndef O_LARGEFILE  // WIN32 headers omit this
# define O_LARGEFILE 0
#endif
#ifndef O_NONBLOCK  // WIN32 headers omit this
# define O_NONBLOCK 0
#endif
#ifndef O_CLOEXEC  // WIN32 headers omit this
# define O_CLOEXEC 0
#endif

// clang-format on

// This size comes form VCD allowing use of printable ASCII characters between
// '!' and '~' inclusive, which are a total of 94 different values. Encoding a
// 32 bit code hence needs a maximum of std::ceil(log94(2**32-1)) == 5 bytes.
constexpr unsigned VL_TRACE_MAX_VCD_CODE_SIZE = 5;  // Maximum length of a VCD string code

// We use 8 bytes per code in a suffix buffer array.
// 1 byte optional separator + VL_TRACE_MAX_VCD_CODE_SIZE bytes for code
// + 1 byte '\n' + 1 byte suffix size. This luckily comes out to a power of 2,
// meaning the array can be aligned such that entries never straddle multiple
// cache-lines.
constexpr unsigned VL_TRACE_SUFFIX_ENTRY_SIZE = 8;  // Size of a suffix entry

//=============================================================================
// Specialization of the generics for this trace format

// Super-VCD: the end of every in-process dump (svcd_trace_imp.h dump()).
// The commit publishes the dump just made, so a follower and a paused run
// show time t (its TIME marker was written at its start by emitTimeChange,
// so the committed bytes end on a dump boundary).
inline void VerilatedVcd::svEndDump(uint64_t t) {
    if (m_sv) svcd_writer_commit(m_sv, static_cast<size_t>(m_svWritep - svcd_writer_log_begin(m_sv)), t);
}

inline svcd_writer* VerilatedVcd::svCtlDue() {
    if (VL_LIKELY(!svcd_ctl_pending(m_svCtl))) return nullptr;
    svcd_writer_ctl_enter(m_sv);  // Under m_mutex: close() now waits for svGate
    return m_sv;
}

#define VL_SUB_T VerilatedVcd
#define VL_BUF_T VerilatedVcdBuffer
#include "verilated_force.h"  // Super-VCD: svcd_model_heap_state
#include "svcd_trace_imp.h"  // Super-VCD: verilated_trace_imp.h + deferred dump
#undef VL_SUB_T
#undef VL_BUF_T

//=============================================================================
//=============================================================================
//=============================================================================
// VerilatedVcdFile

bool VerilatedVcdFile::open(const std::string& name) VL_MT_UNSAFE {
    m_fd = ::open(name.c_str(),
                  O_CREAT | O_WRONLY | O_TRUNC | O_LARGEFILE | O_NONBLOCK | O_CLOEXEC, 0666);
    return m_fd >= 0;
}

void VerilatedVcdFile::close() VL_MT_UNSAFE { ::close(m_fd); }

ssize_t VerilatedVcdFile::write(const char* bufp, ssize_t len) VL_MT_UNSAFE {
    return ::write(m_fd, bufp, len);
}

//=============================================================================
//=============================================================================
//=============================================================================
// Opening/Closing

// Takes what the stock open() writes (header and declarations)
class VerilatedSvcdCapture final : public VerilatedVcdFile {
public:
    std::string m_data;
    bool open(const std::string&) override VL_MT_UNSAFE { return true; }
    void close() override VL_MT_UNSAFE {}
    ssize_t write(const char* bufp, ssize_t len) override VL_MT_UNSAFE {
        m_data.append(bufp, len);
        return len;
    }
};

VerilatedVcd::VerilatedVcd(VerilatedVcdFile* filep) {
    // Not in header to avoid link issue if header is included without this .cpp file
    m_fileNewed = (filep == nullptr);
    m_filep = m_fileNewed ? new VerilatedVcdFile : filep;
    m_wrChunkSize = 8 * 1024;
    m_wrBufp = new char[m_wrChunkSize * 8];
    m_wrFlushp = m_wrBufp + m_wrChunkSize * 6;
    m_writep = m_wrBufp;
    m_wrTimeBeginp = nullptr;
    m_wrTimeEndp = nullptr;
}

void VerilatedVcd::open(const char* filename) VL_MT_SAFE_EXCLUDES(m_mutex) {
    const VerilatedLockGuard lock{m_mutex};
    if (isOpen()) return;

    // Set member variables
    m_filename = filename;  // "" is ok, as someone may overload open

    // Super-VCD: let the stock code write the header into a capture, then
    // record from there on
    const bool sv = svWanted();
    VerilatedVcdFile* const realFilep = m_filep;
    VerilatedSvcdCapture capture;
    if (sv) {
        m_filep = &capture;
        m_svBits.clear();
    }

    openNextImp(m_rolloverSize != 0);
    if (!isOpen()) {
        m_filep = realFilep;
        return;
    }

    printStr("$version Generated by VerilatedVcd $end\n");
    printStr("$timescale ");
    printStr(timeResStr().c_str());  // lintok-begin-on-ref
    printStr(" $end\n");

    // Scope and signal definitions
    assert(m_indent >= 0);
    ++m_indent;
    Super::traceInit();
    --m_indent;
    assert(m_indent >= 0);

    printStr("$enddefinitions $end\n\n\n");

    // When using rollover, the first chunk contains the header only.
    if (m_rolloverSize) openNextImp(true);

    if (sv) {
        m_filep = realFilep;
        if (!svStart(capture.m_data)) {
            // Could not start a store: carry on as stock VCD
            if (!m_filep->open(m_filename)) {
                m_isOpen = false;
                return;
            }
            const char* wp = capture.m_data.data();
            ssize_t remaining = capture.m_data.size();
            while (remaining > 0) {
                const ssize_t got = m_filep->write(wp, remaining);
                if (got <= 0) break;
                wp += got;
                remaining -= got;
            }
        }
    }
}

void VerilatedVcd::openNext(bool incFilename) VL_MT_SAFE_EXCLUDES(m_mutex) {
    // Open next filename in concat sequence, mangle filename if
    // incFilename is true.
    const VerilatedLockGuard lock{m_mutex};
    openNextImp(incFilename);
}

void VerilatedVcd::openNextImp(bool incFilename) {
    if (m_sv) {
        // The exporter re-does the file switch and the _catNNNN naming
        const uint32_t inc = incFilename;
        if (m_svDeferWanted) {
            svDeferMark(SVCD_DEFER_OPENNEXT, inc);
        } else {
            svMark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
        }
        constDump(true);
        fullDump(true);
        m_wroteBytes = 0;
        return;
    }
    closePrev();  // Close existing
    if (incFilename) {
        // Find _0000.{ext} in filename
        std::string name = m_filename;
        const size_t pos = name.rfind('.');
        if (pos > 8 && 0 == std::strncmp("_cat", name.c_str() + pos - 8, 4)
            && std::isdigit(name.c_str()[pos - 4]) && std::isdigit(name.c_str()[pos - 3])
            && std::isdigit(name.c_str()[pos - 2]) && std::isdigit(name.c_str()[pos - 1])) {
            // Increment code.
            if ((++(name[pos - 1])) > '9') {
                name[pos - 1] = '0';
                if ((++(name[pos - 2])) > '9') {
                    name[pos - 2] = '0';
                    if ((++(name[pos - 3])) > '9') {
                        name[pos - 3] = '0';
                        if ((++(name[pos - 4])) > '9') {  //
                            name[pos - 4] = '0';
                        }
                    }
                }
            }
        } else {
            // Append _cat0000
            name.insert(pos, "_cat0000");
        }
        m_filename = name;
    }
    if (VL_UNCOVERABLE(m_filename[0] == '|')) {
        assert(0);  // LCOV_EXCL_LINE // Not supported yet.
    } else {
        // cppcheck-suppress duplicateExpression
        if (!m_filep->open(m_filename)) {
            // User code can check isOpen()
            m_isOpen = false;
            return;
        }
    }
    m_isOpen = true;
    constDump(true);  // First dump must contain the const signals
    fullDump(true);  // First dump must be full
    m_wroteBytes = 0;
}

bool VerilatedVcd::preChangeDump() {
    if (m_sv) {
        m_svFull = false;
        return isOpen();
    }
    if (VL_UNLIKELY(m_rolloverSize && m_wroteBytes > m_rolloverSize)) openNextImp(true);
    return isOpen();
}

void VerilatedVcd::emitTimeChange(uint64_t timeui) {
    if (m_sv) {
        // Segments end between dumps, so each keyframe is a whole state
        if (m_svAny) {
            const size_t used = static_cast<size_t>(m_svWritep - svcd_writer_log_begin(m_sv));
            // (The dump before this one was committed at its end: svEndDump)
            if (svcd_writer_due(m_sv, used)) svSeal();
        }
        svMark(m_svFull ? SVCD_VLT_M_TIME_FULL : SVCD_VLT_M_TIME_CHG, &timeui, sizeof(timeui));
        if (!m_svAny) m_svTFirst = timeui;
        m_svAny = true;
        m_svTLast = timeui;
        return;
    }
    // Remember pointers when last emitted time stamp; if last output was
    // timestamp backup and overwrite it.
    // This is faster then checking on every signal change if time needs to
    // be emitted.  Note buffer flushes may still emit a rare duplicate.
    if (m_wrTimeBeginp && m_wrTimeEndp == m_writep) m_writep = m_wrTimeBeginp;
    m_wrTimeBeginp = m_writep;
    {
        printStr("#");
        const std::string str = std::to_string(timeui);
        printStr(str.c_str());
        printStr("\n");
    }
    m_wrTimeEndp = m_writep;
}

VerilatedVcd::~VerilatedVcd() {
    close();
    if (m_wrBufp) VL_DO_CLEAR(delete[] m_wrBufp, m_wrBufp = nullptr);
    if (m_filep && m_fileNewed) VL_DO_CLEAR(delete m_filep, m_filep = nullptr);
    if (parallel()) {
        assert(m_numBuffers == m_freeBuffers.size());
        for (auto& pair : m_freeBuffers) VL_DO_CLEAR(delete[] pair.first, pair.first = nullptr);
    }
    for (auto& pair : m_svFreeBuffers) VL_DO_CLEAR(delete[] pair.first, pair.first = nullptr);
}

void VerilatedVcd::closePrev() {
    // This function is on the flush() call path
    if (!isOpen()) return;
    if (m_sv) {
        svFinish();
        return;
    }

    Super::flushBase();
    bufferFlush();
    m_isOpen = false;
    m_filep->close();
}

void VerilatedVcd::closeErr() {
    // This function is on the flush() call path
    // Close due to an error.  We might abort before even getting here,
    // depending on the definition of vl_fatal.
    if (!isOpen()) return;
    if (m_sv) {
        svFinish();
        return;
    }

    // No buffer flush, just fclose
    m_isOpen = false;
    m_filep->close();  // May get error, just ignore it
}

void VerilatedVcd::close() VL_MT_SAFE_EXCLUDES(m_mutex) {
    // This function is on the flush() call path
    const VerilatedLockGuard lock{m_mutex};
    if (!isOpen()) return;
    closePrev();
    // closePrev() called Super::flush(), so we just
    // need to shut down the tracing thread here.
    Super::closeBase();
}

void VerilatedVcd::flush() VL_MT_SAFE_EXCLUDES(m_mutex) {
    const VerilatedLockGuard lock{m_mutex};
    Super::flushBase();
    if (m_sv) {
        if (m_svDeferWanted) {
            svDeferMark(SVCD_DEFER_FLUSH, 0);
        } else {
            svMark(SVCD_VLT_M_FLUSH);
        }
        return;
    }
    bufferFlush();
}

void VerilatedVcd::printStr(const char* str) {
    // Not fast...
    while (*str) {
        *m_writep++ = *str++;
        bufferCheck();
    }
}

void VerilatedVcd::bufferResize(size_t minsize) {
    // minsize is size of largest write.  We buffer at least 8 times as much data,
    // writing when we are 3/4 full (with thus 2*minsize remaining free)
    if (VL_UNLIKELY(minsize > m_wrChunkSize)) {
        const char* oldbufp = m_wrBufp;
        m_wrChunkSize = vlstd::roundUpToMultipleOf<1024>(minsize * 2);
        m_wrBufp = new char[m_wrChunkSize * 8];
        std::memcpy(m_wrBufp, oldbufp, m_writep - oldbufp);
        m_writep = m_wrBufp + (m_writep - oldbufp);
        if (m_wrTimeBeginp) {
            m_wrTimeBeginp = m_wrBufp + (m_wrTimeBeginp - oldbufp);
            m_wrTimeEndp = m_wrBufp + (m_wrTimeEndp - oldbufp);
        }
        m_wrFlushp = m_wrBufp + m_wrChunkSize * 6;
        VL_DO_CLEAR(delete[] oldbufp, oldbufp = nullptr);
    }
}

void VerilatedVcd::bufferFlush() VL_MT_UNSAFE_ONE {
    // This function is on the flush() call path
    // We add output data to m_writep.
    // When it gets nearly full we dump it using this routine which calls write()
    // This is much faster than using buffered I/O
    if (VL_UNLIKELY(!m_isOpen)) return;
    const char* wp = m_wrBufp;
    while (true) {
        const ssize_t remaining = (m_writep - wp);
        if (remaining == 0) break;
        errno = 0;
        const ssize_t got = m_filep->write(wp, remaining);
        if (got > 0) {
            wp += got;
            m_wroteBytes += got;
        } else if (VL_UNCOVERABLE(got < 0)) {
            if (VL_UNCOVERABLE(errno != EAGAIN && errno != EINTR)) {
                // LCOV_EXCL_START
                // write failed, presume error (perhaps out of disk space)
                const std::string msg = "VerilatedVcd::bufferFlush: "s + std::strerror(errno);
                VL_FATAL_MT("", 0, "", msg.c_str());
                closeErr();
                break;
                // LCOV_EXCL_STOP
            }
        }
    }

    // Reset buffer
    m_writep = m_wrBufp;
    m_wrTimeBeginp = nullptr;
    m_wrTimeEndp = nullptr;
}

//=============================================================================
// Definitions

void VerilatedVcd::printIndent(int level_change) {
    if (level_change < 0) m_indent += level_change;
    for (int i = 0; i < m_indent; ++i) printStr(" ");
    if (level_change > 0) m_indent += level_change;
}

void VerilatedVcd::pushPrefix(const char* namep, VerilatedTracePrefixType type) {
    assert(!m_prefixStack.empty());  // Constructor makes an empty entry
    const std::string name{namep};
    // An empty name means this is the root of a model created with
    // name()=="".  The tools get upset if we try to pass this as empty, so
    // we put the signals under a new $rootio scope, but the signals
    // further down will be peers, not children (as usual for name()!="").
    const std::string prevPrefix = m_prefixStack.back().first;
    if (name == "$rootio" && !prevPrefix.empty()) {
        // Upper has name, we can suppress inserting $rootio, but still push so popPrefix works
        m_prefixStack.emplace_back(prevPrefix, VerilatedTracePrefixType::ROOTIO_WRAPPER);
        return;
    }
    if (name.empty()) {
        m_prefixStack.emplace_back(prevPrefix, VerilatedTracePrefixType::ROOTIO_WRAPPER);
        return;
    }

    const std::string newPrefix = prevPrefix + name;
    bool properScope = false;
    switch (type) {
    case VerilatedTracePrefixType::SCOPE_MODULE:
    case VerilatedTracePrefixType::SCOPE_INTERFACE:
    case VerilatedTracePrefixType::STRUCT_PACKED:
    case VerilatedTracePrefixType::STRUCT_UNPACKED:
    case VerilatedTracePrefixType::UNION_PACKED: {
        properScope = true;
        break;
    }
    default: break;
    }
    if (properScope) {
        printIndent(1);
        printStr("$scope module ");
        const std::string n = lastWord(newPrefix);
        printStr(n.c_str());
        printStr(" $end\n");
    }
    m_prefixStack.emplace_back(newPrefix + (properScope ? " " : ""), type);
}

void VerilatedVcd::popPrefix() {
    assert(!m_prefixStack.empty());
    switch (m_prefixStack.back().second) {
    case VerilatedTracePrefixType::SCOPE_MODULE:
    case VerilatedTracePrefixType::SCOPE_INTERFACE:
    case VerilatedTracePrefixType::STRUCT_PACKED:
    case VerilatedTracePrefixType::STRUCT_UNPACKED:
    case VerilatedTracePrefixType::UNION_PACKED:
        printIndent(-1);
        printStr("$upscope $end\n");
        break;
    default: break;
    }
    m_prefixStack.pop_back();
    assert(!m_prefixStack.empty());  // Always one left, the constructor's initial one
}

void VerilatedVcd::declare(uint32_t code, const char* name, const char* wirep, bool array,
                           int arraynum, bool bussed, int msb, int lsb) {
    const int bits = ((msb > lsb) ? (msb - lsb) : (lsb - msb)) + 1;

    if (m_svBits.size() <= code) m_svBits.resize(code + 1, 0);
    m_svBits[code] = bits;

    const std::string hierarchicalName = m_prefixStack.back().first + name;

    const bool enabled = Super::declCode(code, hierarchicalName, bits);

    if (m_suffixes.size() <= nextCode() * VL_TRACE_SUFFIX_ENTRY_SIZE) {
        m_suffixes.resize(nextCode() * VL_TRACE_SUFFIX_ENTRY_SIZE * 2, 0);
    }

    // Keep upper bound on bytes a single signal can emit into the buffer
    m_maxSignalBytes = std::max<size_t>(m_maxSignalBytes, bits + 32);
    // Make sure write buffer is large enough, plus header
    bufferResize(m_maxSignalBytes + 1024);

    if (!enabled) return;

    // Create the VCD code and build the suffix array entry
    char vcdCode[VL_TRACE_SUFFIX_ENTRY_SIZE];
    {
        // Render the VCD code
        char* vcdCodeWritep = vcdCode;
        uint32_t codeEnc = code;
        do {
            *vcdCodeWritep++ = static_cast<char>('!' + (codeEnc % 94));
            codeEnc /= 94;
        } while (codeEnc--);
        *vcdCodeWritep = '\0';
        const size_t vcdCodeLength = vcdCodeWritep - vcdCode;
        assert(vcdCodeLength <= VL_TRACE_MAX_VCD_CODE_SIZE);
        // Build suffix array entry
        char* const entryBeginp = &m_suffixes[code * VL_TRACE_SUFFIX_ENTRY_SIZE];
        entryBeginp[0] = ' ';  // Separator
        // 1 bit values don't have a ' ' separator between value and string code
        char* entryWritep = bits == 1 ? entryBeginp : entryBeginp + 1;
        // Use memcpy as we know the size, and strcpy is flagged unsafe
        std::memcpy(entryWritep, vcdCode, vcdCodeLength);
        entryWritep += vcdCodeLength;
        // Line terminator
        *entryWritep++ = '\n';
        // Set length of suffix (used to increment write pointer)
        assert(entryWritep <= entryBeginp + VL_TRACE_SUFFIX_ENTRY_SIZE - 1);
        entryBeginp[VL_TRACE_SUFFIX_ENTRY_SIZE - 1] = static_cast<char>(entryWritep - entryBeginp);
    }

    // Assemble the declaration
    std::string decl = "$var ";
    decl += wirep;
    decl += ' ';
    decl += std::to_string(bits);
    decl += ' ';
    decl += vcdCode;
    decl += ' ';
    decl += lastWord(hierarchicalName);
    if (array) {
        decl += '[';
        decl += std::to_string(arraynum);
        decl += ']';
    }
    if (bussed) {
        decl += " [";
        decl += std::to_string(msb);
        decl += ':';
        decl += std::to_string(lsb);
        decl += ']';
    }
    decl += " $end\n";
    printIndent(0);
    printStr(decl.c_str());
}

// versions to call when the sig is not array member
void VerilatedVcd::declEvent(uint32_t code, const char* name) {
    declare(code, name, "event", false, -1, false, 0, 0);
}
void VerilatedVcd::declBit(uint32_t code, const char* name) {
    declare(code, name, "wire", false, -1, false, 0, 0);
}
void VerilatedVcd::declBus(uint32_t code, const char* name, int msb, int lsb) {
    declare(code, name, "wire", false, -1, true, msb, lsb);
}
void VerilatedVcd::declQuad(uint32_t code, const char* name, int msb, int lsb) {
    declare(code, name, "wire", false, -1, true, msb, lsb);
}
void VerilatedVcd::declWide(uint32_t code, const char* name, int msb, int lsb) {
    declare(code, name, "wire", false, -1, true, msb, lsb);
}
void VerilatedVcd::declDouble(uint32_t code, const char* name) {
    declare(code, name, "real", false, -1, false, 63, 0);
}

// versions to call when the sig is array member
void VerilatedVcd::declEventArray(uint32_t code, const char* name, int arraynum) {
    declare(code, name, "event", true, arraynum, false, 0, 0);
}
void VerilatedVcd::declBitArray(uint32_t code, const char* name, int arraynum) {
    declare(code, name, "wire", true, arraynum, false, 0, 0);
}
void VerilatedVcd::declBusArray(uint32_t code, const char* name, int arraynum, int msb, int lsb) {
    declare(code, name, "wire", true, arraynum, true, msb, lsb);
}
void VerilatedVcd::declQuadArray(uint32_t code, const char* name, int arraynum, int msb, int lsb) {
    declare(code, name, "wire", true, arraynum, true, msb, lsb);
}
void VerilatedVcd::declWideArray(uint32_t code, const char* name, int arraynum, int msb, int lsb) {
    declare(code, name, "wire", true, arraynum, true, msb, lsb);
}
void VerilatedVcd::declDoubleArray(uint32_t code, const char* name, int arraynum) {
    declare(code, name, "real", true, arraynum, false, 63, 0);
}

//=============================================================================
// Get/commit trace buffer

VerilatedVcd::Buffer* VerilatedVcd::getTraceBuffer(uint32_t /*fidx*/) {
    VerilatedVcd::Buffer* const bufp = new Buffer{*this};
    if (m_sv && !svParallel()) return bufp;
    if (m_sv) {
        // The exporter replays the stock buffer sizes from these markers
        svMark(SVCD_VLT_M_GET);
        if (m_svFreeBuffers.empty()) {
            const size_t startingSize
                = vlstd::roundUpToMultipleOf<4096>(std::max<size_t>(65536, 8 * m_svMaxRec));
            m_svFreeBuffers.emplace_back(new char[startingSize], startingSize);
        }
        const auto pair = m_svFreeBuffers.back();
        m_svFreeBuffers.pop_back();
        bufp->m_writep = bufp->m_bufp = pair.first;
        bufp->m_size = pair.second;
        bufp->m_growp = pair.first + pair.second - m_svMaxRec;
        return bufp;
    }
    if (parallel()) {
        // Note: This is called from VerilatedVcd::dump, which already holds the lock
        // If no buffer available, allocate a new one
        if (m_freeBuffers.empty()) {
            // cppcheck-suppress unreadVariable  // cppcheck bug, used below
            constexpr size_t pageSize = 4096;
            // 4 * m_maxSignalBytes, so we can reserve 2 * m_maxSignalBytes at the end for safety
            const size_t startingSize = vlstd::roundUpToMultipleOf<pageSize>(4 * m_maxSignalBytes);
            m_freeBuffers.emplace_back(new char[startingSize], startingSize);
            ++m_numBuffers;
        }
        // Grab a buffer
        const auto pair = m_freeBuffers.back();
        m_freeBuffers.pop_back();
        // Initialize
        bufp->m_writep = bufp->m_bufp = pair.first;
        bufp->m_size = pair.second;
        bufp->adjustGrowp();
    }
    // Return the buffer
    return bufp;
}

void VerilatedVcd::commitTraceBuffer(VerilatedVcd::Buffer* bufp) {
    if (m_sv) {
        if (svParallel()) {
            const size_t usedSize = bufp->m_writep - bufp->m_bufp;
            svReserve(usedSize + 8);
            std::memcpy(m_svWritep, bufp->m_bufp, usedSize);
            m_svWritep += usedSize;
            svMark(SVCD_VLT_M_COMMIT);
            m_svFreeBuffers.emplace_back(bufp->m_bufp, bufp->m_size);
        } else {
            m_svWritep = bufp->m_writep;
        }
        delete bufp;
        return;
    }
    if (parallel()) {
        // Note: This is called from VerilatedVcd::dump, which already holds the lock
        // Resize output buffer. Note, we use the full size of the trace buffer, as
        // this is a lot more stable than the actual occupancy of the trace buffer.
        // This helps us to avoid re-allocations due to small size changes.
        bufferResize(bufp->m_size);
        // Compute occupancy of buffer
        const size_t usedSize = bufp->m_writep - bufp->m_bufp;
        // Copy to output buffer
        std::memcpy(m_writep, bufp->m_bufp, usedSize);
        // Adjust write pointer
        m_writep += usedSize;
        // Flush if necessary
        bufferCheck();
        // Put buffer back on free list
        m_freeBuffers.emplace_back(bufp->m_bufp, bufp->m_size);
    } else {
        // Needs adjusting for emitTimeChange
        m_writep = bufp->m_writep;
    }
    delete bufp;
}

//=============================================================================
// Super-VCD deferred tracing
//
// The model's state is one object, the Syms (it holds the root module and
// everything the trace callbacks read).  At each dump the simulation thread
// copies it into the next slot of a shared ring and runs only the cleanup
// callbacks.  Replay workers, forked at the first dump so they share the
// generated trace code and this object's set-up, take blocks of
// consecutive ring entries.  For block b a worker primes the old-value
// store with a full trace of the entry before the block (output thrown
// away), then runs the same chg/full/const callbacks on its own copy of
// each snapshot, with pointers into the Syms rebased to the copy.  Its
// records go to segment b, so the store is the one in-process tracing
// would have made (less the parallel-buffer markers: workers trace
// sequentially).


struct VerilatedSvcdDefer final {
    svcd_ring* ringp = nullptr;
    char* symsp = nullptr;  // The live Syms object
    size_t symsBytes = 0;
    std::vector<size_t> relocs;  // Offsets of words that point into the Syms
    std::vector<VerilatedVcd::SvCb> chg, full, cnst;
    std::vector<pid_t> workers;
    uint64_t entry = 0;  // Next entry to publish
    unsigned nworkers = 0;
    uint64_t block = 0;  // Entries per block (= per segment)
    bool warned = false;
    bool streaming = true;
    VlThreadPool* poolp = nullptr;  // The model's threads, idle during dump()
    unsigned copiers = 1;  // Threads sharing each snapshot copy
    bool stats = false;  // SVCD_STATS=1: report where the dump time went
    uint64_t waitNs = 0, copyNs = 0, dumps = 0;
};

static uint64_t svcdNowNs() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<uint64_t>(ts.tv_sec) * 1000000000ULL + ts.tv_nsec;
}

// One share of a snapshot copy, run on a thread of the model's pool
struct VerilatedSvcdCopyTask final {
    void* dstp;
    const void* srcp;
    size_t bytes;
    bool streaming;
    std::atomic<int>* pendingp;
};

static size_t svcdEnvSize(const char* namep, size_t dflt) {
    const char* const envp = std::getenv(namep);
    if (!envp || !*envp) return dflt;
    const long long v = std::atoll(envp);
    return v > 0 ? static_cast<size_t>(v) : dflt;
}

static void svcdPinFromEnv() {
    const char* envp = std::getenv("SVCD_WORKER_CPUS");
    if (!envp || !*envp) return;
    cpu_set_t set;
    CPU_ZERO(&set);
    while (*envp) {
        char* endp;
        long a = std::strtol(envp, &endp, 10);
        long b = a;
        if (*endp == '-') b = std::strtol(endp + 1, &endp, 10);
        for (long c = a; c <= b && c < CPU_SETSIZE; ++c) CPU_SET(c, &set);
        envp = *endp == ',' ? endp + 1 : endp;
        if (endp == envp && *envp) break;
    }
    sched_setaffinity(0, sizeof(set), &set);
}

void VerilatedVcd::svDeferStart(const VerilatedModel* modelp, const std::vector<SvCb>& chg,
                                const std::vector<SvCb>& full, const std::vector<SvCb>& cnst,
                                VerilatedVirtualBase* poolp) {
    const char* whyp = nullptr;
    VerilatedSvcdDefer* const dp = new VerilatedSvcdDefer;
    dp->chg = chg;
    dp->full = full;
    dp->cnst = cnst;
    if (!modelp) {
        whyp = "needs exactly one model";
    } else if (svcd_model_heap_state) {
        whyp = "the model uses force/release, whose state is outside the model object";
    } else {
        // Generated models start with 'Vxxx__Syms* const vlSymsp' right after
        // the VerilatedModel base; check it against the allocation it names
        // and against every callback's user pointer.
        const size_t off = (sizeof(VerilatedModel) + alignof(void*) - 1) & ~(alignof(void*) - 1);
        char* const symsp
            = *reinterpret_cast<char* const*>(reinterpret_cast<const char*>(modelp) + off);
        const size_t bytes = symsp ? malloc_usable_size(symsp) : 0;
        dp->symsp = symsp;
        dp->symsBytes = bytes & ~static_cast<size_t>(7);
        for (const auto* listp : {&chg, &full, &cnst}) {
            for (const SvCb& cb : *listp) {
                const char* const up = static_cast<const char*>(cb.userp);
                if (!bytes || up < symsp || up >= symsp + dp->symsBytes) whyp = "model state not found";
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
        dp->nworkers = static_cast<unsigned>(svcdEnvSize("SVCD_WORKERS", ncpu > 2 ? ncpu / 2 : 1));
        const size_t budget = svcdEnvSize("SVCD_RING_MB", 512) << 20;
        const size_t perBlock = dp->symsBytes * (dp->nworkers + 1);
        dp->block = svcdEnvSize("SVCD_BLOCK", std::max<size_t>(4, std::min<size_t>(1024, budget / perBlock)));
        {
            const char* const envp = std::getenv("SVCD_STREAM");
            dp->streaming = !(envp && std::strcmp(envp, "0") == 0);
            const char* const statsp = std::getenv("SVCD_STATS");
            dp->stats = statsp && *statsp && std::strcmp(statsp, "0") != 0;
        }
        dp->poolp = static_cast<VlThreadPool*>(poolp);
        if (dp->poolp && dp->symsBytes >= (256 << 10)) {
            const size_t maxc = std::min<size_t>(64, dp->poolp->numThreads() + 1);
            dp->copiers = static_cast<unsigned>(std::min(maxc, svcdEnvSize("SVCD_COPY_THREADS", maxc)));
        }
        dp->ringp = svcd_ring_create((dp->nworkers + 1) * dp->block + 2, dp->symsBytes);
        if (!dp->ringp) whyp = "cannot map the snapshot ring";
    }
    if (whyp) {
        VL_PRINTF_MT("%%Warning: svcd: deferred tracing off (%s); tracing in-process\n", whyp);
        delete dp;
        m_svDeferWanted = false;
        svFlushPreMarks();
        svCtlOpen(true);  // In-process now, so controllable
        return;
    }
    m_svDefer = dp;
    // Workers fork now: they inherit the callbacks, the old-value store and
    // the store writer (used only to write their own segments)
    const pid_t parent = getpid();
    for (unsigned w = 0; w < dp->nworkers; ++w) {
        std::fflush(nullptr);
        const pid_t pid = fork();
        if (pid == 0) {
            // No PR_SET_PDEATHSIG: it fires when the forking thread exits,
            // and models may be traced from threads that end before close.
            // Workers see a dead producer through the ring instead.
            if (getppid() != parent) _exit(1);
            svWorkerMain(w);
        }
        if (pid > 0) {
            dp->workers.push_back(pid);
            svcd_ring_watch(dp->ringp, pid);
        }
    }
    if (dp->workers.size() != dp->nworkers) {
        // Fewer workers than blocks assume would stall; give up on all
        VL_PRINTF_MT("%%Warning: svcd: cannot fork replay workers; tracing in-process\n");
        svcd_ring_fail(dp->ringp);
        svcd_ring_reap(dp->ringp);
        svcd_ring_destroy(dp->ringp);
        delete dp;
        m_svDefer = nullptr;
        m_svDeferWanted = false;
        svFlushPreMarks();
        svCtlOpen(true);  // In-process now, so controllable
        return;
    }
}

// The snapshot goes to another core: non-temporal stores keep it out of
// this core's cache (SVCD_STREAM=0 to use memcpy)
static void svcdCopySnapshot(void* dstp, const void* srcp, size_t bytes, bool streaming) {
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

static void svcdCopyTask(void* datap, bool) {
    const VerilatedSvcdCopyTask* const tp = static_cast<const VerilatedSvcdCopyTask*>(datap);
    svcdCopySnapshot(tp->dstp, tp->srcp, tp->bytes, tp->streaming);
    tp->pendingp->fetch_sub(1, std::memory_order_release);
}

// Copy the live state into a slot, split over the pool's threads (they sit
// idle while dump() runs; the copy is memory-bound, one core can't drive it)
static void svcdCopyState(VerilatedSvcdDefer* dp, void* slotp) {
    if (dp->copiers <= 1) {
        svcdCopySnapshot(slotp, dp->symsp, dp->symsBytes, dp->streaming);
        return;
    }
    VerilatedSvcdCopyTask tasks[64];
    std::atomic<int> pending{static_cast<int>(dp->copiers - 1)};
    const size_t share = ((dp->symsBytes / dp->copiers) + 63) & ~size_t{63};
    for (unsigned i = 0; i < dp->copiers; ++i) {
        const size_t off = std::min(dp->symsBytes, i * share);
        const size_t n = i + 1 == dp->copiers ? dp->symsBytes - off : std::min(share, dp->symsBytes - off);
        tasks[i] = {static_cast<char*>(slotp) + off, dp->symsp + off, n, dp->streaming, &pending};
        if (i) dp->poolp->workerp(static_cast<int>(i - 1))->addTask(svcdCopyTask, &tasks[i]);
    }
    svcdCopySnapshot(tasks[0].dstp, tasks[0].srcp, tasks[0].bytes, tasks[0].streaming);
    while (pending.load(std::memory_order_acquire) > 0) VL_CPU_RELAX();
}

static bool svcdDeferPublish(VerilatedSvcdDefer* dp, uint32_t kind, uint32_t flags, uint64_t time,
                             uint64_t arg) {
    const uint64_t e = dp->entry++;
    const uint64_t t0 = dp->stats ? svcdNowNs() : 0;
    void* const slotp = svcd_ring_acquire(dp->ringp, e);
    const uint64_t t1 = dp->stats ? svcdNowNs() : 0;
    if (VL_UNLIKELY(!slotp)) return false;
    if (kind == SVCD_DEFER_DUMP) svcdCopyState(dp, slotp);
    if (dp->stats) {
        const uint64_t t2 = svcdNowNs();
        dp->waitNs += t1 - t0;
        dp->copyNs += t2 - t1;
        dp->dumps += kind == SVCD_DEFER_DUMP;
    }
    svcd_ring_entry hdr;
    hdr.kind = kind;
    hdr.flags = flags;
    hdr.time = time;
    hdr.arg = arg;
    // The last entry of a block is also the next block's starting state
    svcd_ring_publish(dp->ringp, e, &hdr, (e % dp->block == dp->block - 1) ? 2 : 1);
    return true;
}

// Pending markers -> header bits (and openNext's argument)
static uint32_t svcdPackMarks(std::vector<std::pair<uint32_t, uint64_t>>& marks, uint64_t& arg) {
    uint32_t bits = 0;
    int n = 0;
    for (const auto& mark : marks) {
        if (n == SVCD_DEFER_MAX_MARKS) {
            VL_PRINTF_MT("%%Warning: svcd: more than %d flush/openNext calls between dumps;"
                         " later ones dropped from the trace layout\n", SVCD_DEFER_MAX_MARKS);
            break;
        }
        bits |= (mark.first >> 8) << (8 + 4 * n++);
        if (mark.first == SVCD_DEFER_OPENNEXT) arg = mark.second;
    }
    marks.clear();
    return bits;
}

bool VerilatedVcd::svDeferDump(uint64_t timeui, bool full, bool cnst) {
    uint64_t arg = 0;
    const uint32_t marks = svcdPackMarks(m_svPreMarks, arg);
    if (svcdDeferPublish(m_svDefer, SVCD_DEFER_DUMP, (full ? 1 : 0) | (cnst ? 2 : 0) | marks, timeui,
                         arg)) {
        m_svTLast = timeui;
        return true;
    }
    svDeferAbort("a replay worker failed");
    return false;
}

// Stop deferred tracing mid-run.  Blocks the workers did not finish are
// lost; tracing goes on in-process (from a full dump) in later segments.
void VerilatedVcd::svDeferAbort(const char* whyp) {
    VerilatedSvcdDefer* const dp = m_svDefer;
    svcd_ring_fail(dp->ringp);
    svcd_ring_reap(dp->ringp);
    VL_PRINTF_MT("%%Warning: svcd: %s; dumps up to time %" PRIu64 " may be missing from %s,"
                 " tracing in-process from here\n",
                 whyp, m_svTLast, m_svDir.c_str());
    // The first block without a segment becomes a gap marker.  Later blocks
    // the workers did save are removed: each starts from the lost state.
    const uint64_t nblocks = (dp->entry + dp->block - 1) / dp->block;
    const auto segPath = [&](uint64_t seq) {
        char name[32];
        std::snprintf(name, sizeof(name), "/%06llu.seg", static_cast<unsigned long long>(seq));
        return m_svDir + name;
    };
    uint64_t gap = 0;
    while (gap < nblocks && access(segPath(gap).c_str(), F_OK) == 0) ++gap;
    for (uint64_t b = gap + 1; b < nblocks; ++b) unlink(segPath(b).c_str());
    const uint32_t tag = (static_cast<uint32_t>(SVCD_VLT_K_MARK) << 28) | SVCD_VLT_M_GAP;
    const std::vector<uint32_t> kf(nextCode(), 0);
    if (svcd_writer_save_segment(m_sv, gap, &tag, sizeof(tag), kf.data(), kf.size() * sizeof(uint32_t),
                                 m_svTLast, m_svTLast)
        != 0)
        VL_PRINTF_MT("%%Warning: svcd: cannot write the gap marker to %s\n", m_svDir.c_str());
    svcd_writer_set_seq(m_sv, gap + 1);
    svcd_ring_destroy(dp->ringp);
    delete dp;
    m_svDefer = nullptr;
    m_svDeferWanted = false;
}

// Queue a marker for the next entry (CLOSE publishes the final entry)
void VerilatedVcd::svDeferMark(uint32_t kind, uint64_t arg) {
    if (kind != SVCD_DEFER_CLOSE) {
        // A flush right after a flush writes nothing
        if (kind == SVCD_DEFER_FLUSH && !m_svPreMarks.empty()
            && m_svPreMarks.back().first == SVCD_DEFER_FLUSH)
            return;
        m_svPreMarks.emplace_back(kind, arg);
        return;
    }
    uint64_t parg = 0;
    const uint32_t marks = svcdPackMarks(m_svPreMarks, parg);
    if (svcdDeferPublish(m_svDefer, SVCD_DEFER_CLOSE, marks, m_svTLast, parg)) return;
    // Workers failed: the pending markers are lost with their blocks
    svDeferAbort("a replay worker failed");
    svMark(SVCD_VLT_M_CLOSE);
}

void VerilatedVcd::svFlushPreMarks() {
    for (const auto& mark : m_svPreMarks) {
        if (mark.first == SVCD_DEFER_FLUSH) svMark(SVCD_VLT_M_FLUSH);
        if (mark.first == SVCD_DEFER_OPENNEXT) {
            const uint32_t inc = static_cast<uint32_t>(mark.second);
            svMark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
        }
    }
    m_svPreMarks.clear();
}

bool VerilatedVcd::svDeferFinish() {
    VerilatedSvcdDefer* const dp = m_svDefer;
    svcd_ring_close(dp->ringp, dp->entry);
    const uint64_t t0 = svcdNowNs();
    bool ok = !svcd_ring_failed(dp->ringp);
    if (svcd_ring_reap(dp->ringp) != 0) ok = false;
    if (dp->stats) {
        VL_PRINTF_MT("svcd: %" PRIu64 " dumps of %zu bytes, %u workers, %" PRIu64 " per block, %u copiers;"
                     " waiting for slots %.3f s, copying %.3f s (%.2f GB/s), waiting for workers at close %.3f s\n",
                     dp->dumps, dp->symsBytes, dp->nworkers, dp->block, dp->copiers, dp->waitNs * 1e-9,
                     dp->copyNs * 1e-9, dp->copyNs ? double(dp->dumps) * dp->symsBytes / dp->copyNs : 0.0,
                     (svcdNowNs() - t0) * 1e-9);
    }
    svcd_ring_destroy(dp->ringp);
    delete dp;
    m_svDefer = nullptr;
    return ok;
}

void VerilatedVcd::svWorkerMain(unsigned worker) {
    svcdPinFromEnv();
    VerilatedSvcdDefer* const dp = m_svDefer;
    m_svWorker = true;
    m_svPrivCap = std::max<size_t>(1 << 20, 4 * m_svMaxRec);
    m_svPrivBufp = static_cast<char*>(std::malloc(m_svPrivCap));
    char* const curp = static_cast<char*>(std::aligned_alloc(64, (dp->symsBytes + 63) & ~size_t{63}));
    if (!m_svPrivBufp || !curp) {
        svcd_ring_fail(dp->ringp);
        _exit(1);
    }
    // Entry e's state, with its internal pointers rebased.  An entry only
    // this worker reads is used in place in the ring (released when done);
    // the last entry of a block is also read by the next block's worker, so
    // that one is copied out first.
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
        if (hdr.kind != SVCD_DEFER_DUMP) {  // CLOSE: no state; nothing follows it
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
        const uintptr_t delta = reinterpret_cast<uintptr_t>(basep) - reinterpret_cast<uintptr_t>(dp->symsp);
        for (const size_t o : dp->relocs) {
            uintptr_t v;
            std::memcpy(&v, basep + o, 8);
            v += delta;
            std::memcpy(basep + o, &v, 8);
        }
        return true;
    };
    const auto run = [&](const std::vector<SvCb>& cbs) {
        for (const SvCb& cb : cbs) {
            Buffer* const bufp = getTraceBuffer(cb.fidx);
            cb.fn(basep + (static_cast<char*>(cb.userp) - dp->symsp), bufp);
            commitTraceBuffer(bufp);
        }
    };
    // Test hook: the worker for block N dies (checks the fallback path)
    const char* const failp = std::getenv("SVCD_TEST_WORKER_FAIL");
    const long long failAt = failp && *failp ? std::atoll(failp) : -1;
    for (uint64_t b = worker;; b += dp->nworkers) {
        if (VL_UNLIKELY(failAt >= 0 && b == static_cast<uint64_t>(failAt))) _exit(3);
        const uint64_t e0 = b * dp->block;
        svcd_ring_entry hdr;
        m_svWritep = m_svPrivBufp;
        m_svGrowp = m_svPrivBufp + m_svPrivCap - m_svMaxRec;
        if (b > 0) {
            if (!take(e0 - 1, hdr, true)) break;
            // Prime the old values (the records are dropped): constants are
            // written only by the const callbacks, at the first dump
            run(dp->cnst);
            run(dp->full);
            m_svWritep = m_svPrivBufp;
        }
        uint64_t t0 = 0, t1 = 0;
        bool any = false, ended = false;
        for (uint64_t e = e0; e < e0 + dp->block; ++e) {
            if (!take(e, hdr)) {
                ended = true;
                break;
            }
            for (int m = 0; m < SVCD_DEFER_MAX_MARKS; ++m) {
                const uint32_t mark = ((hdr.flags >> (8 + 4 * m)) & 15) << 8;
                if (mark == SVCD_DEFER_FLUSH) svMark(SVCD_VLT_M_FLUSH);
                if (mark == SVCD_DEFER_OPENNEXT) {
                    const uint32_t inc = static_cast<uint32_t>(hdr.arg);
                    svMark(SVCD_VLT_M_OPENNEXT, &inc, sizeof(inc));
                }
                if (!mark) break;
            }
            switch (hdr.kind) {
            case SVCD_DEFER_DUMP: {
                const bool full = hdr.flags & 1;
                svMark(full ? SVCD_VLT_M_TIME_FULL : SVCD_VLT_M_TIME_CHG, &hdr.time, sizeof(hdr.time));
                if (!any) t0 = hdr.time;
                any = true;
                t1 = hdr.time;
                run(full ? dp->full : dp->chg);
                if (hdr.flags & 2) run(dp->cnst);
                break;
            }
            case SVCD_DEFER_CLOSE:
                svMark(SVCD_VLT_M_CLOSE);
                if (!any) t0 = t1 = hdr.time;  // A segment holding only the close
                break;
            default: break;
            }
        }
        done();
        if (m_svWritep != m_svPrivBufp
            && svcd_writer_save_segment(m_sv, b, m_svPrivBufp, m_svWritep - m_svPrivBufp,
                                        m_sigs_oldvalp, nextCode() * sizeof(uint32_t), t0, t1)
                   != 0) {
            svcd_ring_fail(dp->ringp);
            _exit(1);
        }
        if (ended) break;
    }
    _exit(0);
}

//=============================================================================
// Super-VCD (libsvcd) implementation

bool VerilatedVcd::svWanted() const {
    if (!m_fileNewed || m_rolloverSize) return false;
    if (m_filename.empty() || m_filename[0] == '|') return false;
    const char* const envp = std::getenv("SVCD");
    return !(envp && envp[0] == '0' && envp[1] == '\0');
}

static std::string svcdStoreName(const std::string& filename) {
    const char* const envp = std::getenv("SVCD_DIR");
    if (envp && *envp) return envp;
    const size_t n = filename.size();
    if (n > 4 && filename.compare(n - 4, 4, ".vcd") == 0) return filename.substr(0, n - 4) + ".svcd";
    return filename + ".svcd";
}

bool VerilatedVcd::svStart(const std::string& flushed) {
    if (nextCode() > SVCD_VLT_CODE_MAX) return false;
    m_svDir = svcdStoreName(m_filename);
    char err[512] = "";
    svcd_writer* const writerp = svcd_writer_open(m_svDir.c_str(), nullptr, err, sizeof(err));
    if (!writerp) {
        VL_PRINTF_MT("%%Warning: %s; writing plain VCD\n", err);
        return false;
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
    put(SVCD_VLT_S_FILENAME, m_filename.data(), m_filename.size());
    put(SVCD_VLT_S_FLUSHED, flushed.data(), flushed.size());
    put(SVCD_VLT_S_PENDING, m_wrBufp, m_writep - m_wrBufp);
    svcd_vlt_state st;
    std::memset(&st, 0, sizeof(st));
    st.chunk = m_wrChunkSize;
    st.wrote = m_wroteBytes;
    st.max_signal_bytes = m_maxSignalBytes;
    st.next_code = nextCode();
    put(SVCD_VLT_S_STATE, &st, sizeof(st));
    put(SVCD_VLT_S_SUFFIXES, m_suffixes.data(), m_suffixes.size());
    m_svBits.resize(nextCode(), 0);
    put(SVCD_VLT_S_BITS, m_svBits.data(), m_svBits.size() * sizeof(uint32_t));
    const std::string info = std::string{"VerilatedVcd Super-VCD drop-in; Verilator "}
                             + Verilated::productVersion();
    put(SVCD_VLT_S_INFO, info.data(), info.size());
    // The store unit: the time resolution, as the control channel's
    // (svCtlOpen).  Outside the units a store can have the schema says
    // "not declared".  The Verilator dialect never sets a segment time.
    svcd_writer_set_unit(writerp, 1, static_cast<int32_t>(std::lround(std::log10(timeRes()))));
    if (svcd_writer_put_schema(writerp, SVCD_VLT_DIALECT, blob.data(), blob.size()) != 0) {
        VL_PRINTF_MT("%%Warning: svcd: cannot write %s/schema; writing plain VCD\n",
                     m_svDir.c_str());
        svcd_writer_close(writerp, nullptr, 0);
        return false;
    }
    m_sv = writerp;
    {
        const char* const deferp = std::getenv("SVCD_DEFER");
        m_svDeferWanted = deferp && *deferp && std::strcmp(deferp, "0") != 0;
    }
    m_svWorker = false;
    m_svPreMarks.clear();
    m_svSegBytes = svcd_writer_segment_bytes(writerp);
    m_svMaxRec = 32 + m_maxSignalBytes / 8 + sizeof(EData);
    m_svWritep = svcd_writer_log_begin(writerp);
    m_svGrowp = svcd_writer_log_limit(writerp) - m_svMaxRec;
    m_svAny = false;
    m_svCtl = nullptr;
    svCtlOpen();
    // The text buffer's contents now live in the schema
    m_writep = m_wrBufp;
    m_wrTimeBeginp = nullptr;
    m_wrTimeEndp = nullptr;
    return true;
}

char* VerilatedVcd::svGrowLog(char* writep, size_t need) {
    if (m_svWorker) {
        const size_t used = writep - m_svPrivBufp;
        const size_t cap = std::max(m_svPrivCap * 2, used + need + 2 * m_svMaxRec);
        char* const newp = static_cast<char*>(std::realloc(m_svPrivBufp, cap));
        if (!newp) std::abort();
        m_svPrivBufp = newp;
        m_svPrivCap = cap;
        m_svGrowp = newp + cap - m_svMaxRec;
        return newp + used;
    }
    char* const wp = svcd_writer_grow(m_sv, writep, need + m_svMaxRec);
    m_svGrowp = svcd_writer_log_limit(m_sv) - m_svMaxRec;
    return wp;
}

void VerilatedVcd::svMark(uint32_t id) {
    svReserve(4);
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_MARK, id);
    std::memcpy(m_svWritep, &tag, 4);
    m_svWritep += 4;
}

void VerilatedVcd::svMark(uint32_t id, const void* payloadp, size_t size) {
    svReserve(4 + size);
    const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_MARK, id);
    std::memcpy(m_svWritep, &tag, 4);
    std::memcpy(m_svWritep + 4, payloadp, size);
    m_svWritep += 4 + size;
}

void VerilatedVcd::svSeal() {
    if (m_svWritep == svcd_writer_log_begin(m_sv)) return;
    // The keyframe is the oldval store: every signal's value at the end of
    // this log.  The saver child reads it from its own copy after fork.
    svcd_writer_seal(m_sv, m_svWritep, m_svTFirst, m_svTLast, m_sigs_oldvalp,
                     m_sigs_oldvalp ? nextCode() * sizeof(uint32_t) : 0);
    m_svWritep = svcd_writer_log_begin(m_sv);
    m_svGrowp = svcd_writer_log_limit(m_sv) - m_svMaxRec;
    m_svAny = false;
}

// The control channel, for in-process tracing only: deferred dumps sit in
// replay workers' blocks, so "paused at T" could not be honoured
// (fallback: deferred tracing fell back to in-process mid-run; the run was
// started as not controllable, so SVCD_PAUSE must not stop it now)
void VerilatedVcd::svCtlOpen(bool fallback) {
    if (!m_sv || m_svCtl || m_svDeferWanted || m_svWorker) return;
    svcd_ctl_opts o;
    std::memset(&o, 0, sizeof(o));
    if (fallback) o.flags = SVCD_CTL_OPT_NO_ENV;
    o.time_mul = 1;
    o.time_exp = static_cast<int32_t>(std::lround(std::log10(timeRes())));
    o.nunits = 0;
    o.caps = SVCD_CTL_CAP_PAUSE | SVCD_CTL_CAP_STEP | SVCD_CTL_CAP_UNTIL | SVCD_CTL_CAP_SEAL
             | SVCD_CTL_CAP_STOP;
    if (svcd_writer_ctl_open(m_sv, &o) == 0) m_svCtl = svcd_writer_ctl_poll(m_sv);
}

static int svcdStoppedCb(void* contextp) {
    return static_cast<VerilatedContext*>(contextp)->gotFinish();
}

// After a dump whose end found the channel pending, without m_mutex (the
// thread was marked in hold under it, so close() cannot free the writer
// before hold sees it closing).  May block while the run is paused.
// writerp is m_sv as svCtlDue read it under the lock: m_sv itself is not
// read here (close() clears it, even with this thread late, after its wait).
void VerilatedVcd::svGate(svcd_writer* writerp, uint64_t t, VerilatedContext* contextp) {
    if (!contextp) contextp = Verilated::threadContextp();
    for (;;) {
        const int r = svcd_writer_ctl_hold(writerp, t, SVCD_T_UNKNOWN, svcdStoppedCb, contextp);
        if (r == SVCD_HOLD_SEAL) {
            const VerilatedLockGuard lock{m_mutex};
            if (!isOpen() || m_sv != writerp) return;  // Closed meanwhile
            svSeal();  // Nothing to do on an empty log
            svcd_writer_ctl_enter(m_sv);
            continue;
        }
        // STOP is returned again at every dump until the run ends
        if (r == SVCD_HOLD_STOP) contextp->gotFinish(true);
        return;  // GO, STOP, GONE (the writer may be freed: touch nothing of it)
    }
}

void VerilatedVcd::svFinish() {
    char err[512] = "";
    if (m_svDefer) {
        svDeferMark(SVCD_DEFER_CLOSE, 0);  // On failure this aborts and logs CLOSE in-process
        if (m_svDefer) {
            if (!svDeferFinish()) VL_PRINTF_MT("%%Warning: svcd: replay failed; %s is incomplete\n", m_svDir.c_str());
        } else {
            svSeal();
        }
    } else {
        svFlushPreMarks();
        svMark(SVCD_VLT_M_CLOSE);
        svSeal();
    }
    m_svDeferWanted = false;
    m_svCtl = nullptr;  // In the writer: gone with it
    if (svcd_writer_close(m_sv, err, sizeof(err)) != 0) VL_PRINTF_MT("%%Warning: %s\n", err);
    m_sv = nullptr;
    m_isOpen = false;
    const char* const envp = std::getenv("SVCD_VCD");
    if (envp && *envp && std::strcmp(envp, "0") != 0) {
        err[0] = '\0';
        svcd_store* const storep = svcd_store_open(m_svDir.c_str(), err, sizeof(err));
        if (!storep || svcd_vlt_export_vcd(storep, nullptr, err, sizeof(err)) != 0)
            VL_PRINTF_MT("%%Warning: svcd export of %s failed: %s\n", m_svDir.c_str(), err);
        svcd_store_close(storep);
    }
}

void VerilatedVcdBuffer::svGrow() {
    if (m_owner.svParallel()) {
        const size_t usedSize = m_writep - m_bufp;
        m_size *= 2;
        char* const newBufp = new char[m_size];
        std::memcpy(newBufp, m_bufp, usedSize);
        delete[] m_bufp;
        m_bufp = newBufp;
        m_writep = m_bufp + usedSize;
        m_growp = m_bufp + m_size - m_owner.m_svMaxRec;
    } else {
        m_writep = m_owner.svGrowLog(m_writep, m_owner.m_svMaxRec);
        m_growp = m_owner.m_svGrowp;
    }
}

//=============================================================================
// VerilatedVcdBuffer implementation

//=============================================================================
// Trace rendering primitives

static void VerilatedVcdCCopyAndAppendNewLine(char* writep,
                                              const char* suffixp) VL_ATTR_NO_SANITIZE_ALIGN;

static void VerilatedVcdCCopyAndAppendNewLine(char* writep, const char* suffixp) {
    // Copy the whole suffix (this avoid having hard to predict branches which
    // helps a lot). Note: The maximum length of the suffix is
    // VL_TRACE_MAX_VCD_CODE_SIZE + 2 == 7, but we unroll this here for speed.
#ifdef VL_X86_64
    // Copy the whole 8 bytes in one go, this works on little-endian machines
    // supporting unaligned stores.
    *reinterpret_cast<uint64_t*>(writep) = *reinterpret_cast<const uint64_t*>(suffixp);
#else
    // Portable variant
    writep[0] = suffixp[0];
    writep[1] = suffixp[1];
    writep[2] = suffixp[2];
    writep[3] = suffixp[3];
    writep[4] = suffixp[4];
    writep[5] = suffixp[5];
    writep[6] = '\n';  // The 6th index is always '\n' if it's relevant, no need to fetch it.
#endif
}

void VerilatedVcdBuffer::finishLine(uint32_t code, char* writep) {
    const char* const suffixp = m_suffixes + code * VL_TRACE_SUFFIX_ENTRY_SIZE;
    VL_DEBUG_IFDEF(assert(suffixp[0]););
    VerilatedVcdCCopyAndAppendNewLine(writep, suffixp);

    // Now write back the write pointer incremented by the actual size of the
    // suffix, which was stored in the last byte of the suffix buffer entry.
    m_writep = writep + suffixp[VL_TRACE_SUFFIX_ENTRY_SIZE - 1];

    if (m_owner.parallel()) {
        // Double the size of the buffer if necessary
        if (VL_UNLIKELY(m_writep >= m_growp)) {
            // Compute occupied size of current buffer
            const size_t usedSize = m_writep - m_bufp;
            // We are always doubling the size
            m_size *= 2;
            // Allocate the new buffer
            char* const newBufp = new char[m_size];
            // Copy from current buffer to new buffer
            std::memcpy(newBufp, m_bufp, usedSize);
            // Delete current buffer
            delete[] m_bufp;
            // Make new buffer the current buffer
            m_bufp = newBufp;
            // Adjust write pointer
            m_writep = m_bufp + usedSize;
            // Adjust resize limit
            adjustGrowp();
        }
    } else {
        // Flush the write buffer if there's not enough space left for new information
        // We only call this once per vector, so we need enough slop for a very wide "b###" line
        if (VL_UNLIKELY(m_writep > m_wrFlushp)) {
            m_owner.m_writep = m_writep;
            m_owner.bufferFlush();
            m_writep = m_owner.m_writep;
        }
    }
}

//=============================================================================
// emit* trace routines

// Note: emit* are only ever called from one place (full* in
// verilated_trace_imp.h, which is included in this file at the top),
// so always inline them.

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitEvent(uint32_t code) {
    if (m_sv) {
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_EV, code);
        std::memcpy(m_writep, &tag, 4);
        svFinish(m_writep + 4);
        return;
    }
    // Don't prefetch suffix as it's a bit too late;
    char* wp = m_writep;
    *wp++ = '1';
    finishLine(code, wp);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitBit(uint32_t code, CData newval) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_BIT, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 1);
        svFinish(wp + 4 + 1);
        return;
    }
    // Don't prefetch suffix as it's a bit too late;
    char* wp = m_writep;
    *wp++ = '0' | static_cast<char>(newval);
    finishLine(code, wp);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitCData(uint32_t code, CData newval, int bits) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_C, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 1);
        svFinish(wp + 4 + 1);
        return;
    }
    char* wp = m_writep;
    *wp++ = 'b';
    cvtCDataToStr(wp, newval << (VL_BYTESIZE - bits));
    finishLine(code, wp + bits);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitSData(uint32_t code, SData newval, int bits) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_S, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 2);
        svFinish(wp + 4 + 2);
        return;
    }
    char* wp = m_writep;
    *wp++ = 'b';
    cvtSDataToStr(wp, newval << (VL_SHORTSIZE - bits));
    finishLine(code, wp + bits);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitIData(uint32_t code, IData newval, int bits) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_I, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 4);
        svFinish(wp + 4 + 4);
        return;
    }
    char* wp = m_writep;
    *wp++ = 'b';
    cvtIDataToStr(wp, newval << (VL_IDATASIZE - bits));
    finishLine(code, wp + bits);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitQData(uint32_t code, QData newval, int bits) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_Q, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 8);
        svFinish(wp + 4 + 8);
        return;
    }
    char* wp = m_writep;
    *wp++ = 'b';
    cvtQDataToStr(wp, newval << (VL_QUADSIZE - bits));
    finishLine(code, wp + bits);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitWData(uint32_t code, WDataInP newval, int bits) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_W, code);
        const size_t size = VL_WORDS_I(bits) * sizeof(EData);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, newval.datap(), size);
        svFinish(wp + 4 + size);
        return;
    }
    int words = VL_WORDS_I(bits);
    char* wp = m_writep;
    *wp++ = 'b';
    // Handle the most significant word
    const int bitsInMSW = VL_BITBIT_E(bits) ? VL_BITBIT_E(bits) : VL_EDATASIZE;
    cvtEDataToStr(wp, newval[--words] << (VL_EDATASIZE - bitsInMSW));
    wp += bitsInMSW;
    // Handle the remaining words
    while (words > 0) {
        cvtEDataToStr(wp, newval[--words]);
        wp += VL_EDATASIZE;
    }
    finishLine(code, wp);
}

VL_ATTR_ALWINLINE
void VerilatedVcdBuffer::emitDouble(uint32_t code, double newval) {
    if (m_sv) {
        char* const wp = m_writep;
        const uint32_t tag = SVCD_VLT_TAG(SVCD_VLT_K_D, code);
        std::memcpy(wp, &tag, 4);
        std::memcpy(wp + 4, &newval, 8);
        svFinish(wp + 4 + 8);
        return;
    }
    char* wp = m_writep;
    // Buffer can't overflow before VL_SNPRINTF; we sized during declaration
    (void)VL_SNPRINTF(wp, m_maxSignalBytes, "r%.16g", newval);
    wp += std::strlen(wp);
    finishLine(code, wp);
}
