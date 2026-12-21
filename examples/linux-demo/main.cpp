// Linux 性能打点示例：使用 profiler_sdk 的 Linux 后端（trace_marker atrace 协议）。
//
// 产物与 PerfAnalyzer 约定一致：
//   Span    -> B|<pid>|[Category] Name / E|<pid>
//   Async   -> S|<pid>|[Category] Name|<cookie> / F|...
//   Counter -> C|<pid>|[Category] Name|<value>
//
// 编译（在 perfanalyzer 仓库根目录执行）：
//   g++ -std=c++17 -O1 -g -I profiler_sdk/include \
//     -o /tmp/linux-demo examples/linux-demo/main.cpp \
//     profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_linux.cpp -lpthread
#include "profiler_sdk.h"

#include <chrono>
#include <cmath>
#include <cstdio>
#include <thread>

namespace {

void BusyWaitMs(int ms) {
    const auto end = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    volatile double acc = 0.0;
    while (std::chrono::steady_clock::now() < end) {
        for (int i = 0; i < 2000; ++i) {
            acc += std::sin(i * 0.001);
        }
    }
}

}  // namespace

int main() {
    PROF_INIT("LinuxDemo");

    {
        PROF_SCOPE("Launch", "AppLaunch");
        BusyWaitMs(40);
        {
            PROF_SCOPE("Config", "LoadSettings");
            BusyWaitMs(15);
        }
    }

    // 模拟 30 帧渲染循环：每帧渲染 + 文档解析 + GPU/内存计数器，帧间留出空闲时间。
    for (int i = 0; i < 30; ++i) {
        {
            PROF_SCOPE("Render", "PresentFrame");
            BusyWaitMs(12);
        }
        {
            PROF_SCOPE("Parse", "ParseDocument");
            BusyWaitMs(20);
        }
        PROF_COUNTER("GPU", "FrameGpuTimeUs", 16000 + i * 300);
        PROF_COUNTER("Memory", "RssMb", 128 + i * 2);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }

    {
        PROF_SCOPE("IO", "SleepBlocked");
        std::this_thread::sleep_for(std::chrono::milliseconds(120));
    }
    PROF_ASYNC_BEGIN("Async", "DecodeImage", 42);
    std::this_thread::sleep_for(std::chrono::milliseconds(80));
    PROF_ASYNC_END("Async", "DecodeImage", 42);

    // 一段 CPU 空转，便于在 Perfetto 中看到 Running 状态与 CPU 采样栈（需要 perf 权限）。
    volatile double acc = 0.0;
    for (int i = 0; i < 30'000'000; ++i) {
        acc += std::sqrt(static_cast<double>(i));
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(800));
    std::printf("linux-demo done (%.3f)\n", static_cast<double>(acc));

    PROF_DISABLE();
    PROF_SHUTDOWN();
    return 0;
}
