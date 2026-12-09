#!/usr/bin/env bash
# 同源同网络吞吐基准：OpenTDM 与 aria2、Gopeed、curl 在同一本地受控服务下对比。
# 用法：scripts/bench/run.sh <场景名> <size-mib> <rate-mbps> <slow-every> [connections]
# 工具位置由 BENCH_TOOLS（默认 /tmp/bench）指定，需含 aria2/aria2c 与 gopeed/*/gopeed；缺少的工具会被跳过。
set -uo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
tools="${BENCH_TOOLS:-/tmp/bench}"
scenario="$1"; size="$2"; rate="$3"; slow="$4"; conns="${5:-16}"
port=18080
work="${BENCH_WORK:-$HOME/.cache/opentdm-bench}"
mkdir -p "$work"
export PATH="$HOME/.cargo/bin:$PATH"
server_pid=""
start_server() {
  python3 "$root/scripts/bench/server.py" --port "$port" --size-mib "$size" --rate-mbps "$rate" --slow-every "$slow" &
  server_pid=$!
  sleep 1
}
stop_server() { [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null; wait "$server_pid" 2>/dev/null; server_pid=""; }
trap stop_server EXIT
report() { echo "RESULT scenario=$scenario tool=$1 connections=$2 seconds=$3 MBps=$(python3 -c "print(round($size/$3,2))")"; }
url="http://127.0.0.1:$port/file.bin"

start_server
start=$(date +%s.%N)
(cd "$root" && OPENTDM_BENCH_URL="$url" OPENTDM_BENCH_CONNECTIONS="$conns" TMPDIR="$work" cargo test --release -p opentdm-app --lib benchmark_throughput -- --ignored --nocapture 2>&1 | grep "^BENCH" | sed "s/^/[$scenario] /")
stop_server

if [ -x "$tools/aria2/aria2c" ]; then
  start_server
  rm -f "$work/aria2.bin"
  start=$(date +%s.%N)
  "$tools/aria2/aria2c" -q -x "$conns" -s "$conns" -k 1M --allow-overwrite=true --file-allocation=none -d "$work" -o aria2.bin "$url"
  end=$(date +%s.%N)
  report aria2 "$conns" "$(python3 -c "print(round($end-$start,2))")"
  stop_server
fi

gopeed_bin="$(ls "$tools"/gopeed/*/gopeed 2>/dev/null | head -1)"
if [ -n "$gopeed_bin" ]; then
  start_server
  rm -f "$work/gopeed.bin"
  "$gopeed_bin" -A 127.0.0.1 -P 19999 -d "$work/gopeed-data" >/dev/null 2>&1 &
  gp=$!
  sleep 2
  python3 "$root/scripts/bench/gopeed_client.py" 19999 "$url" "$work" "$conns" "$size" "$scenario" 
  kill $gp 2>/dev/null; wait $gp 2>/dev/null
  stop_server
fi

start_server
start=$(date +%s.%N)
curl -s -o "$work/curl.bin" "$url"
end=$(date +%s.%N)
report curl 1 "$(python3 -c "print(round($end-$start,2))")"
stop_server
