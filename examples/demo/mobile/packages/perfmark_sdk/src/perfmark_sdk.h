// C ABI bridge for the repo-wide profiler_sdk, callable from Dart FFI.
#pragma once

#include <stdint.h>

#if defined(_WIN32)
#define PERFMARK_EXPORT __declspec(dllexport)
#elif defined(__GNUC__) || defined(__clang__)
#define PERFMARK_EXPORT __attribute__((visibility("default")))
#else
#define PERFMARK_EXPORT
#endif

#ifdef __cplusplus
extern "C" {
#endif

PERFMARK_EXPORT void perfmark_sdk_init(const char* app_name);
PERFMARK_EXPORT void perfmark_sdk_shutdown(void);
PERFMARK_EXPORT void perfmark_sdk_set_enabled(int enabled);
PERFMARK_EXPORT int perfmark_sdk_is_enabled(void);

PERFMARK_EXPORT void perfmark_sdk_begin_span(const char* category, const char* name);
PERFMARK_EXPORT void perfmark_sdk_end_span(void);
PERFMARK_EXPORT void perfmark_sdk_begin_async_span(
    const char* category, const char* name, uint64_t cookie);
PERFMARK_EXPORT void perfmark_sdk_end_async_span(
    const char* category, const char* name, uint64_t cookie);
PERFMARK_EXPORT void perfmark_sdk_counter(
    const char* category, const char* name, int64_t value);

#ifdef __cplusplus
}
#endif
