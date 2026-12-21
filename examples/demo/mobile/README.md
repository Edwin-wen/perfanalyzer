# PerfMark Mobile（Flutter 移动三端示例）

用同一份 Flutter 代码同时构建 **Android / iOS / HarmonyOS** 的简单应用，并通过本地 FFI 插件
`packages/perfmark_sdk` 直接复用仓库根目录的 `profiler_sdk` 原生打点 SDK（不复制 SDK 源码）。

| 平台 | Flutter 工具链 | 底层打点实现（profiler_sdk） |
| --- | --- | --- |
| Android | `flutter_official` | `ATrace_beginSection` / `ATrace_endSection` + `trace_marker` 计数器 |
| iOS | `flutter_official` | `os_signpost_interval_begin` / `end` + `os_signpost_event_emit` |
| HarmonyOS | `flutter_ohos` | `OH_HiTrace_StartTrace` / `FinishTrace` / `StartAsyncTrace` / `CountTrace` |

## 目录

```text
lib/main.dart                       应用 + 业务打点（启动、帧、按钮操作）
packages/perfmark_sdk/              Dart FFI 本地插件
  lib/perfmark_sdk.dart             PerfMark.init / traceSync / traceAsync / counter API
  src/perfmark_sdk.cpp, .h          C ABI 桥接，调用 repo 的 profiler_sdk
  src/CMakeLists.txt                Android / HarmonyOS 共享库构建（直接引用 ../../../../../../profiler_sdk）
  ios/Classes/perfmark_sdk.mm       iOS pod 转发编译 profiler_sdk Apple 后端
artifacts/                          本次实测录制的性能文件与导入结果
  PerfMarkMobile_Android_startup5s.pftrace   冷启动 + 5 秒 Perfetto Trace（Android）
  PerfMarkMobile_Android_startup5s.duckdb    导入后的 DuckDB
  PerfMarkMobile_Android_startup5s.summary.json  导入后生成的体检摘要
```

## 打点清单

- 启动：`App:Startup`（异步，从 `main()` 到首帧）、`App:RunApp`、`UI:HomePageInit`、`Startup:LoadSettings`
- UI 帧：每帧 `Render:PresentFrame`，`GPU:FrameGpuTimeUs`、`Render:FrameIndex` 计数器
- Flutter 真实帧耗时：`Render:FrameBuildUs`、`Render:FrameRasterUs`（`SchedulerBinding.addTimingsCallback`）
- 内存：每秒 `Memory:RssMb`
- 按钮操作：`Parse:ParseLargeDocument`（同步 150ms）、`Async:DecodeImage`（异步 180ms+60ms）、`Render:JankyFrame`（120ms 卡顿帧）
- 启动自检：首帧回写 `App:StartupMs` 计数器，启动后自动触发一次 `Async:DecodeImage`

打点名称统一以 `[Category] Name` 形式进入各平台 trace，可被 PerfAnalyzer 的 Android / HarmonyOS / Apple 解析器还原。

## 构建与运行

官方 Flutter（Android / iOS）：

```bash
export FLUTTER=/Users/edwin/ENV/flutter-sdk/flutter_official/bin/flutter
cd examples/demo/mobile
$FLUTTER pub get
$FLUTTER test
$FLUTTER analyze
$FLUTTER build apk --debug
$FLUTTER build ios --simulator --debug
```

iOS 首次构建需要 CocoaPods 生成 `ios/Pods`（`pod install` 会自动执行；若改过 podspec 请手动
`cd ios && pod install`）。

鸿蒙 Flutter（需要 DevEco 的 `ohpm` / `hvigorw` / node 和 HarmonyOS SDK）：

```bash
export FLUTTER_OHOS=/Users/edwin/ENV/flutter-sdk/flutter_ohos/bin/flutter
export PATH="/Applications/DevEco-Studio.app/Contents/tools/ohpm/bin:/Applications/DevEco-Studio.app/Contents/tools/hvigor/bin:/Applications/DevEco-Studio.app/Contents/tools/node/bin:$PATH"
export DEVECO_SDK_HOME=/Applications/DevEco-Studio.app/Contents/sdk
export HOS_SDK_HOME=$DEVECO_SDK_HOME
cd examples/demo/mobile
$FLUTTER_OHOS pub get
$FLUTTER_OHOS build hap --debug
```

本机未配置调试签名，因此鸿蒙构建产物为
`ohos/entry/build/default/outputs/default/entry-default-unsigned.hap`；配置签名后即可用
`hdc install` 安装到设备。

> 注意：`.flutter-plugins-dependencies` 由 Flutter 生成。若在鸿蒙构建之后再执行官方
> Flutter 的 `pub get` / `analyze` / `test` / `build`，该文件会丢失 `ohos` 插件列表，
> 导致 DevEco Studio 打开 `ohos/` 目录同步时报 `TypeError Cannot read properties of undefined
> (reading 'filter')`。用鸿蒙 Flutter 重新执行一次 `$FLUTTER_OHOS pub get` 即可恢复
> （需先按上面的方式设置 PATH / SDK 环境变量）。

## 录制并导入启动 + 5 秒性能文件

本仓库自带一个可复现的录制/导入示例（复用 PerfAnalyzer 的 `recorder`、`parser`、`storage`）：

```bash
# 先在 Android 模拟器/真机安装 APK
adb -s emulator-5554 install -r examples/demo/mobile/build/app/outputs/flutter-apk/app-debug.apk

cd src-tauri
cargo run --example mobile_demo_record -- \
  --device adb:emulator-5554 \
  --package com.example.perfmark_mobile \
  --seconds 5
```

脚本会先 `am force-stop` 冷启动清理，再用 PerfAnalyzer 的 perfetto 配置开始录制，从执行
`adb shell am start -W -n com.example.perfmark_mobile/.MainActivity` 起计时 5 秒后停止，
随后按包名过滤解析、写入 DuckDB 并生成摘要。产物默认落在
`examples/demo/mobile/artifacts/`，同时把 DuckDB 放入 PerfAnalyzer 历史目录：
`~/Library/Application Support/com.perfanalyzer.desktop/traces/`（macOS）。

也可以直接在 PerfAnalyzer 桌面端操作：目标设备选 Android 模拟器，录制引擎 `perfetto`，
启动命令填 `adb -s emulator-5554 shell am start -W -n com.example.perfmark_mobile/.MainActivity`，
录制秒数填 `5`，停止后点击「导入此 Trace」，进程名过滤填 `com.example.perfmark_mobile`。

## 本次实测结果

- **Android**（API 36 arm64 模拟器，debug APK）：Trace 7.1MB，解析时长 5146.5ms，
  37 个业务 Span、583 个 Counter、5313 条线程状态、1328 个 perf 采样；`App:Startup` 632.3ms，
  `Async:DecodeImage` 162.3ms，`Render:PresentFrame` 32 次，`Memory:RssMb` 与
  `GPU:FrameGpuTimeUs` 均有数据，DB 导入并生成摘要成功。
- **iOS**（iPhone 16 Pro / iOS 18.2 模拟器）：模拟器构建并在模拟器启动成功，页面显示
  `profiler_sdk 已启用`，FFI 符号与 `os_signpost` 后端加载正常（未录制该端 Trace）。
- **HarmonyOS**：`flutter_ohos build hap --debug` 成功编译出未签名 HAP，
  `libperfmark_sdk.so` 已打入 HAP 且动态依赖 `libhitrace_ndk.z.so`、导出全部
  `perfmark_sdk_*` 符号；当前无连接设备、无签名配置，未做真机运行验证。

## 注意

- `packages/perfmark_sdk` 的 CMake 通过相对路径引用仓库根目录 `profiler_sdk`，请保持目录
  位于 `examples/demo/mobile/packages/perfmark_sdk` 下；iOS podspec 依赖 CocoaPods 的
  `.symlinks` 路径深度，若移动该插件需同步调整 podspec 中的 `HEADER_SEARCH_PATHS`。
- 应用包名 Android 为 `com.example.perfmark_mobile`，iOS 由 Flutter 转换为
  `com.example.perfmarkMobile`，鸿蒙 bundleName 为 `com.example.perfmark_mobile`。
