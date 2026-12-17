#!/usr/bin/env bash
# 下载 Perfetto Linux 独立工具（tracebox / trace_processor_shell）到 src-tauri/binaries/。
# 用法：scripts/fetch-perfetto.sh [v59.1] [linux-amd64|linux-arm64]
# 说明：工具不随仓库提交；App 运行时可在应用目录、src-tauri/binaries、PATH 中查找，
#       也可用环境变量 PA_TRACEBOX / PA_TRACE_PROCESSOR 指定。
set -euo pipefail

VERSION="${1:-v59.1}"
ARCH="${2:-linux-amd64}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT/src-tauri/binaries"
mkdir -p "$OUT_DIR"

declare -A SHA
if [ "$ARCH" = "linux-amd64" ]; then
  SHA[trace_processor_shell]="2434129a3af4dc9e2034a476f7b76447b490975213e301769310d3bd0d5d6458"
  SHA[tracebox]="e017b1496d2ce588b97ddebcfc240f62dbf40c0ab65f596af4dd0a5fdf55a352"
elif [ "$ARCH" = "linux-arm64" ]; then
  SHA[trace_processor_shell]="a08e4836171c87be3ba5834eef3489aa8803476d35f292ed7feaccae252747d0"
  SHA[tracebox]="3773a08e4b2cc1d7284498dcca9b2fd4eea85c9b9ce65fe290ca6a818f78f84a"
else
  echo "不支持的架构：$ARCH（可选 linux-amd64 / linux-arm64）" >&2
  exit 1
fi

BASE="https://commondatastorage.googleapis.com/perfetto-luci-artifacts/${VERSION}/${ARCH}"

fetch() {
  local name="$1" dest="$OUT_DIR/$1"
  if [ -x "$dest" ] && echo "${SHA[$name]}  $dest" | sha256sum -c --status 2>/dev/null; then
    echo "[skip] $name 已存在且校验通过"
    return
  fi
  local tmp="${dest}.download"
  echo "[get ] $BASE/$name -> $dest"
  curl -fL --retry 3 --retry-delay 2 -o "$tmp" "$BASE/$name"
  echo "${SHA[$name]}  $tmp" | sha256sum -c -
  mv "$tmp" "$dest"
  chmod +x "$dest"
}

fetch trace_processor_shell
fetch tracebox

cat <<MSG

完成。已安装：
  $OUT_DIR/trace_processor_shell
  $OUT_DIR/tracebox

可选环境变量：
  PA_TRACE_PROCESSOR=/path/to/trace_processor_shell
  PA_TRACEBOX=/path/to/tracebox
  PA_LLVM_SYMBOLIZER=/path/to/llvm-symbolizer

注意：录制 ftrace（sched / atrace）需要 root 或 tracefs 写权限；非 root 只能进行
process_stats 录制或（在 perf_event_paranoid <= 2 时）perf 采样。
MSG
