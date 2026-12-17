#include "prof_backend.h"

#include <atomic>
#include <cstdio>
#include <dlfcn.h>
#include <fcntl.h>
#include <unistd.h>

namespace {

using ATraceBeginSectionFn = void (*)(const char*);
using ATraceEndSectionFn = void (*)(void);
using ATraceIsEnabledFn = bool (*)(void);
using ATraceBeginAsyncSectionFn = void (*)(const char*, int32_t);
using ATraceEndAsyncSectionFn = void (*)(const char*, int32_t);

std::atomic<ATraceBeginSectionFn> g_beginSection{nullptr};
std::atomic<ATraceEndSectionFn> g_endSection{nullptr};
std::atomic<ATraceBeginAsyncSectionFn> g_beginAsyncSection{nullptr};
std::atomic<ATraceEndAsyncSectionFn> g_endAsyncSection{nullptr};

template <typename Fn>
Fn LoadSym(void* lib, const char* symbol) {
    return reinterpret_cast<Fn>(::dlsym(lib, symbol));
}

void FormatSpanName(char* buf, size_t size, const char* category, const char* name) {
    // 与方案约定一致：格式化字符串为 "[category] name"
    std::snprintf(buf, size, "[%s] %s",
                  category ? category : "",
                  name ? name : "");
}

int OpenTraceMarker() {
    const char* const paths[] = {
        "/sys/kernel/tracing/trace_marker",
        "/sys/kernel/debug/tracing/trace_marker",
    };
    for (const char* path : paths) {
        int fd = ::open(path, O_WRONLY | O_CLOEXEC);
        if (fd >= 0) {
            return fd;
        }
    }
    return -1;
}

void WriteTraceMarker(const char* data, size_t len) {
    int fd = OpenTraceMarker();
    if (fd < 0) {
        return;
    }
    const ssize_t written = ::write(fd, data, len);
    (void)written;
    ::close(fd);
}

}  // namespace

namespace prof {
namespace detail {

void PlatformInit(const char* /*app_name*/) {
    // 运行时动态加载，不依赖 NDK ATrace 头文件，兼容所有 API Level。
    void* lib = ::dlopen("libandroid.so", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
        return;
    }

    ATraceBeginSectionFn begin = LoadSym<ATraceBeginSectionFn>(lib, "ATrace_beginSection");
    ATraceEndSectionFn end = LoadSym<ATraceEndSectionFn>(lib, "ATrace_endSection");
    if (!begin || !end) {
        return;
    }

    // Async 接口较新（API 29+），存在则启用，不存在则 Async 打点静默跳过。
    g_beginAsyncSection.store(
        LoadSym<ATraceBeginAsyncSectionFn>(lib, "ATrace_beginAsyncSection"),
        std::memory_order_release);
    g_endAsyncSection.store(
        LoadSym<ATraceEndAsyncSectionFn>(lib, "ATrace_endAsyncSection"),
        std::memory_order_release);
    g_beginSection.store(begin, std::memory_order_release);
    g_endSection.store(end, std::memory_order_release);
    // 不 dlclose(lib)：已保存的函数指针需要在整个进程生命周期内保持有效。
}

void PlatformShutdown() {
    g_beginSection.store(nullptr, std::memory_order_release);
    g_endSection.store(nullptr, std::memory_order_release);
    g_beginAsyncSection.store(nullptr, std::memory_order_release);
    g_endAsyncSection.store(nullptr, std::memory_order_release);
}

void PlatformBeginSyncSpan(const char* category, const char* name) {
    ATraceBeginSectionFn begin = g_beginSection.load(std::memory_order_acquire);
    if (!begin) {
        return;
    }
    // 不再单独以 ATrace_isEnabled 门控：Begin/End 必须成对，
    // 否则系统侧关闭 atrace 时会出现无配对的 endSection 事件。
    // 真正的开关由 prof::g_enabled 统一控制。
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    begin(buf);
}

void PlatformEndSyncSpan() {
    ATraceEndSectionFn end = g_endSection.load(std::memory_order_acquire);
    if (end) {
        end();
    }
}

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    ATraceBeginAsyncSectionFn begin = g_beginAsyncSection.load(std::memory_order_acquire);
    if (!begin) {
        return;
    }
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    begin(buf, static_cast<int32_t>(cookie));
}

void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    ATraceEndAsyncSectionFn end = g_endAsyncSection.load(std::memory_order_acquire);
    if (!end) {
        return;
    }
    char buf[256];
    FormatSpanName(buf, sizeof(buf), category, name);
    end(buf, static_cast<int32_t>(cookie));
}

void PlatformEmitCounter(const char* /*category*/, const char* name, int64_t value) {
    // 与方案约定一致：向 trace_marker 写入 C|<pid>|<name>|<value>
    char line[320];
    int n = std::snprintf(line, sizeof(line), "C|%d|%s|%lld\n",
                          static_cast<int>(::getpid()),
                          name ? name : "",
                          static_cast<long long>(value));
    if (n <= 0) {
        return;
    }
    size_t len = static_cast<size_t>(n);
    if (len >= sizeof(line)) {
        len = sizeof(line) - 1;
    }
    WriteTraceMarker(line, len);
}

}  // namespace detail
}  // namespace prof
