#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# C0 replay target driver for ozma-core-nodes-testserver.
#
#   target.sh reset|restart|internal|export
#
# The harness sets OZMA_REPLAY_PROFILE (open | auth | auth-fallback).
# State lives under ${OZMA_C2_REPLAY_ROOT:-/tmp/ozma-c2-replay}/<profile>;
# ports are 17391-17393 (never 7380).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
workspace=$(cd "$here/../.." && pwd)
bin=${OZMA_C2_TESTSERVER:-$workspace/target/release/ozma-core-nodes-testserver}
root=${OZMA_C2_REPLAY_ROOT:-/tmp/ozma-c2-replay}
profile=${OZMA_REPLAY_PROFILE:?OZMA_REPLAY_PROFILE is required}
dir=$root/$profile
log=$root/$profile.log
events_token=c2-replay-events-read-token

case $profile in
  open) port=17391; args="" ;;
  auth) port=17392; args="--auth --admin-password replay-admin-password-0 --events-token $events_token" ;;
  auth-fallback) port=17393; args="--auth --admin-password replay-admin-password-0 --node-api-token replay-global-node-token-0 --events-token $events_token" ;;
  *) echo "unknown profile $profile" >&2; exit 2 ;;
esac

stop() {
  pidfile=$root/$profile.pid
  [ -f "$pidfile" ] || return 0
  pid=$(cat "$pidfile")
  if kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid"
    i=0
    while kill -0 "$pid" 2>/dev/null; do
      i=$((i + 1))
      [ $i -gt 100 ] && { kill -KILL "$pid" 2>/dev/null || true; break; }
      sleep 0.05
    done
  fi
  rm -f "$pidfile"
}

start() {
  mkdir -p "$dir"
  # shellcheck disable=SC2086
  nohup "$bin" serve --listen "127.0.0.1:$port" --state-dir "$dir" $args >>"$log" 2>&1 &
  echo $! >"$root/$profile.pid"
  i=0
  until [ -f "$dir/testserver.json" ] && grep -q "\"pid\":$(cat "$root/$profile.pid")" "$dir/testserver.json" 2>/dev/null; do
    i=$((i + 1))
    [ $i -gt 200 ] && { echo "test server did not start; see $log" >&2; exit 1; }
    sleep 0.05
  done
}

case ${1:-} in
  reset)
    mkdir -p "$root"
    stop
    case $dir in /tmp/*|"$root"/*) rm -rf "$dir" ;; esac
    : >"$log"
    start
    ;;
  restart)
    stop
    start
    ;;
  internal) exec "$bin" internal --state-dir "$dir" ;;
  export) exec "$bin" export --state-dir "$dir" ;;
  stop) stop ;;
  *) echo "usage: $0 reset|restart|internal|export|stop" >&2; exit 2 ;;
esac
