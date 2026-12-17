# 客户端六端统一性能打点 SDK 实施方案

## 1. 设计目标与核心原则
* **覆盖平台**：Windows、macOS、Linux、Android、iOS、HarmonyOS（六端一套核心代码）。
* **零黑盒适配成本**：直接复用各操作系统内核级原生 Tracing 机制，既能记录业务代码打点，又能与操作系统线程调度（Context Switch）、CPU 频率、系统 I/O 在同一时间轴对齐。
* **极低性能开销**：未开启录制时，用户态仅做单次原子布尔/位掩码判断（耗时 < 2ns），无锁、零内存分配。

## 2. 六端原生内核映射表

| 目标平台 | 用户态写入 API | 底层内核机制 | 录制产物格式 | 生态验证工具 |
| :--- | :--- | :--- | :--- | :--- |
| **Windows** | `TraceLoggingWrite` | ETW (Event Tracing for Windows) | `.etl` | WPA (Windows Performance Analyzer) |
| **Android** | `ATrace_beginSection` / `endSection` | ftrace / Perfetto | `.perfetto-trace` | Perfetto UI (`ui.perfetto.dev`) |
| **HarmonyOS** | `OH_HiTrace_StartTrace` / `FinishTrace` | HiTrace / ftrace | `.htrace` | DevEco Studio Profiler |
| **iOS / macOS** | `os_signpost_interval_begin` / `end` | kdebug / Signposts | `.trace` | Xcode Instruments |
| **Linux** | Perfetto SDK / `trace_marker` | ftrace / perf_event | `.perfetto-trace` | Perfetto UI |

## 3. 目录结构设计
```text
profiler_sdk/
├── include/
│   └── profiler_sdk.h          # 对外暴露的唯一头文件（纯 C++ 宏定义）
├── src/
│   ├── profiler_core.cpp       # 跨平台初始化与辅助逻辑
│   ├── backend_win_etw.cpp     # Windows TraceLogging 实现
│   ├── backend_android.cpp     # Android NDK ATrace 动态加载实现
│   ├── backend_harmony.cpp     # 鸿蒙 Native HiTrace 实现
│   ├── backend_apple.mm        # iOS / macOS os_signpost 实现
│   └── backend_linux.cpp       # Linux Perfetto / tracefs 实现
└── CMakeLists.txt              # 六端统一编译脚本（输出静态库或动态库）
```

## 4. 核心接口与代码实现

### 4.1 业务层统一头文件 (`include/profiler_sdk.h`)
采用 RAII 机制管理作用域区间，业务代码零侵入：
```cpp
#pragma once
#include <cstdint>

namespace prof {
    void Init(const char* app_name);
    void Shutdown();

    // 底层平台桥接函数
    void BeginSyncSpan(const char* category, const char* name);
    void EndSyncSpan();
    void BeginAsyncSpan(const char* category, const char* name, uint64_t cookie);
    void EndAsyncSpan(const char* category, const char* name, uint64_t cookie);
    void EmitCounter(const char* category, const char* name, int64_t value);

    class ScopedEvent {
    public:
        ScopedEvent(const char* category, const char* name) {
            BeginSyncSpan(category, name);
        }
        ~ScopedEvent() {
            EndSyncSpan();
        }
    };
}

// 业务代码调用宏
#define PROF_INIT(app_name)                 prof::Init(app_name)
#define PROF_SCOPE(category, name)          prof::ScopedEvent _prof_scope_##__LINE__(category, name)
#define PROF_ASYNC_BEGIN(cat, name, id)     prof::BeginAsyncSpan(cat, name, id)
#define PROF_ASYNC_END(cat, name, id)       prof::EndAsyncSpan(cat, name, id)
#define PROF_COUNTER(category, name, val)   prof::EmitCounter(category, name, val)
```

### 4.2 各端后端关键实现细节
1. **Windows (`backend_win_etw.cpp`)**
   * 引入 `<windows.h>` 和 `<TraceLoggingProvider.h>`。
   * 定义全局 Provider GUID（固定 GUID 方便 Tauri 录制器精准订阅，例如 `{8E9F1A2B-...}`）。
   * `BeginSyncSpan` 调用 `TraceLoggingWrite(g_hProvider, "Span", TraceLoggingOpcode(WINEVENT_OPCODE_START), TraceLoggingString(category, "Cat"), TraceLoggingString(name, "Name"))`。
   * `EndSyncSpan` 调用 `TraceLoggingWrite(g_hProvider, "Span", TraceLoggingOpcode(WINEVENT_OPCODE_STOP))`。
2. **Android (`backend_android.cpp`)**
   * 运行时通过 `dlopen("libandroid.so", RTLD_NOW)` 获取 `ATrace_beginSection`、`ATrace_endSection` 和 `ATrace_isEnabled` 函数指针（兼容所有 API Level）。
   * 格式化字符串为 `"[category] name"` 传入。
   * 计数器打点向 `/sys/kernel/tracing/trace_marker` 写入 `C|<pid>|<name>|<value>`。
3. **HarmonyOS (`backend_harmony.cpp`)**
   * 链接 `libhitrace_ndk.z.so`，引入 `<hitrace/trace.h>`。
   * 直接映射至 `OH_HiTrace_StartTrace`、`OH_HiTrace_FinishTrace` 与 `OH_HiTrace_CountTrace`。
4. **iOS / macOS (`backend_apple.mm`)**
   * 引入 `<os/signpost.h>`，初始化 `os_log_t g_log = os_log_create("com.company.app", "PointsOfInterest")`。
   * `BeginSyncSpan` 调用 `os_signpost_interval_begin(g_log, OS_SIGNPOST_ID_EXCLUSIVE, "Span", "%{public}s:%{public}s", category, name)`。
5. **GPU 与帧率打点规范**
   * **帧率（FPS / FrameTime）**：在渲染线程主循环 `SwapBuffers` / `Present` 处插入 `PROF_SCOPE("Render", "PresentFrame")`，后台解析器直接根据该 Span 的间隔计算逐帧耗时与卡顿（Jank）。
   * **GPU 耗时**：利用图形 API 时间戳查询（D3D12 `ID3D12QueryHeap`、Metal `GPUStartTime/GPUEndTime`、Vulkan `vkCmdWriteTimestamp`），在下一帧取回结果后通过 `PROF_COUNTER("GPU", "FrameGpuTimeUs", gpu_us)` 上报。

## 5. 接入与验证流程
1. **编译集成**：将 `profiler_sdk` 作为静态库接入六端工程，在 `main` 函数入口调用 `PROF_INIT("MyClient")`。
2. **关键路径插桩**：在冷启动、页面切换、大文件解析、网络请求回调、渲染主循环等核心路径添加 `PROF_SCOPE` 和 `PROF_COUNTER`。
3. **单端自测**：使用系统原生工具（Windows 运行 `wpr -start GeneralProfile`、Android 运行 `adb shell perfetto`）录制 10 秒，确认在 WPA / Perfetto UI 中能清晰看到自定义业务区间与系统线程调度对齐。
