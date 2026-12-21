#!/usr/bin/env bash
# 在 Linux 上录制 Electron PC demo 的启动 + 5 秒性能数据，并导入 PerfAnalyzer 解析链路。
#
# 用法：
#   examples/demo/pc/record_demo.sh [输出.pftrace] [--import]
#
# - 默认输出 /tmp/pc-demo.pftrace
# - 默认 demo 启动后运行 5 秒（PC_DEMO_DURATION_MS 可覆盖）
# - tracebox 配置：
#   * 有 tracefs 权限：ftrace(sched_switch/sched_waking/ftrace/print) + process_stats
#     + 有 perf 权限时追加 linux.perf（scope=electron），可采集 SDK 业务 Span/Counter/调度/采样
#   * 无 tracefs 权限：降级为 process_stats-only（仅进程/内存统计），仍生成合法 .pftrace
# - --import：调用 cargo test（e2e::optional_real_pftrace_parse）写入 DuckDB 并打印摘要
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
OUT="${1:-/tmp/pc-demo.pftrace}"
DO_IMPORT=0
if [ "${2:-}" = "--import" ] || [ "${1:-}" = "--import" ]; then
  DO_IMPORT=1
  if [ "${1:-}" = "--import" ]; then OUT="/tmp/pc-demo.pftrace"; fi
fi

unset ELECTRON_RUN_AS_NODE || true

# 在 sudo 下运行时：录制/Electron 需要 root 权限（trace_marker/tracefs），
# 但 npm / cargo 等构建与导入步骤应以原用户身份执行，避免在仓库留下 root 属主文件。
TARGET_USER="${SUDO_USER:-$(id -un)}"
TARGET_HOME="$(getent passwd "$TARGET_USER" 2>/dev/null | cut -d: -f6 || true)"
if [ -z "$TARGET_HOME" ]; then
  if [ "$TARGET_USER" = "root" ] || [ -z "${SUDO_USER:-}" ]; then
    TARGET_HOME="${HOME:-/root}"
  else
    TARGET_HOME="/home/$TARGET_USER"
  fi
fi
RUN_AS_TARGET=0
if [ "$(id -u)" -eq 0 ] && [ "$TARGET_USER" != "root" ]; then
  RUN_AS_TARGET=1
fi

run_as_target() {
  if [ "$RUN_AS_TARGET" -eq 1 ]; then
    if command -v runuser >/dev/null 2>&1; then
      runuser -u "$TARGET_USER" -- env HOME="$TARGET_HOME" "$@"
    else
      sudo -u "$TARGET_USER" env HOME="$TARGET_HOME" "$@"
    fi
  else
    "$@"
  fi
}

# 保留用户图形会话的 Xauthority（sudo 默认可能丢失），减少 X11 授权告警；
# 若没有可用授权，下面的 xvfb 分支会兜底。
if [ "$RUN_AS_TARGET" -eq 1 ] && [ -z "${XAUTHORITY:-}" ]; then
  SUDO_UID_NUM="${SUDO_UID:-}"
  if [ -n "$SUDO_UID_NUM" ] && [ -d "/run/user/$SUDO_UID_NUM" ]; then
    for auth in /run/user/"$SUDO_UID_NUM"/.mutter-Xwaylandauth.*; do
      if [ -r "$auth" ]; then
        export XAUTHORITY="$auth"
        break
      fi
    done
  fi
fi

TRACEBOX="${PA_TRACEBOX:-$ROOT/src-tauri/binaries/tracebox}"
if [ ! -x "$TRACEBOX" ]; then
  TRACEBOX="$(command -v tracebox || true)"
fi
if [ -z "$TRACEBOX" ] || [ ! -x "$TRACEBOX" ]; then
  echo "未找到 tracebox：请先运行 scripts/fetch-perfetto.sh，或设置 PA_TRACEBOX 指向 tracebox。" >&2
  exit 1
fi

if ! command -v node >/dev/null 2>&1 || ! command -v npm >/dev/null 2>&1; then
  echo "未找到 node / npm：请先安装 Node.js（建议 20+）。" >&2
  exit 1
fi

# 准备 Electron 依赖与原生模块（npm install 在存在 binding.gyp 时会自动执行 node-gyp rebuild）。
if [ ! -x "$SCRIPT_DIR/node_modules/.bin/electron" ]; then
  echo "安装 Electron 依赖（npm install）..."
  (cd "$SCRIPT_DIR" && run_as_target npm install)
fi
if [ ! -f "$SCRIPT_DIR/build/Release/profiler_node.node" ]; then
  echo "编译 profiler_sdk 原生模块（npm run build:native）..."
  (cd "$SCRIPT_DIR" && run_as_target npm run build:native)
fi
ELECTRON_BIN="$SCRIPT_DIR/node_modules/.bin/electron"

# tracefs 写权限检测（ftrace 数据源）
FTRACE=0
for base in /sys/kernel/tracing /sys/kernel/debug/tracing; do
  if [ -w "$base/trace_marker" ] && [ -w "$base/events/sched/sched_switch/enable" ]; then
    FTRACE=1
    break
  fi
done

# perf 权限检测
PERF=0
if [ "$(id -u)" -eq 0 ]; then
  PERF=1
else
  PARANOID="$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 99)"
  if [ "$PARANOID" -ge -1 ] && [ "$PARANOID" -le 2 ]; then
    PERF=1
  fi
fi

WORK="$(mktemp -d /tmp/pc-demo-record.XXXXXX)"
TRACEBOX_PID=""
cleanup() {
  if [ -n "$TRACEBOX_PID" ] && kill -0 "$TRACEBOX_PID" 2>/dev/null; then
    kill -TERM "$TRACEBOX_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

CFG="$WORK/pc-demo.pbtxt"
{
  echo 'buffers { size_kb: 32768 fill_policy: DISCARD }'
  if [ "$FTRACE" -eq 1 ]; then
    cat <<'PBTXT'
data_sources {
  config {
    name: "linux.ftrace"
    ftrace_config {
      ftrace_events: "sched/sched_switch"
      ftrace_events: "sched/sched_waking"
      ftrace_events: "ftrace/print"
      buffer_size_kb: 8192
    }
  }
}
PBTXT
  fi
  cat <<'PBTXT'
data_sources {
  config {
    name: "linux.process_stats"
    process_stats_config {
      scan_all_processes_on_start: true
      proc_stats_poll_ms: 250
      record_thread_names: true
    }
  }
}
PBTXT
  if [ "$PERF" -eq 1 ]; then
    cat <<'PBTXT'
data_sources {
  config {
    name: "linux.perf"
    perf_event_config {
      timebase { counter: SW_CPU_CLOCK frequency: 99 timestamp_clock: PERF_CLOCK_BOOTTIME }
      callstack_sampling {
        scope { target_cmdline: "electron" }
        kernel_frames: false
      }
      ignore_open_failure: true
      ring_buffer_pages: 1024
    }
  }
}
PBTXT
  fi
} > "$CFG"

rm -f "$OUT"
if ! "$TRACEBOX" --background-wait --txt -c "$CFG" -o "$OUT" \
  >"$WORK/tracebox.out" 2>"$WORK/tracebox.err"; then
  echo "tracebox 启动失败：" >&2
  cat "$WORK/tracebox.err" >&2 || true
  exit 1
fi
TRACEBOX_PID="$(awk 'NF {print $1; exit}' "$WORK/tracebox.out")"
case "$TRACEBOX_PID" in
  ''|*[!0-9]*)
    echo "tracebox 未返回有效后台 PID：" >&2
    cat "$WORK/tracebox.out" >&2 || true
    cat "$WORK/tracebox.err" >&2 || true
    exit 1
    ;;
esac

echo "开始录制（tracebox pid=$TRACEBOX_PID，ftrace=$FTRACE，perf=$PERF）..."
sleep 0.3

export PC_DEMO_DURATION_MS="${PC_DEMO_DURATION_MS:-5000}"
ELECTRON_ARGS=(--no-sandbox --disable-gpu "$SCRIPT_DIR")
if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
  if command -v xvfb-run >/dev/null 2>&1; then
    echo "未检测到图形显示，使用 xvfb-run 运行 Electron..."
    ELECTRON_CMD=(xvfb-run -a "$ELECTRON_BIN" "${ELECTRON_ARGS[@]}")
  else
    echo "[warn] 未检测到 DISPLAY / WAYLAND_DISPLAY，且未找到 xvfb-run；Electron 可能无法创建窗口。" >&2
    ELECTRON_CMD=("$ELECTRON_BIN" "${ELECTRON_ARGS[@]}")
  fi
else
  ELECTRON_CMD=("$ELECTRON_BIN" "${ELECTRON_ARGS[@]}")
fi

if command -v timeout >/dev/null 2>&1; then
  if ! timeout 60s "${ELECTRON_CMD[@]}" >"$WORK/electron.out" 2>"$WORK/electron.err"; then
    echo "Electron demo 运行失败：" >&2
    cat "$WORK/electron.out" >&2 || true
    cat "$WORK/electron.err" >&2 || true
    exit 1
  fi
else
  if ! "${ELECTRON_CMD[@]}" >"$WORK/electron.out" 2>"$WORK/electron.err"; then
    echo "Electron demo 运行失败：" >&2
    cat "$WORK/electron.out" >&2 || true
    cat "$WORK/electron.err" >&2 || true
    exit 1
  fi
fi
cat "$WORK/electron.out"
if [ "${PC_DEMO_VERBOSE:-0}" = "1" ]; then
  cat "$WORK/electron.err" >&2
fi

# demo 会自动退出（5 秒负载后）；再停止 tracebox 并等待输出落盘
sleep 0.3
kill -TERM "$TRACEBOX_PID" 2>/dev/null || true
for _ in $(seq 1 100); do
  if ! kill -0 "$TRACEBOX_PID" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
if kill -0 "$TRACEBOX_PID" 2>/dev/null; then
  kill -KILL "$TRACEBOX_PID" 2>/dev/null || true
  sleep 0.2
fi
TRACEBOX_PID=""

for _ in $(seq 1 50); do
  if [ -s "$OUT" ]; then
    break
  fi
  sleep 0.1
done
if [ ! -s "$OUT" ]; then
  echo "录制失败：未生成非空文件 $OUT" >&2
  cat "$WORK/tracebox.err" >&2 || true
  exit 1
fi

if [ "$RUN_AS_TARGET" -eq 1 ]; then
  chmod 0644 "$OUT" 2>/dev/null || true
fi
echo "录制完成：$OUT（$(stat -c%s "$OUT") bytes）"
if [ "$FTRACE" -eq 0 ]; then
  cat >&2 <<'MSG'
[注意] 当前用户无法写入 tracefs（/sys/kernel/tracing 或 /sys/kernel/debug/tracing）。
       本次使用 process_stats-only 配置：.pftrace 包含 Electron 进程/线程与 mem.rss 内存计数器，
       但不包含 profiler_sdk trace_marker 业务 Span、sched 线程状态与 CPU 采样。
       需要完整业务打点请以 root 运行（sudo examples/demo/pc/record_demo.sh），
       或为当前用户开放 tracefs 写权限后重跑。
MSG
fi

if [ "$DO_IMPORT" -eq 1 ]; then
  TP="${PA_TRACE_PROCESSOR:-$ROOT/src-tauri/binaries/trace_processor_shell}"
  if [ ! -x "$TP" ]; then
    TP="$(command -v trace_processor_shell || true)"
  fi
  if [ -z "$TP" ] || [ ! -x "$TP" ]; then
    echo "未找到 trace_processor_shell，无法执行导入测试；请先运行 scripts/fetch-perfetto.sh。" >&2
    exit 1
  fi
  CARGO="$(command -v cargo || true)"
  if [ -z "$CARGO" ]; then
    for cand in "$HOME/.cargo/bin/cargo" "$TARGET_HOME/.cargo/bin/cargo" "/root/.cargo/bin/cargo"; do
      if [ -x "$cand" ]; then
        CARGO="$cand"
        break
      fi
    done
  fi
  if [ -z "$CARGO" ]; then
    echo "未找到 cargo（已检查 PATH、$HOME/.cargo/bin、$TARGET_HOME/.cargo/bin、/root/.cargo/bin），无法执行导入测试。" >&2
    exit 1
  fi
  if [ "$FTRACE" -eq 1 ]; then
    EXPECT_PC_DEMO=1
  else
    EXPECT_PC_DEMO=0
  fi
  # 以原用户身份运行 cargo test，避免 sudo 下 PATH/HOME 变化及生成 root 属主的 target 产物。
  if [ "$RUN_AS_TARGET" -eq 1 ]; then
    chmod 0644 "$OUT" 2>/dev/null || true
    TEST_PATH="$TARGET_HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:$PATH"
    CARGO_ENV=(HOME="$TARGET_HOME" PATH="$TEST_PATH")
    if [ -d "$TARGET_HOME/.cargo" ]; then CARGO_ENV+=(CARGO_HOME="$TARGET_HOME/.cargo"); fi
    if [ -d "$TARGET_HOME/.rustup" ]; then CARGO_ENV+=(RUSTUP_HOME="$TARGET_HOME/.rustup"); fi
    CARGO_ENV+=(PA_TRACE_PROCESSOR="$TP" PA_TEST_PFTFILE="$OUT")
    if [ "$EXPECT_PC_DEMO" = "1" ]; then
      CARGO_ENV+=(PA_TEST_EXPECT_PC_DEMO=1)
    else
      CARGO_ENV+=(PA_TEST_EXPECT_PC_DEMO=0)
    fi
    run_as_target env "${CARGO_ENV[@]}" "$CARGO" test \
      --manifest-path "$ROOT/src-tauri/Cargo.toml" --test e2e \
      optional_real_pftrace_parse -- --nocapture
  else
    if [ "$EXPECT_PC_DEMO" = "1" ]; then
      PA_TRACE_PROCESSOR="$TP" PA_TEST_PFTFILE="$OUT" PA_TEST_EXPECT_PC_DEMO=1 \
        "$CARGO" test --manifest-path "$ROOT/src-tauri/Cargo.toml" --test e2e \
        optional_real_pftrace_parse -- --nocapture
    else
      PA_TRACE_PROCESSOR="$TP" PA_TEST_PFTFILE="$OUT" PA_TEST_EXPECT_PC_DEMO=0 \
        "$CARGO" test --manifest-path "$ROOT/src-tauri/Cargo.toml" --test e2e \
        optional_real_pftrace_parse -- --nocapture
    fi
  fi
else
  echo "导入方式（命令行流程测试）："
  echo "  PA_TRACE_PROCESSOR=\"$ROOT/src-tauri/binaries/trace_processor_shell\" PA_TEST_PFTFILE=\"$OUT\" \\"
  echo "    cargo test --manifest-path \"$ROOT/src-tauri/Cargo.toml\" --test e2e optional_real_pftrace_parse -- --nocapture"
fi
