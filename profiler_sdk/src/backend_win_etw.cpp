#include "prof_backend.h"

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <TraceLoggingProvider.h>

// TraceLogging 的 opcode 取值遵循 ETW 约定：1=START, 2=STOP。
// （方案中的 WINEVENT_OPCODE_START/STOP 并非 Windows SDK 中的实际常量名。）
#ifndef PROF_ETW_OPCODE_START
#define PROF_ETW_OPCODE_START 1
#endif
#ifndef PROF_ETW_OPCODE_STOP
#define PROF_ETW_OPCODE_STOP 2
#endif

// 固定 Provider GUID: {8E9F1A2B-1111-2222-3333-444455556666}
// 远端 Tauri/wpr 录制器可按此 GUID 订阅，不随进程变化。
TRACELOGGING_DEFINE_PROVIDER(
    g_perfMarkProvider,
    "PerfMark",
    (0x8E9F1A2B, 0x1111, 0x2222, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x66, 0x66));

namespace prof {
namespace detail {

void PlatformInit(const char* /*app_name*/) {
    TraceLoggingRegister(g_perfMarkProvider);
}

void PlatformShutdown() {
    TraceLoggingUnregister(g_perfMarkProvider);
}

void PlatformBeginSyncSpan(const char* category, const char* name) {
    TraceLoggingWrite(
        g_perfMarkProvider,
        "Span",
        TraceLoggingOpcode(PROF_ETW_OPCODE_START),
        TraceLoggingString(category, "Cat"),
        TraceLoggingString(name, "Name"));
}

void PlatformEndSyncSpan() {
    TraceLoggingWrite(
        g_perfMarkProvider,
        "Span",
        TraceLoggingOpcode(PROF_ETW_OPCODE_STOP));
}

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    TraceLoggingWrite(
        g_perfMarkProvider,
        "AsyncSpan",
        TraceLoggingOpcode(PROF_ETW_OPCODE_START),
        TraceLoggingString(category, "Cat"),
        TraceLoggingString(name, "Name"),
        TraceLoggingUInt64(cookie, "Cookie"));
}

void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    TraceLoggingWrite(
        g_perfMarkProvider,
        "AsyncSpan",
        TraceLoggingOpcode(PROF_ETW_OPCODE_STOP),
        TraceLoggingString(category, "Cat"),
        TraceLoggingString(name, "Name"),
        TraceLoggingUInt64(cookie, "Cookie"));
}

void PlatformEmitCounter(const char* category, const char* name, int64_t value) {
    TraceLoggingWrite(
        g_perfMarkProvider,
        "Counter",
        TraceLoggingString(category, "Cat"),
        TraceLoggingString(name, "Name"),
        TraceLoggingInt64(value, "Value"));
}

}  // namespace detail
}  // namespace prof
