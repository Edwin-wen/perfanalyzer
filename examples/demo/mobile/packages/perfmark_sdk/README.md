# perfmark_sdk（Flutter FFI 桥接插件）

把仓库根目录的 `profiler_sdk` 暴露给 Flutter Dart 的首个移动三端 FFI 插件：

- Android：CMake 编译 `profiler_sdk/src/backend_android.cpp` 为 `libperfmark_sdk.so`
- iOS：CocoaPods 通过 `ios/Classes/perfmark_sdk.mm` 转发编译 `profiler_sdk/src/backend_apple.mm`
- HarmonyOS：CMake 编译 `profiler_sdk/src/backend_harmony.cpp`，链接 `libhitrace_ndk.z.so`

原生库统一输出名 `perfmark_sdk`（Android/HarmonyOS 为 `libperfmark_sdk.so`，iOS 为
`perfmark_sdk.framework/perfmark_sdk`）。

## Dart API

```dart
import 'package:perfmark_sdk/perfmark_sdk.dart';

PerfMark.init('com.example.perfmark_mobile');
PerfMark.traceSync('Parse', 'ParseLargeDocument', () { /* ... */ });
await PerfMark.traceAsync('Async', 'DecodeImage', () async { /* ... */ });
PerfMark.counter('Memory', 'RssMb', 310);
PerfMark.shutdown();
```

`C ABI` 函数（`src/perfmark_sdk.h`）与 `profiler_sdk` 一一对应：
`perfmark_sdk_init/shutdown/set_enabled/is_enabled/begin_span/end_span/
begin_async_span/end_async_span/counter`。

未初始化或禁用时，Dart 层在调用前先判断 `isEnabled`，不分配字符串也不进入原生后端；
原生 `profiler_sdk` 内同样保留原子开关保护。

## 构建

由 Flutter 工具链自动调用：

- Android：`android/build.gradle` 的 `externalNativeBuild` 使用 `src/CMakeLists.txt`
- iOS：`ios/perfmark_sdk.podspec`（需 `cd ios && pod install`）
- HarmonyOS：`ohos/build-profile.json5` 的 `externalNativeOptions` 使用 `src/CMakeLists.txt`

CMake 通过 `${CMAKE_CURRENT_SOURCE_DIR}/../../../../../../profiler_sdk` 引用仓库根目录的
SDK 源码；请勿单独移动该插件目录。
