#!/usr/bin/env bash
# 一键构建/运行 Linux 性能打点 demo，并用 Perfetto tracebox 录制 .pftrace 文件。
#
# 用法：
#   examples/linux-demo/run_demo.sh [输出.pftrace] [--import]
#
# - 默认输出 /tmp/linux-demo.pftrace
# - --import：录制完成后调用 cargo test（e2e::optional_real_pftrace_parse）把文件导入
#   DuckDB 并打印体检摘要
#
# 权限：
# - 以 root 运行（或已为当前用户开放 tracefs 写权限）时，录制 linux.ftrace
#   sched_switch/sched_waking/ftrace/print + process_stats + linux.perf，可录到
#   profiler_sdk 业务 Span/Counter、线程调度与 CPU 采样。
# - 非 root 且无法写 tracefs 时自动降级为 process_stats-only（只含进程/内存 RSS 统计），
#   仍会生成合法 .pftrace 并可用于验证录制/导入链路。
# - 环境变量 PA_TRACEBOX / PA_TRACE_PROCESSOR 可覆盖工具路径；LINUX_DEMO_BIN 可覆盖 demo 可执行文件路径。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${1:-/tmp/linux-demo.pftrace}"
DO_IMPORT=0
if [ "${2:-}" = "--import" ] || [ "${1:-}" = "--import" ]; then
  DO_IMPORT=1
  if [ "${1:-}" = "--import" ]; then OUT="/tmp/linux-demo.pftrace"; fi
fi

BIN="${LINUX_DEMO_BIN:-/tmp/linux-demo}"
TRACEBOX="${PA_TRACEBOX:-$ROOT/src-tauri/binaries/tracebox}"
if [ ! -x "$TRACEBOX" ]; then
  TRACEBOX="$(command -v tracebox || true)"
fi
if [ -z "$TRACEBOX" ] || [ ! -x "$TRACEBOX" ]; then
  echo "未找到 tracebox：请先运行 scripts/fetch-perfetto.sh，或设置 PA_TRACEBOX 指向 tracebox。" >&2
  exit 1
fi

# 构建 demo（每次覆盖编译，保证是最新源码）
if ! command -v g++ >/dev/null 2>&1; then
  echo "未找到 g++，请先安装 g++ / build-essential。" >&2
  exit 1
fi
mkdir -p "$(dirname "$BIN")"
if ! g++ -std=c++17 -O1 -g -I "$ROOT/profiler_sdk/include" \
  -o "$BIN" "$ROOT/examples/linux-demo/main.cpp" \
  "$ROOT/profiler_sdk/src/profiler_core.cpp" "$ROOT/profiler_sdk/src/backend_linux.cpp" \
  -lpthread; then
  echo "编译 linux-demo 失败。" >&2
  exit 1
fi

# 检测 tracefs 写权限（ftrace 数据源）
FTRACE=0
for base in /sys/kernel/tracing /sys/kernel/debug/tracing; do
  if [ -w "$base/trace_marker" ] && [ -w "$base/events/sched/sched_switch/enable" ]; then
    FTRACE=1
    break
  fi
done

# 检测 perf 权限（perf_event_open：root 或 perf_event_paranoid <= 2）
PERF=0
if [ "$(id -u)" -eq 0 ]; then
  PERF=1
else
  PARANOID="$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 99)"
  if [ "$PARANOID" -ge -1 ] && [ "$PARANOID" -le 2 ]; then
    PERF=1
  fi
fi

WORK="$(mktemp -d /tmp/linux-demo-record.XXXXXX)"
TRACEBOX_PID=""
cleanup() {
  if [ -n "$TRACEBOX_PID" ] && kill -0 "$TRACEBOX_PID" 2>/dev/null; then
    kill -TERM "$TRACEBOX_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

CFG="$WORK/demo.pbtxt"
{
  echo 'buffers { size_kb: 32768 fill_policy: DISCARD }'
  if [ "$FTRACE" -eq 1 ]; then
    cat <<'EOF'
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
EOF
  fi
  cat <<'EOF'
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
EOF
  if [ "$PERF" -eq 1 ]; then
    BIN_BASE="$(basename "$BIN" | sed 's/"/\\"/g')"
    cat <<EOF
data_sources {
  config {
    name: "linux.perf"
    perf_event_config {
      timebase { counter: SW_CPU_CLOCK frequency: 99 timestamp_clock: PERF_CLOCK_BOOTTIME }
      callstack_sampling {
        scope { target_cmdline: "$BIN_BASE" }
        kernel_frames: false
      }
      ignore_open_failure: true
      ring_buffer_pages: 1024
    }
  }
}
EOF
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

echo "录制中（tracebox pid=$TRACEBOX_PID，ftrace=$FTRACE，perf=$PERF）..."
# 等数据源稳定后运行 demo（demo 约 6~7 秒）
sleep 0.3
"$BIN"

# 停止 tracebox 并等待输出落盘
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

echo "录制完成：$OUT（$(stat -c%s "$OUT") bytes）"
if [ "$FTRACE" -eq 0 ]; then
  cat >&2 <<'EOF'
[注意] 当前用户无法写入 tracefs（/sys/kernel/tracing 或 /sys/kernel/debug/tracing）。
       本次使用 process_stats-only 配置：文件包含进程/线程与 mem.rss 内存计数器，
       但不包含 profiler_sdk trace_marker 业务 Span、sched 线程状态与 CPU 采样。
       需要完整业务打点请以 root 运行本脚本（sudo examples/linux-demo/run_demo.sh），
       或为当前用户开放 tracefs 写权限后重跑。
EOF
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
  if [ -z "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ]; then
    CARGO="$HOME/.cargo/bin/cargo"
  fi
  if [ -z "$CARGO" ]; then
    echo "未找到 cargo，无法执行导入测试。" >&2
    exit 1
  fi
  PA_TRACE_PROCESSOR="$TP" PA_TEST_PFTFILE="$OUT" \
    "$CARGO" test --manifest-path "$ROOT/src-tauri/Cargo.toml" --test e2e \
    optional_real_pftrace_parse -- --nocapture
else
  echo "导入方式（命令行流程测试）："
  echo "  PA_TRACE_PROCESSOR=\"\$ROOT/src-tauri/binaries/trace_processor_shell\" PA_TEST_PFTFILE=\"$OUT\" \\"
  echo "    cargo test --manifest-path \"$ROOT/src-tauri/Cargo.toml\" --test e2e optional_real_pftrace_parse -- --nocapture"
fi
