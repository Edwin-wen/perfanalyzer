#include "prof_backend.h"

#include <cstdarg>
#include <cstdio>
#include <fcntl.h>
#include <unistd.h>

namespace {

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

void WriteFormatted(const char* fmt, ...) {
    char line[384];
    va_list args;
    va_start(args, fmt);
    const int n = std::vsnprintf(line, sizeof(line), fmt, args);
    va_end(args);
    if (n <= 0) {
        return;
    }
    size_t len = static_cast<size_t>(n);
    if (len >= sizeof(line)) {
        len = sizeof(line) - 1;
    }
    WriteTraceMarker(line, len);
}

}  // namespace

namespace prof {
namespace detail {

void PlatformInit(const char* /*app_name*/) {
    // Linux 通过 ftrace trace_marker（atrace 兼容文本协议）写入，
    // 由外部 perfetto / ftrace 会话采集，无需额外链接库。
}

void PlatformShutdown() {}

void PlatformBeginSyncSpan(const char* category, const char* name) {
    WriteFormatted("B|%d|[%s] %s\n",
                   static_cast<int>(::getpid()),
                   category ? category : "",
                   name ? name : "");
}

void PlatformEndSyncSpan() {
    WriteFormatted("E|%d\n", static_cast<int>(::getpid()));
}

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    WriteFormatted("S|%d|[%s] %s|%llu\n",
                   static_cast<int>(::getpid()),
                   category ? category : "",
                   name ? name : "",
                   static_cast<unsigned long long>(cookie));
}

void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie) {
    WriteFormatted("F|%d|[%s] %s|%llu\n",
                   static_cast<int>(::getpid()),
                   category ? category : "",
                   name ? name : "",
                   static_cast<unsigned long long>(cookie));
}

void PlatformEmitCounter(const char* category, const char* name, int64_t value) {
    // 与 Span 一致：category 非空时编码为 `[Cat] Name`，便于解析器统一拆分。
    if (category && category[0] != '\0') {
        WriteFormatted("C|%d|[%s] %s|%lld\n",
                       static_cast<int>(::getpid()),
                       category,
                       name ? name : "",
                       static_cast<long long>(value));
    } else {
        WriteFormatted("C|%d|%s|%lld\n",
                       static_cast<int>(::getpid()),
                       name ? name : "",
                       static_cast<long long>(value));
    }
}

}  // namespace detail
}  // namespace prof
