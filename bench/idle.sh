#!/bin/bash
# IDLE: how often lvc wakes up and how much CPU it uses while it only sits there (10 s).   BIN_DIR=... bench/idle.sh
# The measuring scripts run the tool in an isolated tmux (its own server socket) with the home and XDG directories in a throwaway
# directory, so nothing of the user's is read or written. BIN_DIR is the directory with the built binaries (default: ./target/release).
here=$(cd "$(dirname "$0")/.." && pwd)
B=${BIN_DIR:-$here/target/release}
S=${BENCH_DIR:-${TMPDIR:-/tmp}/lvim-bench-$$}
mkdir -p "$S"/home "$S"/cfg/lvim-plugins "$S"/state "$S"/data "$S"/cache "$S"/run "$S"/work; chmod 700 "$S"/run
export HOME=$S/home XDG_CONFIG_HOME=$S/cfg XDG_STATE_HOME=$S/state XDG_DATA_HOME=$S/data XDG_CACHE_HOME=$S/cache XDG_RUNTIME_DIR=$S/run
unset TMUX TMUX_PANE ZELLIJ NVIM NVIM_APPNAME
export PATH=$B:$PATH
T="tmux -S $S/tmux.sock -f /dev/null"
$T kill-server 2>/dev/null
$T new-session -d -s idle -x 120 -y 40 -c "$S/work" "lvim-fuzzy-commander"
sleep 3
n=lvim-fuzzy-commander
p=""; for pp in /proc/[0-9]*; do [ "$(readlink $pp/exe 2>/dev/null)" = "$B/$n" ] && p=${pp#/proc/}; done
[ -z "$p" ] && { echo "$n not found in $B"; $T kill-server; exit 1; }
a=$(awk '{print $14+$15}' /proc/$p/stat); c1=$(cat /proc/$p/task/*/status | awk '/^voluntary_ctxt/{s+=$2} END{print s}')
sleep 10
b=$(awk '{print $14+$15}' /proc/$p/stat); c2=$(cat /proc/$p/task/*/status | awk '/^voluntary_ctxt/{s+=$2} END{print s}')
echo "$n idle 10s: cpu ticks=$((b-a)), wakeups/s=$(( (c2-c1)/10 )), threads=$(ls /proc/$p/task | wc -l), RSS=$(awk '/VmRSS/{print $2}' /proc/$p/status) KB"
$T kill-server
