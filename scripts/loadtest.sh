#!/usr/bin/env bash
# Equipment-log load test (docs/LOADTEST.md): EQUIP implicit-FTPS equipment, Daemun as the
# gateway, USERS analysts following the logs over SFTP. Stops everything when the test's
# processes together pass MEM_LIMIT_MB or its folder passes DISK_LIMIT_MB.
#
#   EQUIP=40 USERS=15 PER_USER=10 DURATION=120 scripts/loadtest.sh
#
# Needs: cargo build --release -p daemun && cargo build --release -p daemun-server --example equipment_bench
set -euo pipefail

EQUIP=${EQUIP:-40}
USERS=${USERS:-15}
PER_USER=${PER_USER:-10}
DURATION=${DURATION:-120}
INTERVAL_MS=${INTERVAL_MS:-300}
LINES=${LINES:-3}                    # lines each equipment writes per interval
MODE=${MODE:-reopen}                 # reopen: open/read/close each time; handle: keep it open
MLST=${MLST:-on}                     # off: equipment without MLST (vsftpd-like)
LIST_CACHE=${LIST_CACHE:-0s}           # share option list_cache (Daemun default 5s)
MAX_CONN=${MAX_CONN:-4}                # share option max_connections (Daemun default 4)
MEM_LIMIT_MB=${MEM_LIMIT_MB:-700}
DISK_LIMIT_MB=${DISK_LIMIT_MB:-1024}
SSH_PORT=${SSH_PORT:-22990}
BASE_PORT=${BASE_PORT:-20990}
WORK=${WORK:-$(mktemp -d)}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${BIN:-$ROOT/target/release}
BENCH=${BENCH:-$ROOT/target/release/examples/equipment_bench}

# Equipment logs roll over by size; keep them, both generations, within a third of the disk limit.
CAP_KB=${CAP_KB:-$(( DISK_LIMIT_MB * 1024 / 3 / EQUIP / 2 ))}
(( CAP_KB > 4096 )) && CAP_KB=4096

export DAEMUN_DATA_DIR=$WORK/data
D="$BIN/daemun"
mkdir -p "$WORK/home" "$DAEMUN_DATA_DIR"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT

cat > "$DAEMUN_DATA_DIR/config.toml" <<EOF
[server]
listen_addr = "127.0.0.1"
port = $SSH_PORT
max_connections = 4096
max_connections_per_ip = 4096

[firewall]
manage = false

[web]
enabled = false

[retention]
audit_days = 7
audit_max_mb = 100
log_days = 7
log_max_mb = 100
log_file_max_mb = 20
EOF

echo "== work folder $WORK"
"$BENCH" serve --count "$EQUIP" --base-port "$BASE_PORT" --dir "$WORK/equip" \
  --interval-ms "$INTERVAL_MS" --lines "$LINES" --cap-kb "$CAP_KB" --mlst "$MLST" > "$WORK/equip.out" 2>&1 &
PIDS+=($!); EQ_PID=$!
for _ in $(seq 50); do [[ -s $WORK/equip/pin.txt ]] && break; sleep 0.1; done
PIN=$(cat "$WORK/equip/pin.txt")

echo "== $EQUIP shares (implicit FTPS, pinned), $USERS read-only analysts"
echo "equip-pw" > "$WORK/eqpw"
for i in $(seq 0 $((EQUIP - 1))); do
  n=$(printf "eq%03d" "$i")
  "$D" share add "$n" --ftp "127.0.0.1:$((BASE_PORT + i))" --user eq --password-stdin \
    --opt tls=implicit --opt "pin_sha256=$PIN" --opt "list_cache=$LIST_CACHE" --opt "max_connections=$MAX_CONN" < "$WORK/eqpw" > /dev/null
done
openssl rand -hex 12 > "$WORK/pw.txt"
echo "user,path,share,sub,perm" > "$WORK/mounts.csv"
for u in $(seq 1 "$USERS"); do
  name=$(printf "analyst%02d" "$u")
  "$D" user add "$name" --home "$WORK/home" --perm r --password-stdin < "$WORK/pw.txt" > /dev/null
  for i in $(seq 0 $((EQUIP - 1))); do
    n=$(printf "eq%03d" "$i")
    echo "$name,/$n,$n,,r" >> "$WORK/mounts.csv"
  done
done
"$D" user mount import "$WORK/mounts.csv" > /dev/null

"$D" run > "$WORK/daemun.out" 2>&1 &
PIDS+=($!); DM_PID=$!
for _ in $(seq 50); do "$D" status > /dev/null 2>&1 && break; sleep 0.2; done

"$BENCH" tail --users "$USERS" --equipment "$EQUIP" --per-user "$PER_USER" --port "$SSH_PORT" \
  --password-file "$WORK/pw.txt" --interval-ms "$INTERVAL_MS" --duration-s "$DURATION" \
  --report-s 10 --mode "$MODE" > "$WORK/tail.out" 2>&1 &
PIDS+=($!); TL_PID=$!

echo "== running ${DURATION}s: equipment $EQ_PID, daemun $DM_PID, readers $TL_PID"
peak_dm=0; peak_all=0; peak_disk=0; cpu_sum=0; cpu_n=0; reason=""
while kill -0 "$TL_PID" 2>/dev/null; do
  sleep 1
  read -r dm_rss dm_cpu <<<"$(ps -o rss=,%cpu= -p "$DM_PID" 2>/dev/null || echo "0 0")"
  all=$(ps -o rss= -p "$DM_PID,$EQ_PID,$TL_PID" 2>/dev/null | awk '{s+=$1} END{print s+0}')
  disk=$(du -sk "$WORK" | awk '{print $1}')
  (( dm_rss > peak_dm )) && peak_dm=$dm_rss
  (( all > peak_all )) && peak_all=$all
  (( disk > peak_disk )) && peak_disk=$disk
  cpu_sum=$(awk -v a="$cpu_sum" -v b="$dm_cpu" 'BEGIN{print a+b}'); cpu_n=$((cpu_n + 1))
  if (( all > MEM_LIMIT_MB * 1024 )); then reason="memory $((all / 1024)) MB > $MEM_LIMIT_MB MB"; break; fi
  if (( disk > DISK_LIMIT_MB * 1024 )); then reason="disk $((disk / 1024)) MB > $DISK_LIMIT_MB MB"; break; fi
  if ! kill -0 "$DM_PID" 2>/dev/null; then reason="daemun exited"; break; fi
done

cat "$WORK/tail.out"
echo "== daemun: peak RSS $((peak_dm / 1024)) MB, mean CPU $(awk -v a="$cpu_sum" -v n="$cpu_n" 'BEGIN{printf "%.0f", (n ? a/n : 0)}')%"
echo "== all test processes: peak RSS $((peak_all / 1024)) MB; work folder peak $((peak_disk / 1024)) MB"
echo "== daemun warnings/errors: $(grep -cE ' (WARN|ERROR) ' "$WORK/daemun.out" || true)"
grep -E ' (WARN|ERROR) ' "$WORK/daemun.out" | sed -E 's/^[^ ]+ +//' | cut -c1-160 | sort | uniq -c | sort -rn | head -5 || true
# One line for scripts/loadtest-ladder.sh: worst p99 and poll time over the run.
awk -v e="$EQUIP" -v u="$USERS" -v k="$PER_USER" -v rss=$((peak_dm / 1024)) -v st="${reason:-ok}" '
  $1 ~ /^[0-9]+$/ && NF == 12 && !/users/ { n++; ls += $2; if ($7 > p99) p99 = $7; if ($9 > poll) poll = $9 }
  /^total:/ { gaps = $4; errs = $6 }
  END { printf "SUMMARY %s %s %s %.0f %d %d %d %d %d %s\n", e, u, k, (n ? ls / n : 0), p99, poll, gaps, errs, rss, st }
' "$WORK/tail.out"
if [[ -n $reason ]]; then echo "== STOPPED: $reason"; exit 2; fi
