#include "prof_backend.h"

#include <os/log.h>
#include <os/signpost.h>

#include <cstring>

namespace {

// signpost 的 subsystem/category。subsystem 取 Init 传入的 app_name，
// 未提供时退回方案中的 "com.company.app"。
os_log_t g_signpostLog = nullptr;

os_log_t SignpostLog() {
    return g_signpostLog ? g_signpostLog : OS_LOG_DEFAULT;
}

// 异步区间用 cookie 作为 signpost id；0 是 NULL id，映射为 1。
os_signpost_id_t AsyncSignpostId(uint64_t cookie) {
    return static_cast<os_signpost_id_t>(cookie ? cookie : 1);
}

// 同步区间的 category/name 需在 end 时与 begin 完全一致才能配对，
// 用线程局部固定栈保存（不堆分配），支持嵌套。
struct SyncSpanEntry {
    char category[64];
    char name[192];
};
constexpr int kMaxSyncDepth = 64;
thread_local SyncSpanEntry g_syncStack[kMaxSyncDepth];
thread_local int g_syncDepth = 0;

void CopyStr(char* dst, size_t size, const char* src) {
    if (size == 0) {
        return;
    }
    if (!src) {
        dst[0] = '\0';
        return;
    }
    const size_t n = std::strlen(src);
    const size_t copy = n < size - 1 ? n : size - 1;
    std::memcpy(dst, src, copy);
    dst[copy] = '\0';
}

}  // namespace

namespace prof {
namespace detail {

void PlatformInit(const char* app_name) {
    if (g_signpostLog) {
        return;
    }
    const char* subsystem = (app_name && app_name[0]) ? app_name : "com.company.app";
    g_signpostLog = os_log_create(subsystem, "PointsOfInterest");
}

void PlatformShutdown() {
    // os_log_t 可安全复用；保留到进程结束，避免仍持有 signpost id 的在途区间悬空。
}

void PlatformBeginSyncSpan(const char* category, const char* name) {
    if (g_syncDepth >= kMaxSyncDepth) {
        return;  // 超出深度后不发出 begin，保证 end 配对
    }
    SyncSpanEntry& e = g_syncStack[g_syncDepth++];
    CopyStr(e.category, sizeof(e.category), category);
    CopyStr(e.name, sizeof(e.name), name);
    os_signpost_interval_begin(
        SignpostLog(),
        OS_SIGNPOST_ID_EXCLUSIVE,
        "Span",
        "%{public}s:%{public}s",
        e.category,
        e.name);
}

void PlatformEndSyncSpan() {
    if (g_syncDepth <= 0) {
        return;
    }
    const SyncSpanEntry& e = g_syncStack[--g_syncDepth];
    os_signpost_interval_end(
        SignpostLog(),
        OS_SIGNPOST_ID_EXCLUSIVE,
        "Span",
        "%{public}s:%{public}s",
        e.category,
        e.name);
}

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    os_signpost_interval_begin(
        SignpostLog(),
        AsyncSignpostId(cookie),
        "AsyncSpan",
        "%{public}s:%{public}s",
        category,
        name);
}

void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    os_signpost_interval_end(
        SignpostLog(),
        AsyncSignpostId(cookie),
        "AsyncSpan",
        "%{public}s:%{public}s",
        category,
        name);
}

void PlatformEmitCounter(const char* category, const char* name, int64_t value) {
    os_signpost_event_emit(
        SignpostLog(),
        OS_SIGNPOST_ID_EXCLUSIVE,
        "Counter",
        "%{public}s:%{public}s=%lld",
        category,
        name,
        static_cast<long long>(value));
}

}  // namespace detail
}  // namespace prof
