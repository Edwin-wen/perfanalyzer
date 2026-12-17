#include "prof_backend.h"

#include <cstdarg>
#include <cstdio>
#include <stdint.h>

// HarmonyOS NDK: 运行时头文件由 SDK 提供；若使用自定义工具链缺少该头文件，
// 则回退到与 hitrace/trace.h 完全一致的原型声明（最终链接 libhitrace_ndk.z.so）。
#if defined(__has_include)
#if __has_include(<hitrace/trace.h>)
#include <hitrace/trace.h>
#define PROF_SDK_HAVE_HITRACE_HEADER 1
#endif
#endif

#if !defined(PROF_SDK_HAVE_HITRACE_HEADER)
extern "C" {
void OH_HiTrace_StartTrace(const char* name);
void OH_HiTrace_FinishTrace(void);
void OH_HiTrace_StartAsyncTrace(const char* name, int32_t taskId);
void OH_HiTrace_FinishAsyncTrace(const char* name, int32_t taskId);
void OH_HiTrace_CountTrace(const char* name, int64_t count);
}
#endif

namespace {

void FormatSpanName(char* buf, size_t size, const char* category, const char* name) {
    std::snprintf(buf, size, "[%s] %s",
                  category ? category : "",
                  name ? name : "");
}

}  // namespace

namespace prof {
namespace detail {

void PlatformInit(const char* /*app_name*/) {}

void PlatformShutdown() {}

void PlatformBeginSyncSpan(const char* category, const char* name) {
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    OH_HiTrace_StartTrace(buf);
}

void PlatformEndSyncSpan() {
    OH_HiTrace_FinishTrace();
}

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    OH_HiTrace_StartAsyncTrace(buf, static_cast<int32_t>(cookie));
}

void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    OH_HiTrace_FinishAsyncTrace(buf, static_cast<int32_t>(cookie));
}

void PlatformEmitCounter(const char* /*category*/, const char* name, int64_t value) {
    OH_HiTrace_CountTrace(name ? name : "", value);
}

}  // namespace detail
}  // namespace prof
