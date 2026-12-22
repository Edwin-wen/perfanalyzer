# PerfAnalyzer

客户端性能分析器（Tauri v2 + React + Rust + DuckDB）。支持 **Windows ETW（`.etl`）**、**macOS / iOS 模拟器（xcrun xctrace `.trace`）**、**Linux 宿主（`.pftrace` / ftrace 文本 / trace-cmd `.trace.dat` / `perf.data`）**、**Android（adb + perfetto `.pftrace`）** 与 **HarmonyOS（hdc + hitrace `.ftrace/.htrace`）** 的录制、解析、入库与 AI 诊断闭环。

详细使用说明见 [使用文档.md](./使用文档.md)。

## 平台支持矩阵

| 平台 / 目标 | 录制 | 解析 | 说明 |
| --- | --- | --- | --- |
| Windows 桌面 | ✅ 原生 ETW 双会话 + `xperf -merge` | ✅ `.etl`（DbgHelp 符号化） | 需要管理员权限 |
| macOS 宿主 | ✅ `xcrun xctrace record`（Time Profiler + Points of Interest；单进程目标附加 Thread State Trace）+ `log stream` | ✅ `.trace`（`xcrun xctrace export` + `atos` 符号化） | `xctrace` 需安装 Xcode / Command Line Tools |
| iOS 模拟器 | ✅ 宿主 `--all-processes` + `xcrun simctl spawn <UDID> log stream` | ✅ `.trace`（平台记为 `ios`，按目标宿主进程过滤） | 不启用 Thread State Trace（`--all-processes` 与 TST 在模拟器运行时会导致 trace 无法导出）；需先启动 App 并在进程列表选中其宿主进程 |
| iOS 物理真机 | ⚠️ 已预留 `--device <UDID>` 代码路径 | ✅ 可导入 `.trace` | **未连接真机验证**；离线设备在目标下拉框中置灰 |
| Android 设备（模拟器/真机） | ✅ `adb shell perfetto --background --txt`（atrace + sched + `linux.perf` 采样） | ✅ `.pftrace` / `.perfetto-trace`（Perfetto `trace_processor_shell` Sidecar + `llvm-symbolizer` 符号化） | 需 adb、设备上存在 `perfetto`（实测 Android 16 模拟器 `/system/bin/perfetto` v49）；写入 `/data/misc/perfetto-traces/` 后拉取 |
| HarmonyOS 设备 | ✅ `hdc shell hitrace --trace_begin/--trace_finish`（sched/graphic/ohos/app/ace/binder） | ✅ `.ftrace` / `.htrace`（`trace_processor_shell` 解析 ftrace 文本 + 业务打点过滤） | 需 hdc、设备上存在 `hitrace`（实测 Mate 60 Pro / HarmonyOS 26，`/bin/hitrace`）；系统级录制，导入时按进程过滤 |
| Linux 宿主 | ✅ Perfetto `tracebox`（ftrace `sched_switch`/`sched_waking`/`ftrace/print` + `process_stats` + `linux.perf`）；降级 `trace-cmd + perf`；仅有 perf 权限时 `perf` 纯采样 | ✅ `.pftrace` / ftrace 文本 `.txt`/`.trace` / trace-cmd `.trace.dat` / `perf.data`（v59+）/ Android `.pftrace`，Perfetto `trace_processor_shell` + `llvm-symbolizer`（Perfetto `LocalSymbolizer` 地址修正） | ftrace 录制需当前用户具备 tracefs 写权限；perf 采样需当前用户 `perf_event_paranoid <= 2`；`process_stats` 普通用户可录；解析不需要权限；**不要用 `sudo` 启动 GUI**，权限配置见「Linux 录制权限配置」 |

## 功能一览

* **Windows ETW 录制**：原生 `StartTraceW/EnableTraceEx2/TraceSetInformation` 启动双会话（`NT Kernel Logger` 内核会话：Process/Thread/CSwitch/SampledProfile/StackWalk/ImageLoad；`PerfAnalyzer_PerfMark` 用户会话：订阅 `profiler_sdk` 的 PerfMark Provider），停止后用 `xperf -merge` 合并为单个 `.etl`；若未找到 xperf 则自动保留两份 ETL，由解析器一并读取。需要管理员权限。
* **macOS / iOS 模拟器录制（Apple）**：`xcrun xctrace record --template 'Time Profiler' --instrument 'Points of Interest' [--instrument 'Thread State Trace'] --output <session>.trace`，同时用宿主 `log stream --style ndjson --signpost --predicate 'category == "PointsOfInterest"'`（模拟器：`xcrun simctl spawn <UDID> log stream ...`）采集 signpost 到同名 `<session>.signposts.ndjson`，并写 `<session>.record.json` sidecar（目标 pid/平台/日志路径）。停止录制向 xctrace 发送 SIGINT 等待写盘。`xctrace` 因本机统一日志系统异常可能以退出码 2 结束，但 `.trace` 仍有效，录制器以 `Trace1.run` 是否生成判定成败。
* **Apple Trace 解析与符号化**：`xcrun xctrace export` 导出 ToC、`time-profile`、`thread-state`、`os-signpost` 表；解析 `<session>.signposts.ndjson`（或 trace 内 `os-signpost` 表）还原同步/异步 Span 与 Counter；对十六进制帧按 binary 的 path/arch/load-addr 调用 `xcrun atos` 批量符号化，缺失二进制时回退 `模块+偏移`。线程状态来自 Thread State Trace（非内核 CSwitch），无 TST 时 CPU% 由采样权重估算。
* **ETL 解析与符号还原**：`ProcessTrace` + 回调解析 PerfMark `Span`/`AsyncSpan`/`Counter`、CSwitch 线程状态、SampledProfile 采样与 StackWalk 栈、ImageLoad 模块；通过 `DbgHelp`（`SymInitializeW`/`SymLoadModuleExW`/`SymFromAddrW`）结合本地 PDB 目录与 `_NT_SYMBOL_PATH` 还原符号，缺失时回退 `module+0xoffset`。
* **Android 录制（adb + perfetto）**：通过 `adb shell perfetto --background --txt -c - -o /data/misc/perfetto-traces/<session>.pftrace` 下发文本配置（`linux.ftrace`：`sched/sched_switch`、`sched/sched_waking`、`ftrace/print`，atrace 类别 `gfx/view/sched/dalvik/binder_driver`，`atrace_apps` 匹配目标 cmdline 或 `*`；`linux.process_stats`；`linux.perf` 500Hz 采样调用栈），停止时 `kill -INT` 后 `adb exec-out cat` 拉取到本地并清理远端文件。支持 `startup_command`（宿主 sh 执行，如 `adb shell am start ...`）与定时录制。
* **HarmonyOS 录制（hdc + hitrace）**：通过 `hdc shell hitrace --trace_begin --buffer_size 32768 <categories>` 开始采集，停止时 `hitrace --trace_finish -o /data/local/tmp/<session>.ftrace <categories>` 后 `hdc file recv` 拉取。默认类别 `sched graphic ohos app ace binder`，可在引擎选择 `hitrace:sched,graphic,ohos,app,ace` 自定义。`hiprofiler_cmd` 的 `ftrace-plugin` 在本机设备始终报 `unknown plugin`，未作为主路径。
* **Linux 录制（tracebox / trace-cmd / perf）**：首选 Perfetto `tracebox --background-wait --txt -c <pbtxt> -o <session>.pftrace`，录制 `linux.ftrace`（`sched/sched_switch`、`sched/sched_waking`、`ftrace/print`）、`linux.process_stats`，具备权限时追加 `linux.perf`（`SW_CPU_CLOCK` 99Hz、`PERF_CLOCK_BOOTTIME`、用户态调用栈、目标 PID/cmdline scope）；无 tracebox 时降级 `trace-cmd record -e sched:sched_switch -e sched:sched_waking -e ftrace:print -i` + `perf record -F 99 -g -k CLOCK_BOOTTIME`，停止时用 `trace-cmd report -t` 转文本并可与同目录 `.perf.data` 一起解析；无 ftrace 权限但 `perf_event_paranoid <= 2` 时可用 `perf` 纯采样引擎。录制器预检 tracefs/perf 权限并返回明确原因，不静默失败。
* **Linux 解析与符号化**：通过 `trace_processor_shell` 单条 SQL 提取 slice（`[Category] Name` 同步/异步 + cookie）、counter、`thread_state`（`Running`/`Runnable`/`Sleep`/`IO`/`Blocked` 映射，`wait_reason` 取 `blocked_function` 或原始调度状态）、`perf_sample` 与 `stack_profile_*` 调用栈；按 Perfetto `LocalSymbolizer` 公式读取 ELF 首个可执行 `PT_LOAD` 段做地址修正后调用 `llvm-symbolizer --output-style=JSON --demangle --no-inlines --no-debuginfod` 批量符号化，缺失回退 `module+0xoffset`。`perf.data` 需 Perfetto v59+；trace-cmd `.trace.dat` 自动经 `trace-cmd report -t` 转换；同目录 `<stem>.perf.data` 自动合并并按时钟一致性/开始时间对齐（写入 `dataNotes`）。解析器按 trace metadata（`android_build_fingerprint` / `android_sdk_version`）自动区分 Android/Linux。
* **Android / HarmonyOS 解析与符号化**：调用 `trace_processor_shell`（Sidecar，位于 `src-tauri/binaries/`，可用 `PA_TRACE_PROCESSOR` 覆盖；macOS 打包时作为资源随应用分发）一次加载 trace 并执行标准 SQL，提取业务 Span（Android atrace 的 `thread_execution` 同步区间 + `atrace_async_slice` 异步区间含 cookie；Harmony 的 HiTrace `B/E`、`S/F`、`C` 事件滤除系统噪声后保留 `[Category] Name`）、`thread_state`（Running/Runnable/Blocked/Sleep，wait_reason 取 blocked_function 或 Sleep/IOWait）、`counter`（FrameGpuTimeUs→GPU、RssMb→Memory、其余→Custom）、`perf_sample` + `stack_profile_*` 调用栈。未符号化帧按模块 basename 在符号目录查找 unstripped `.so` 并调用 `llvm-symbolizer --inlines` 批量还原，失败回退 `模块+0x偏移`。
* **DuckDB 标准化入库**：`trace_meta`、`threads`、`spans`、`counters`、`thread_states`、`callstacks`、`cpu_samples`、`system_metrics`、`frame_janks` 共 9 张表，导入完成生成并缓存 2KB 体检摘要 JSON。
* **5 个只读 AI 诊断工具**（全部输出限制在 8KB 以内）：
  * `analyze_time_window`：区间内慢 Span、线程状态占比与等待原因 Top3、Top 10 采样调用栈。
  * `get_span_breakdown`：单个 Span 的 P50/P95/P99/Max、最慢实例与子 Span 占比。
  * `correlate_metric_spike`：CPU/内存/FPS/GPU 异常拐点前后关联 Span、Counter 与调用栈。
  * `compare_traces`：两份 Trace 的 Span 耗时 Delta 与热点函数变化。
  * `run_readonly_sql`：只读 DuckDB SQL 兜底（禁多语句/写操作/外部文件访问，外层包 `LIMIT 50`）。
* **React 三栏 AI 诊断工作台**：设备与录制（含 Android / HarmonyOS 设备目标选择）、进程选择、ETL / `.trace` / `.pftrace` / `.ftrace` 拖拽/选择导入（进度 Channel）、PDB/符号目录配置、历史记录与对比模式；中间区域展示由后端生成的**单文件本地 HTML 性能时间线**——Span 只来自 `profiler_sdk` 打点，CPU 采样、符号化调用栈与线程阻塞等待来自性能数据（Windows 为 ETL 解析 + DbgHelp 符号还原），支持进程/线程过滤、行粒度、正则跳转、详情面板与导出独立 HTML，不包含 KPL / KLog 逻辑；顶部概览为每个目标进程绘制泳道并标注进程名与 PID，仅展示该进程主线程的 SDK Span、CPU 采样与阻塞等待；进程名正则过滤位于「导入 Trace」区域，导入时命中的目标进程范围会持久化到 Trace 元数据；基于 Vercel AI SDK v5 的自定义 `baseUrl`/`apiKey`/`model` 多步工具调用，`fullStream` 驱动工具调用折叠胶囊，Markdown 诊断报告渲染、导出与本地打开。
* **合成示例数据**：界面可一键生成 Mock Trace（包含 Sleep 阻塞卡顿、CPU 计算卡顿、异步 Span、计数器、采样栈），无真实录制时也可联调界面与 AI。

## 快速开始

Windows 环境要求：Windows 10/11 x64、Rust stable（项目使用 1.100+ 编译验证）、Node.js 18+、WebView2、管理员权限（录制内核 ETW 需要）。

```powershell
npm install
npm run tauri dev        # 开发运行
npm run tauri build      # 打包（NSIS）
```

macOS 环境要求：macOS 13+（在 macOS 26.5 arm64 / Xcode 26.8 上验证）、Xcode 或 Command Line Tools（提供 `xcrun xctrace`）、Rust stable、Node.js 18+。

```bash
npm install
npm run tauri dev        # 开发运行（需先启动 Vite dev server）
npm run tauri build      # 打包（macOS 平台配置：tauri.macos.conf.json，输出 .app + .dmg）
```

仅前端构建：`npm run build`；仅后端检查：`cd src-tauri && cargo check`。

Linux 环境要求：Linux x64/arm64、Rust stable、Node.js 18+、Tauri 2 Linux 系统依赖（WebKitGTK 等）；录制需当前用户具备 tracefs/perf 权限（分析已有 Trace 不需要），**不要用 `sudo` 启动 GUI**，权限配置方法见下文「Linux 录制权限配置」。

```bash
npm install
scripts/fetch-perfetto.sh                 # 下载 Perfetto v59.1 tracebox / trace_processor_shell 到 src-tauri/binaries/（可按需修改版本/架构）
npm run tauri dev        # 开发运行
npm run tauri build      # 打包（Linux 平台配置：tauri.linux.conf.json，输出 deb / appimage，并随包携带 Perfetto 工具）
```

GitHub Actions 自动打包：`.github/workflows/build-release.yml` 在 push 到 master、手动触发或推送 `v*` tag 时并行构建三平台产物——Windows（`x64-setup.exe` / `x64-portable.exe` / `x64-portable.zip`）、macOS arm64（`aarch64.dmg` / `aarch64.app.zip`）与 Linux（`amd64.deb` / `amd64.AppImage` / `x86_64-portable.tar.gz`，便携包内含 `perfanalyzer` 与 `binaries/trace_processor_shell`、`binaries/tracebox`）。普通构建只上传 Actions workflow artifact；推送 `v*` tag 时，等三平台全部构建完成后由 `publish-release` job 汇总所有产物与合并的 `SHA256SUMS.txt` 发布到 GitHub Release 页面。`tauri build` 前会执行 `scripts/fetch-perfetto.sh` 校验并准备 Perfetto 工具，因此本地打包 Linux 版本前也需要先运行该脚本。`llvm-symbolizer` 不随包分发，用于符号还原时由系统安装（`llvm` / Android NDK）或通过 `PA_LLVM_SYMBOLIZER` 指定。

Linux 外部工具查找顺序（环境变量优先）：

| 工具 | 用途 | 查找位置 |
| --- | --- | --- |
| `trace_processor_shell` | 解析 Trace | `PA_TRACE_PROCESSOR` → 应用目录/`binaries` → `src-tauri/binaries` → PATH → `/usr/local/bin`、`/usr/bin`、`/opt/perfetto`、`~/.local/bin` |
| `tracebox` | 首选录制 | `PA_TRACEBOX` → 应用目录/`binaries` → `src-tauri/binaries` → PATH → `/usr/local/bin`、`/usr/bin`、`/opt/perfetto` |
| `trace-cmd` / `perf` | 降级录制 / 纯采样 | PATH |
| `llvm-symbolizer` | 用户态符号还原 | `PA_LLVM_SYMBOLIZER` → PATH（`llvm-symbolizer` 及带版本后缀）→ `/usr/lib/llvm-*/bin` → Android NDK 内置 |

> 系统 `/usr/bin/llvm-symbolizer-18` 在 `DEBUGINFOD_URLS` 存在时可能联网卡住；解析器始终传 `--no-debuginfod` 并清除 `DEBUGINFOD_URLS`。

Android / HarmonyOS 录制需要宿主具备对应工具（可加入 PATH，或设置 `PA_ADB_PATH` / `PA_HDC_PATH` 显式指定）：

- Android：Android SDK Platform Tools 的 `adb`，设备开启 USB 调试；解析另需 `src-tauri/binaries/trace_processor_shell-<target-triple>`（或设置 `PA_TRACE_PROCESSOR`）；符号化建议安装 NDK 的 `llvm-symbolizer`（或设置 `PA_LLVM_SYMBOLIZER`）。
- HarmonyOS：HarmonyOS SDK 的 `hdc`（如 `~/ENV/OpenHarmonySdk/26.0.0/toolchains/hdc`）；设备需存在 `hitrace`。

## Linux 宿主使用说明

1. **以当前桌面用户运行 PerfAnalyzer，不要用 `sudo` 启动 GUI**（root 运行会脱离 Wayland/X11、D-Bus、输入法等用户会话资源，界面点击与窗口拖动可能异常）；需要录制时按本节下方「Linux 录制权限配置」为当前用户开放 tracefs/perf 权限即可。
2. 「设备环境」显示 tracebox / trace-cmd / perf / trace_processor / symbolizer / ftrace 可写状态；「录制引擎」可选 `自动`、`Perfetto tracebox`、`trace-cmd + perf`、`perf 采样`。
3. 选择目标进程（可不指定做系统级录制），点击「开始录制」；启动命令经 `sh -c` 执行。待测程序用 `profiler_sdk` 写 `trace_marker` 打点（见 `examples/linux-demo/` 与 `examples/linux-sdk-client/`；`examples/linux-demo/run_demo.sh` 可一键构建、录制并导入测试）。
4. 点击「停止录制」得到 `.pftrace`（tracebox）或 `.trace.dat` + `.perf.data`（trace-cmd），点击「导入此 Trace」。
5. 导入时可在符号目录填写未 strip 二进制所在目录（多个用 `;` 分隔），`llvm-symbolizer` 按映射路径 / basename / build-id 查找并还原符号。
6. 支持导入 `.pftrace`、`.perfetto-trace`、ftrace 文本 `.txt`/`.trace`、trace-cmd `.dat`/`.trace.dat`、`perf.data`（Perfetto v59+）；同目录 `<stem>.perf.data` 自动合并。
7. Linux 解析器会按 trace metadata 自动识别 Android 形态的 `.pftrace`（例如 Perfetto 官方 callstack_sampling 样例），并过滤非 `[Category]` 的 atrace 系统噪声。

### Linux 录制权限配置（不要用 `sudo` 启动 GUI）

以当前桌面用户运行 PerfAnalyzer（`./PerfAnalyzer_*.AppImage` 或 `perfanalyzer`），只在需要录制时为当前用户开放 tracefs / perf 权限；分析已有 Trace 不需要任何权限。

```bash
# 1) perf 采样：允许非 root 用户采样（当前值可用 cat /proc/sys/kernel/perf_event_paranoid 查看；建议 1）
sudo sysctl kernel.perf_event_paranoid=1
# 如需重启后保持
echo 'kernel.perf_event_paranoid = 1' | sudo tee /etc/sysctl.d/99-perfanalyzer.conf

# 2) ftrace：给当前用户开放 tracefs 读写（a+rwX 中的 X 只给目录/可执行文件加执行位）
sudo chmod -R a+rwX /sys/kernel/tracing

# 验证
cat /proc/sys/kernel/perf_event_paranoid    # 应为 1（或 <= 2）
test -w /sys/kernel/tracing/trace_marker && echo "tracefs writable"
```

- tracefs 是内存文件系统，`chmod` 在重启或重新挂载后会失效，需要重新执行；如需持久化，可在 systemd 的 `sys-kernel-tracing.mount` 之后执行同样的 chmod/chown（或配置开机脚本）。
- 只做 perf 采样时可跳过第 2 步；只做 `process_stats` 录制时这两步都不需要。
- **不要用 `sudo ./PerfAnalyzer_*.AppImage` 或 `sudo perfanalyzer` 启动 GUI**：root 身份会丢失当前用户的桌面会话环境（`WAYLAND_DISPLAY`/`XDG_RUNTIME_DIR` 等），并产生 root 属主的数据/配置文件，容易导致界面无法点击、窗口拖动异常等交互问题。

Linux 限制：ftrace 录制（sched/atrace）需要当前用户可写 tracefs；`perf_event_paranoid > 2` 时非 root 无法采样（配置方法见「Linux 录制权限配置」，不要用 sudo 启动 GUI）。Perfetto `process_stats` 仅将 `mem.rss`（字节）换算为 `Memory/RssMb` 入库，其他计数器暂不入库；atrace `C|pid|[Category] Name|value` 原样保留。完整 ftrace/perf 录制需在具备权限的环境验证（本机非 root 环境已验证 tracebox `process_stats` 录制启停、合成 ftrace 全链路解析、Perfetto 官方 `.pftrace`、AOSP `perf.data` 符号化）。

## macOS / Apple 使用说明

### 录制（macOS 宿主）

1. 在「设备环境」确认 `xctrace` 显示可用；未安装 Xcode / Command Line Tools 时无法录制。
2. 「录制目标」选择 `本机 macOS`。可选填「启动命令」，例如 `/tmp/perfmark_apple_client`——录制器会用 `xctrace record --launch -- <argv>` 托管启动（简单路径命令自动 exec；含 shell 元字符的命令经 `/bin/sh -c` 执行）；不填则按「目标进程」的 PID `--attach`，未选进程则 `--all-processes`。
3. 点击「开始录制」/「停止录制」，得到 `<session>.trace` 录制包及同目录 `<session>.signposts.ndjson`、`<session>.record.json`、`<session>.xctrace.log`。默认存放在应用数据目录的 `traces/recordings`，可在录制区指定绝对路径。
4. 点击「导入此 Trace」（或拖入 `.trace` 目录）解析。

### 录制（iOS 模拟器）

本机实测模拟器 `--device <UDID>` 会挂起、`--attach <宿主 pid>` 会报 `Cannot find process for provided pid`，且 `--all-processes` 叠加 Thread State Trace 会导致 dylib 重叠使 trace 无法导出。因此模拟器录制采用：

- 宿主 `xcrun xctrace record --template 'Time Profiler' --instrument 'Points of Interest' --all-processes --output <session>.trace`
- `xcrun simctl spawn <UDID> log stream --style ndjson --signpost --predicate 'category == "PointsOfInterest"'` 写入 `<session>.signposts.ndjson`
- 先启动模拟器并在模拟器内运行 App（例如 `xcrun simctl spawn <UDID> /tmp/perfmark_sim_client`），在左栏「目标进程」列表选中该 App 的宿主进程（命令行即二进制路径，不要选 `simctl spawn` 包装进程）；「录制目标」选 `iPhone ...（模拟器）`。解析时 `record.json` 的 `targetPid` 与 `targetPlatform=ios` 会自动聚焦该进程并把平台标为 iOS。

### 解析外部 `.trace`

- 在「导入 Trace」点击「选择目录」选中 `.trace` 目录，或直接把 `.trace` 拖入窗口，填写目标帧率后「导入并分析」。
- 解析器依次执行：`xctrace export --toc` 读取设备/起止时间/表结构 → 导出 `time-profile`、`thread-state`（若存在）→ 读取同名 `.signposts.ndjson`（或 sidecar 的 `signpostLog`，或 trace 内 `os-signpost` 表）→ 按目标 PID / 进程名正则过滤 → 对保留样本的十六进制帧调用 `xcrun atos -arch <arch> -o <path> -l <load-addr> <addr...>` 批量符号化 → 写入 DuckDB 并生成摘要。
- 若 trace 没有伴随 `.signposts.ndjson` 且 trace 内 `os-signpost` 表为空，解析仍会保留 Time Profiler 采样/热点与 Thread State Trace，notes 会说明 Span/Counter 为空及原因。可用环境变量或直接放置与 trace 同目录同名的 `<stem>.signposts.ndjson`。

### 已知限制（已验证）

- 开发机统一日志系统异常（`log show` 报 `The specified URL did not refer to a valid log archive`，`/var/db/diagnostics` 不存在）：`xctrace record` 总是报该错误并以退出码 2 结束，但 `.trace` 仍正常保存；trace 内 `os-signpost`/`os-log` 表为空，因此 signpost 数据依赖 `log stream` 写入的 `.signposts.ndjson`。`log stream` 本身在本机工作正常。
- `xcrun xctrace symbolicate` 无法对无 dSYM 的 trace 重新符号化（`No dSYMs were found`），因此解析器改为自行调用 `atos`；共享缓存中不存在的系统库（如 `/usr/lib/system/libsystem_m.dylib`）无法用 `-o` 读取，回退为 `模块+0xoffset`。
- Thread State Trace 提供 Running/Runnable/Blocked/Preempted/Idle 等切片，**没有** Windows 内核 CSwitch 的 `waitReason`；Blocked 的 `wait_reason` 为空。全系统/模拟器录制不含 TST，`hasSchedData=false`，CPU% 由采样权重估算并在 notes 说明。
- 物理 iOS 设备（`xcrun xctrace --device <UDID>`）**未连接真机验证**；目标下拉框会列出设备并按配对/隧道状态置灰不可用项。
- 本机模拟器录制 time-profile 对 `perfmark_sim_client` 采样数较少（采样只捕获到少量主线程样本），但 signpost Span/Counter、采样样本、热点函数与 atos 符号化端到端验证通过。

## Android 设备使用说明（adb + perfetto）

1. 连接设备并确认 `adb devices` 中状态为 `device`；左栏「设备环境」会显示 Android 设备就绪，「录制目标」下拉出现 `xxx（Android 设备）`（值为 `adb:<serial>`）。
2. 建议先在设备上启动待测应用（或在「启动命令」填写 `adb -s <serial> shell am start -n <pkg>/<activity>`），点击「开始录制」。录制器下发 Perfetto 配置：`linux.ftrace`（sched_switch / sched_waking / ftrace/print，atrace 类别 gfx/view/sched/dalvik/binder_driver，`atrace_apps` 为目标进程完整 cmdline，未知时用 `*`）、`linux.process_stats`、`linux.perf`（500Hz 全核采样，调用栈 scope 为目标 cmdline）。
3. 应用运行 2 秒以上后点击「停止录制」，录制器向 perfetto 发送 `SIGINT`，等待落盘后 `adb exec-out cat` 拉取 `/data/misc/perfetto-traces/<session>.pftrace` 到本地并删除远端文件。
4. 点击「导入此 Trace」；解析器调用 `trace_processor_shell` 提取：
   - 业务 Span：SDK 的 atrace 同步区间（`thread_execution` 轨道，名称 `[Category] Name`，支持嵌套 parent_id）与异步区间（`atrace_async_slice`，cookie 为异步 id）；
   - Counter：`FrameGpuTimeUs`（GPU）、`RssMb`（Memory）及自定义 `C|pid|name|value`；
   - 线程状态：状态映射为 Running/Runnable/Blocked/Sleep（wait_reason 取 blocked_function 或 Sleep/IOWait）；
   - CPU 采样：`perf_sample` + `stack_profile_callsite/frame/mapping`。
5. 符号化：若采样栈有未符号化帧，按模块名（如 `libfoo.so`）在「符号目录」（PDB/符号目录输入框，分号或换行分隔）查找 unstripped `.so`，调用 NDK 的 `llvm-symbolizer`（或 `PA_LLVM_SYMBOLIZER`）批量还原；找不到时回退 `模块+0x偏移`。
6. 导入后如需只看目标进程，在「进程名正则过滤」填应用包名/进程名/完整 cmdline（如 `perfmark_android_client` 或 `pmclient`）。注意 Android 进程名可能是完整路径（如 `/data/local/tmp/perfmark_android_client`），过滤会同时匹配进程名、cmdline 与线程名。

实测注意：

- `perfetto` 输出必须写 `/data/misc/perfetto-traces/`（写 `/data/local/tmp` 会 Permission denied）；
- `atrace_apps` 必须匹配 `/proc/<pid>/cmdline` 完整路径或 `*`；只写 basename（如 `pmclient`）抓不到应用事件；
- 模拟器上 `linux.perf` 在目标进程刚启动时偶发 `callstack_id` 为空（`unwind_error` 为 UNWIND_ERROR），等应用运行 1–2 秒后再停止可获得带调用栈的样本（本机验证：运行约 2 秒后 653 个样本中 26 条不同调用栈可还原 `main`、`prof::Init` 等符号）；
- 目标进程需在开始录制时已存在，才能把 `atrace_apps` 与 `linux.perf` scope 绑定到其 cmdline；若要录应用启动阶段请用 `*` 并在导入时过滤（本实现未解析时优先绑定已知进程，未知时使用 `*`）。

## HarmonyOS 设备使用说明（hdc + hitrace）

1. 连接设备并确认 `hdc list targets` 可见设备；左栏「设备环境」显示 HarmonyOS 设备就绪，「录制目标」出现 `HUAWEI Mate 60 Pro（...）（HarmonyOS 设备）`（值为 `hdc:<id>`）。
2. 点击「开始录制」：录制器执行 `hdc -t <id> shell hitrace --trace_begin --buffer_size 32768 sched graphic ohos app ace binder`；如需自定义类别，在「录制引擎」选择 `hitrace: 自定义类别` 或通过 `hitrace:sched,graphic,ohos,app,ace` 形式（引擎选择器已内置常用示例）。
3. 运行应用（或在「启动命令」填写 `hdc shell aa start -a EntryAbility -b <bundle>` 等，由宿主 sh 执行）后点击「停止录制」：`hitrace --trace_finish -o /data/local/tmp/<session>.ftrace <categories>` 后 `hdc file recv` 拉取到本地 `.ftrace`，并删除远端文件。
4. 导入解析：`trace_processor_shell` 解析 ftrace 文本（sched_switch → thread_state，tracing_mark_write → slice/counter）；业务 Span 取 `[Category] Name` 形式的 HiTrace/atrace 打点，自动滤除带 `[traceId,spanId,flags]#` 前缀的系统 HiTrace 噪声（如 `UV_TRACE`、`NotifyLooperIdleStart` 等）。
5. 进程名回退：ftrace 文本没有 cmdline，`process.name` 为空；解析器回退取主线程（tid==pid）的 comm 或首线程名作为进程名。因此导入时「进程名正则过滤」应填应用进程名/主线程名（如 `com.example.app` 的主线程 comm）。

已知限制（如实说明）：

- hitrace 采集的是设备级 ftrace 文本，**不含 perf CPU 采样**（`hasCpuSamples=false`），无法定位未插桩函数热点；CPU% 来自线程状态 Running 聚合；
- 本机（Mate 60 Pro / HarmonyOS 26）实测 shell 用户无法执行 `/data` 下自编译二进制（`/data` 挂载为 nosuid，`/mnt/debugtmp` 无权限，musl loader 也 Permission denied），因此 HarmonyOS 的 SDK 测试客户端（`examples/harmony-sdk-client/main.cpp`）未能在此设备上运行；录制器与解析器已通过系统级 hitrace（含 `tracing_mark_write` 的 HiTrace 事件、sched_switch、合成标准打点样本）端到端验证；
- `hiprofiler_cmd` 的 `ftrace-plugin` 配置在本机设备始终报 `unknown plugin: ftrace-plugin`（`hiprofiler_cmd -l` 却列出该插件名），未作为主路径；后续如需 perf 采样可继续验证 hiprofiler。

## 录制与导入流程

1. 以管理员身份运行 PerfAnalyzer（界面会显示管理员/ETW 状态）。
2. 左侧选择目标进程（可选“不指定进程”全系统录制），点击“开始录制”。
3. 运行待测程序并通过 `profiler_sdk` 业务打点（见 `examples/windows-sdk-client/`）。
4. 点击“停止录制”，得到 `*.merged.etl`（或 kernel/user 两份 ETL），点击“导入此 ETL”。
5. 必要时在导入前配置本地 PDB 目录并设置目标 FPS，解析完成后查看体检摘要与异常锚点。
6. 右侧配置模型（OpenAI 兼容接口，如 `https://api.deepseek.com/v1`、`deepseek-chat`），点击异常锚点“让 AI 诊断此卡顿”。

## 测试

Windows：

```powershell
cd src-tauri
cargo test --test e2e                     # Mock 闭环 + 安全校验 + 8KB 裁剪
# 可选：真实 ETL 解析测试
$env:PA_TEST_ETL = 'D:\path\to\trace.etl'
cargo test --test e2e optional_real_etl_parse -- --nocapture
# 可选：真实录制端到端测试（需管理员 + 编译好的 profiler_sdk 客户端）
$env:PA_TEST_CLIENT = 'D:\path\to\perfmark_client.exe'
cargo test --test recorder_e2e -- --nocapture
```

macOS（应用目录内命令）：

```bash
cd src-tauri
cargo test                                  # 单元测试 + Mock 闭环 + Apple 存储/工具测试
# 可选：解析已有 .trace（可再指定 PA_TEST_XCTRACE_SIGNPOSTS）
PA_TEST_XCTRACE=/path/to/record.trace cargo test --test apple_e2e optional_real_xctrace_parse -- --nocapture
# 可选：宿主录制端到端（需先编译示例客户端，见 examples/apple-sdk-client/README.md）
PA_TEST_APPLE_CLIENT=/tmp/perfmark_apple_client cargo test --test apple_e2e optional_host_recording_e2e -- --nocapture
# 可选：iOS 模拟器录制端到端（需已启动的模拟器 UDID）
PA_TEST_SIM_UDID=54A021FD-0982-4B0E-AAA5-74356CFC4267 PA_TEST_SIM_CLIENT=/tmp/perfmark_sim_client \
  cargo test --test apple_e2e optional_simulator_recording_e2e -- --nocapture
```

Android / HarmonyOS（跨平台测试，不依赖设备也可跑合成 ParseTrace 入库/摘要/查询）：

```bash
cd src-tauri
cargo test --test mobile_e2e                     # 合成 Android Trace 闭环 + 可选设备测试自动跳过
# 可选：解析已有 Android / HarmonyOS Trace
PA_TEST_ANDROID_TRACE=/tmp/pa_perf.pftrace cargo test --test mobile_e2e optional_parse_android_trace_file -- --nocapture
PA_TEST_HARMONY_TRACE=/tmp/pa_h2.ftrace cargo test --test mobile_e2e optional_parse_harmony_trace_file -- --nocapture
# 可选：真实 Android 录制端到端（模拟器 emulator-5554，客户端已推送为 /data/local/tmp/perfmark_android_client）
PA_TEST_ANDROID_DEVICE=emulator-5554 \
PA_TEST_ANDROID_CMD="adb -s emulator-5554 shell /data/local/tmp/perfmark_android_client" \
PA_TEST_ANDROID_PROCESS="perfmark_android_client" \
PA_TEST_ANDROID_SYMBOL_DIR=/tmp \
  cargo test --test mobile_e2e optional_real_android_recording -- --nocapture
# 可选：真实 HarmonyOS 录制端到端
PA_TEST_HARMONY_DEVICE=FMR0223C13000138 \
  cargo test --test mobile_e2e optional_real_harmony_recording -- --nocapture
```

Linux（解析测试需要 `trace_processor_shell`，通过 `PA_TRACE_PROCESSOR` 指定；未设置时相关测试跳过）：

```bash
cd src-tauri
PA_TRACE_PROCESSOR=../src-tauri/binaries/trace_processor_shell cargo test --lib
PA_TRACE_PROCESSOR=../src-tauri/binaries/trace_processor_shell cargo test --test e2e
# 可选：真实 .pftrace / perf.data（+ 符号目录）/ tracebox process_stats 录制
PA_TRACE_PROCESSOR=... PA_TEST_PFTFILE=/path/callstack_sampling.pftrace \
  cargo test --test e2e optional_real_pftrace_parse -- --nocapture
PA_TRACE_PROCESSOR=... PA_TEST_PERF_DATA=/path/perf.data PA_TEST_SYMDIR=/path/to/unstripped \
  cargo test --test e2e optional_real_perf_data_parse -- --nocapture
PA_TRACE_PROCESSOR=... PA_TEST_TRACEBOX=/path/to/tracebox \
  cargo test --test e2e optional_tracebox_process_stats_record -- --nocapture
```

Android 测试客户端源码见 `examples/android-sdk-client/main.cpp`（使用 `profiler_sdk` 的 atrace 打点）：编译命令

```bash
NDK=$HOME/ENV/AndroidSdk/ndk/27.1.12297006
$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android28-clang++ -std=c++17 -O2 \
  -I profiler_sdk/include profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_android.cpp \
  examples/android-sdk-client/main.cpp -ldl -static-libstdc++ -o /tmp/perfmark_android_client
adb push /tmp/perfmark_android_client /data/local/tmp/perfmark_android_client
```

HarmonyOS 测试客户端源码见 `examples/harmony-sdk-client/main.cpp`（使用 `OH_HiTrace_*`）。本机无法在设备执行自编译二进制（见上），仅保留源码与交叉编译说明：

```bash
OHOS=$HOME/ENV/OpenHarmonySdk/26.0.0
$OHOS/native/llvm/bin/aarch64-unknown-linux-ohos-clang++ -std=c++17 -O2 --target=aarch64-linux-ohos \
  --sysroot=$OHOS/native/sysroot \
  -I profiler_sdk/include profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_harmony.cpp \
  examples/harmony-sdk-client/main.cpp -lhitrace_ndk.z -o /tmp/perfmark_harmony_client
```

Windows profiler_sdk 测试客户端示例见 `examples/windows-sdk-client/`；Apple 测试客户端见 `examples/apple-sdk-client/`。

## 目录结构

```text
plan/                       需求与分阶段文档
profiler_sdk/               六端打点 SDK（已有）
examples/windows-sdk-client/ Windows 测试客户端源码
examples/apple-sdk-client/  Apple（macOS/iOS 模拟器）测试客户端源码
examples/linux-sdk-client/ Linux 测试客户端源码
examples/linux-demo/     Linux 性能打点示例（含一键录制/导入脚本）
examples/demo/mobile/   Flutter 移动三端（Android/iOS/HarmonyOS）示例，复用 profiler_sdk 打点
scripts/fetch-perfetto.sh    下载 Perfetto v59.1 tracebox / trace_processor_shell 到 src-tauri/binaries/
src/                        React 前端（三栏工作台、AI 流式诊断、报告）
src-tauri/                  Tauri Rust 后端
  src/recorder/mod.rs       平台录制器门面
  src/recorder/windows.rs   Windows ETW 录制器
  src/recorder/apple.rs     macOS / iOS 模拟器 xctrace 录制器
  src/recorder/linux.rs     Linux Perfetto tracebox / trace-cmd / perf 录制器
  src/recorder/android.rs   Android adb + perfetto 录制器
  src/recorder/harmony.rs   HarmonyOS hdc + hitrace 录制器
  src/recorder/device_tools.rs 跨平台外部工具探测、设备枚举与进程列表工具
  src/parser/etw_windows.rs ETL 解析与 DbgHelp 符号还原
  src/parser/xctrace.rs     .trace 解析（xctrace export / signpost / atos 符号化）
  src/parser/perfetto.rs    Android/HarmonyOS .pftrace/.ftrace/.htrace 解析（trace_processor_shell + llvm-symbolizer）
  src/parser/perfetto_linux.rs Linux Trace 解析（trace_processor_shell + ELF PT_LOAD 地址修正 + llvm-symbolizer + perf.data/trace.dat）
  src/storage/              DuckDB schema/写入/摘要与 5 个查询工具
  src/mock.rs               合成示例 Trace
  tests/                    后端测试
```

## 说明与限制

* 平台支持范围见上方矩阵：Windows `.etl`、macOS/iOS 模拟器 `.trace`、Android `.pftrace`（模拟器实测）与 HarmonyOS `.ftrace`（Mate 60 Pro 实测系统级 hitrace）已验证；iOS 物理真机录制未验证；HarmonyOS SDK 测试客户端因设备权限限制未能在设备运行，仅验证了系统级 hitrace 与合成业务打点解析；Linux 宿主已实现 tracebox / trace-cmd / perf 录制与 `.pftrace`/ftrace 文本/`.perf.data` 解析；本机非 root 环境（`perf_event_paranoid=4`、tracefs 仅 root 可写）未能验证真实 ftrace/perf 录制，完整录制需在 root 或具备权限的环境复验。`perf.data` 需 Perfetto v59+；trace-cmd `.trace.dat` 转换需系统安装 `trace-cmd`。
* 录制前若系统已有其它工具创建的 `NT Kernel Logger` 会话，程序会尝试停止并重试一次；仍失败时请关闭冲突工具（如 WPR/xperf/WPA 实时录制）后重试。
* 在部分环境（如 WPR 报 `Cannot change thread mode after it is set`）下 `wpr.exe` 无法正常启停，因此本实现改用原生 ETW API 双会话 + `xperf -merge`，该路径已在 Windows 10 19045 上验证通过。
* 未采集到调度（CSwitch）或 CPU 采样数据时，摘要会在 `dataNotes` 明确标注，AI 系统提示要求模型不得臆测缺失维度。
