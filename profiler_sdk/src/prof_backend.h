// 内部头文件：核心与各平台后端之间的桥接接口（不对外暴露）。
#pragma once

#include <stdint.h>

namespace prof {
namespace detail {

void PlatformInit(const char* app_name);
void PlatformShutdown();

void PlatformBeginSyncSpan(const char* category, const char* name);
void PlatformEndSyncSpan();

void PlatformBeginAsyncSpan(const char* category, const char* name, uint64_t cookie);
void PlatformEndAsyncSpan(const char* category, const char* name, uint64_t cookie);

void PlatformEmitCounter(const char* category, const char* name, int64_t value);

}  // namespace detail
}  // namespace prof
