// CocoaPods cannot reference sources outside the pod directory. This forwarder
// compiles the shared bridge plus the repo's profiler_sdk Apple backend.
#include "../../src/perfmark_sdk.cpp"
#include "../../../../../../../profiler_sdk/src/profiler_core.cpp"
#include "../../../../../../../profiler_sdk/src/backend_apple.mm"
