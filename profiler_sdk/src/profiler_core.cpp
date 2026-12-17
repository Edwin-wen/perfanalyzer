#include "profiler_sdk.h"
#include "prof_backend.h"

#include <mutex>
#include <string>

namespace prof {

// 全局原子开关：未开启时所有对外打点接口只做一次原子读取即返回。
std::atomic<bool> g_enabled{false};

namespace {

std::mutex g_lifecycleMutex;
bool g_initialized = false;
std::string g_appName;

inline const char* SafeStr(const char* s) noexcept {
    return s ? s : "";
}

}  // namespace

void Init(const char* app_name) {
    std::lock_guard<std::mutex> lock(g_lifecycleMutex);
    if (g_initialized) {
        g_enabled.store(true, std::memory_order_release);
        return;
    }
    g_appName = SafeStr(app_name);
    detail::PlatformInit(g_appName.c_str());
    g_initialized = true;
    g_enabled.store(true, std::memory_order_release);
}

void Shutdown() {
    std::lock_guard<std::mutex> lock(g_lifecycleMutex);
    // 先关闭开关，保证后续打点不再进入后端。
    g_enabled.store(false, std::memory_order_release);
    if (!g_initialized) {
        return;
    }
    detail::PlatformShutdown();
    g_initialized = false;
    g_appName.clear();
}

void SetEnabled(bool enabled) {
    if (!enabled) {
        g_enabled.store(false, std::memory_order_release);
        return;
    }
    std::lock_guard<std::mutex> lock(g_lifecycleMutex);
    if (!g_initialized) {
        return;
    }
    g_enabled.store(true, std::memory_order_release);
}

void BeginSyncSpan(const char* category, const char* name) {
    if (!IsEnabled()) {
        return;
    }
    detail::PlatformBeginSyncSpan(SafeStr(category), SafeStr(name));
}

void EndSyncSpan() {
    if (!IsEnabled()) {
        return;
    }
    detail::PlatformEndSyncSpan();
}

void BeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    if (!IsEnabled()) {
        return;
    }
    detail::PlatformBeginAsyncSpan(SafeStr(category), SafeStr(name), cookie);
}

void EndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    if (!IsEnabled()) {
        return;
    }
    detail::PlatformEndAsyncSpan(SafeStr(category), SafeStr(name), cookie);
}

void EmitCounter(const char* category, const char* name, int64_t value) {
    if (!IsEnabled()) {
        return;
    }
    detail::PlatformEmitCounter(SafeStr(category), SafeStr(name), value);
}

}  // namespace prof
