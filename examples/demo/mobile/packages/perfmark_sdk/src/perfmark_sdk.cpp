#include "perfmark_sdk.h"

#include "../../../../../../profiler_sdk/include/profiler_sdk.h"

extern "C" {

void perfmark_sdk_init(const char* app_name) {
    prof::Init(app_name ? app_name : "");
}

void perfmark_sdk_shutdown(void) {
    prof::Shutdown();
}

void perfmark_sdk_set_enabled(int enabled) {
    prof::SetEnabled(enabled != 0);
}

int perfmark_sdk_is_enabled(void) {
    return prof::IsEnabled() ? 1 : 0;
}

void perfmark_sdk_begin_span(const char* category, const char* name) {
    prof::BeginSyncSpan(category ? category : "", name ? name : "");
}

void perfmark_sdk_end_span(void) {
    prof::EndSyncSpan();
}

void perfmark_sdk_begin_async_span(
    const char* category, const char* name, uint64_t cookie) {
    prof::BeginAsyncSpan(category ? category : "", name ? name : "", cookie);
}

void perfmark_sdk_end_async_span(
    const char* category, const char* name, uint64_t cookie) {
    prof::EndAsyncSpan(category ? category : "", name ? name : "", cookie);
}

void perfmark_sdk_counter(const char* category, const char* name, int64_t value) {
    prof::EmitCounter(category ? category : "", name ? name : "", value);
}

}  // extern "C"
