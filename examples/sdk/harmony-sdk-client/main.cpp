#include "profiler_sdk.h"
#include <atomic>
#include <chrono>
#include <queue>
#include <cstdio>
#include <thread>
#include <vector>

namespace {
void BusyWaitMs(int ms) {
    const auto end = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    volatile double acc = 0.0;
    while (std::chrono::steady_clock::now() < end) {
        for (int i = 0; i < 2000; ++i) acc += (i % 7) * 0.001;
    }
}
}

int main() {
    PROF_INIT("TestClient");
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(60);
    std::atomic<bool> stop{false};
    std::thread worker([&] {
        int n = 0;
        while (!stop.load()) {
            { PROF_SCOPE("Async", "DecodeImage"); BusyWaitMs(10); }
            PROF_ASYNC_BEGIN("Async", "DecodeImage", 42);
            BusyWaitMs(15);
            PROF_ASYNC_END("Async", "DecodeImage", 42);
            std::this_thread::sleep_for(std::chrono::milliseconds(40));
            ++n;
        }
    });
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
    while (std::chrono::steady_clock::now() < deadline) {
        { PROF_SCOPE("Render", "PresentFrame"); std::this_thread::sleep_for(std::chrono::milliseconds(16)); }
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }
    stop.store(true);
    worker.join();
    PROF_SHUTDOWN();
    std::printf("done\n");
    return 0;
}
