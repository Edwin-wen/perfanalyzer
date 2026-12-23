// profiler_sdk.h - 客户端六端统一性能打点 SDK 对外唯一头文件
//
// 用法:
//   PROF_INIT("MyClient");                 // 注册 Provider 并开启打点
//   {
//       PROF_SCOPE("Render", "PresentFrame");
//       PROF_COUNTER("GPU", "FrameGpuTimeUs", gpu_us);
//   }
//   PROF_SHUTDOWN();
//
// 未开启录制时(Init 之前 / Shutdown 之后 / PROF_DISABLE 之后)，
// 所有 PROF_* 宏与 RAII 对象仅做一次原子布尔判断后直接返回，无锁、无内存分配。
#pragma once

#include <atomic>
#include <cstdint>

// 库类型/符号导出 -----------------------------------------------------------
// 默认按静态库使用，无需额外定义。
// 使用动态库时：
//   - 通过 CMake 的 prof::profiler_sdk 目标引入，编译定义会自动带上；
//   - 手动引入时，Windows 消费者需定义 PROFILER_SDK_SHARED；
//   - 构建动态库本身时由 CMake 定义 PROFILER_SDK_BUILDING。
#if defined(_WIN32)
#  if defined(PROFILER_SDK_BUILDING)
#    define PROFILER_SDK_API __declspec(dllexport)
#  elif defined(PROFILER_SDK_SHARED)
#    define PROFILER_SDK_API __declspec(dllimport)
#  else
#    define PROFILER_SDK_API
#  endif
#elif defined(__GNUC__) || defined(__clang__)
#  define PROFILER_SDK_API __attribute__((visibility("default")))
#else
#  define PROFILER_SDK_API
#endif

namespace prof {

// 全局录制开关。热路径只读取该原子变量。
extern PROFILER_SDK_API std::atomic<bool> g_enabled;

// 单次原子读取，无锁。
inline bool IsEnabled() noexcept {
    return g_enabled.load(std::memory_order_acquire);
}

// 生命周期 ------------------------------------------------------------------
// 初始化并开启打点(注册平台 Provider)。重复调用安全。
PROFILER_SDK_API void Init(const char* app_name);
// 关闭打点并注销平台 Provider。
// 注意：Shutdown 不得与其它线程正在执行的 Begin/End 打点并发调用。
PROFILER_SDK_API void Shutdown();
// 运行期动态开关；未 Init 时 SetEnabled(true) 无效。
PROFILER_SDK_API void SetEnabled(bool enabled);

// 底层平台桥接函数(开启时由各端 backend_*.cpp 实现) ------------------------
PROFILER_SDK_API void BeginSyncSpan(const char* category, const char* name);
PROFILER_SDK_API void EndSyncSpan();
PROFILER_SDK_API void BeginAsyncSpan(const char* category, const char* name, uint64_t cookie);
PROFILER_SDK_API void EndAsyncSpan(const char* category, const char* name, uint64_t cookie);
PROFILER_SDK_API void EmitCounter(const char* category, const char* name, int64_t value);

// RAII 作用域打点：构造/析构各只做一次原子开关判断；关闭时不调用任何后端。
class ScopedEvent {
public:
    ScopedEvent(const char* category, const char* name) noexcept
        : active_(IsEnabled()) {
        if (active_) BeginSyncSpan(category, name);
    }
    ~ScopedEvent() {
        if (active_) EndSyncSpan();
    }
    ScopedEvent(const ScopedEvent&) = delete;
    ScopedEvent& operator=(const ScopedEvent&) = delete;

private:
    bool active_;
};

}  // namespace prof

// 业务代码调用宏 ------------------------------------------------------------
#define PROF_INIT(app_name)                   ::prof::Init(app_name)
#define PROF_SHUTDOWN()                       ::prof::Shutdown()
#define PROF_ENABLE()                         ::prof::SetEnabled(true)
#define PROF_DISABLE()                        ::prof::SetEnabled(false)
#define PROF_IS_ENABLED()                     ::prof::IsEnabled()

#define PROF_DETAIL_CONCAT_IMPL(a, b)         a##b
#define PROF_DETAIL_CONCAT(a, b)              PROF_DETAIL_CONCAT_IMPL(a, b)

// 作用域区间，RAII 自动结束；同一行多处使用时请改用 PROF_SCOPE_NAMED。
#define PROF_SCOPE(category, name)            ::prof::ScopedEvent PROF_DETAIL_CONCAT(_prof_scope_, __LINE__)(category, name)
#define PROF_SCOPE_NAMED(var, category, name) ::prof::ScopedEvent var(category, name)

#define PROF_ASYNC_BEGIN(cat, name, id)       ::prof::BeginAsyncSpan(cat, name, id)
#define PROF_ASYNC_END(cat, name, id)         ::prof::EndAsyncSpan(cat, name, id)
#define PROF_COUNTER(category, name, val)     ::prof::EmitCounter(category, name, val)
