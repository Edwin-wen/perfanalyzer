#include "profiler_sdk.h"
#include <thread>
#include <chrono>
#include <cmath>
#include <cstdio>

int main() {
    PROF_INIT("TestClient");
    for (int i = 0; i < 3; ++i) {
        { PROF_SCOPE("Render", "PresentFrame"); std::this_thread::sleep_for(std::chrono::milliseconds(20)); }
        { PROF_SCOPE("Parse", "ParseLargeDocument"); std::this_thread::sleep_for(std::chrono::milliseconds(15)); }
    }
    { PROF_SCOPE("IO", "SleepBlocked"); std::this_thread::sleep_for(std::chrono::milliseconds(120)); }
    PROF_ASYNC_BEGIN("Async", "DecodeImage", 42);
    std::this_thread::sleep_for(std::chrono::milliseconds(30));
    PROF_ASYNC_END("Async", "DecodeImage", 42);
    PROF_COUNTER("GPU", "FrameGpuTimeUs", 12345);
    PROF_COUNTER("Memory", "RssMb", 512);
    PROF_DISABLE();
    PROF_SHUTDOWN();
    printf("done\n");
    return 0;
}
