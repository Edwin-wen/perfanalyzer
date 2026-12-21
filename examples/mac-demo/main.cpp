// macOS 性能打点示例：使用 profiler_sdk 的 Apple 后端（os_signpost Points of Interest）。
//
// 产物与 PerfAnalyzer 约定一致：
//   log category = PointsOfInterest
//   signpost name = Span / AsyncSpan / Counter
//   message = "Category:Name"
//
// 编译（在 perfanalyzer 仓库根目录执行）：
//   clang++ -std=c++17 -O1 -g -I profiler_sdk/include \
//     -o /tmp/mac-demo examples/mac-demo/main.cpp \
//     profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_apple.mm \
//     -framework Foundation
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
    PROF_INIT("MacDemo");

    {
        PROF_SCOPE("Launch", "AppLaunch");
        BusyWaitMs(40);
        {
            PROF_SCOPE("Config", "LoadSettings");
            BusyWaitMs(15);
        }
    }

    // 模拟 30 帧渲染循环：每帧渲染 + 文档解析 + 计数器。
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

    // 再留一点运行时间，确保录制器能完整停止并收尾。
    std::this_thread::sleep_for(std::chrono::milliseconds(800));
    PROF_SHUTDOWN();
    std::printf("mac-demo done\n");
    return 0;
}
