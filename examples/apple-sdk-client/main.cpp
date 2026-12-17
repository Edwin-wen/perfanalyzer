#include "profiler_sdk.h"
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <thread>

namespace {
void BusyWaitMs(int ms) {
    const auto end = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    volatile double acc = 0.0;
    while (std::chrono::steady_clock::now() < end) {
        for (int i = 0; i < 2000; ++i) acc += std::sin(i * 0.001);
    }
}
}

int main() {
    PROF_INIT("TestClient");
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(60);
    for (int i = 0; i < 6; ++i) {
        { PROF_SCOPE("Render", "PresentFrame"); std::this_thread::sleep_for(std::chrono::milliseconds(12)); }
        { PROF_SCOPE("Parse", "ParseLargeDocument"); BusyWaitMs(30); }
        PROF_COUNTER("GPU", "FrameGpuTimeUs", 12345 + i);
        PROF_COUNTER("Memory", "RssMb", 512 + i * 8);
    }
    { PROF_SCOPE("IO", "SleepBlocked"); std::this_thread::sleep_for(std::chrono::milliseconds(120)); }
    PROF_ASYNC_BEGIN("Async", "DecodeImage", 42);
    std::this_thread::sleep_for(std::chrono::milliseconds(40));
    PROF_ASYNC_END("Async", "DecodeImage", 42);
    // Keep process alive so an attach-based recording can be stopped manually.
    while (std::chrono::steady_clock::now() < deadline) {
        { PROF_SCOPE("Render", "PresentFrame"); std::this_thread::sleep_for(std::chrono::milliseconds(16)); }
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }
    PROF_SHUTDOWN();
    std::printf("done\n");
    return 0;
}
