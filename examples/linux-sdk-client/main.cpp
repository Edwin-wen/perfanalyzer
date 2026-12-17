// Linux profiler_sdk 测试客户端：通过 trace_marker 写入 atrace 兼容的
// Span / AsyncSpan / Counter，由 Perfetto tracebox（含 ftrace/print）或
// trace-cmd 采集。运行前需确保自己有 tracefs 写权限（通常为 root）。
#include "profiler_sdk.h"
#include <chrono>
#include <cmath>
#include <cstdio>
#include <thread>

int main() {
    PROF_INIT("TestClient");
    for (int i = 0; i < 3; ++i) {
        {
            PROF_SCOPE("Render", "PresentFrame");
            std::this_thread::sleep_for(std::chrono::milliseconds(20));
        }
        {
            PROF_SCOPE("Parse", "ParseLargeDocument");
            std::this_thread::sleep_for(std::chrono::milliseconds(15));
        }
    }
    {
        PROF_SCOPE("IO", "SleepBlocked");
        std::this_thread::sleep_for(std::chrono::milliseconds(120));
    }
    PROF_ASYNC_BEGIN("Async", "DecodeImage", 42);
    std::this_thread::sleep_for(std::chrono::milliseconds(30));
    PROF_ASYNC_END("Async", "DecodeImage", 42);
    PROF_COUNTER("GPU", "FrameGpuTimeUs", 12345);
    PROF_COUNTER("Memory", "RssMb", 512);

    // 再制造一段 CPU 空转，便于在 Perfetto 中看到 Running 状态与 CPU 采样栈
    volatile double acc = 0.0;
    for (int i = 0; i < 80'000'000; ++i) {
        acc += std::sqrt(static_cast<double>(i));
    }
    std::printf("done (%f)\n", static_cast<double>(acc));

    PROF_DISABLE();
    PROF_SHUTDOWN();
    return 0;
}
