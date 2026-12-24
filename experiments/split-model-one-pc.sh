#!/usr/bin/env bash
# Splits a model between two agents on one PC, then kills one while it works.
# Usage: split-model-one-pc.sh <work directory> <model.gguf> <layers on peer>
cd "$(dirname "$0")/.." || exit 1
T=${1:?}; M=${2:?}; N=${3:?}; U=./target/release/usync.exe
mkdir -p "$T/a" "$T/b"
echo '{"name":"PC-A","port":47810,"pair_port":47811}' > "$T/a/config.json"
echo '{"name":"PC-B","port":47820,"pair_port":47821}' > "$T/b/config.json"
$U --home "$T/b" agent > "$T/b.log" 2>&1 & B=$!
trap 'kill $B $S 2>/dev/null' EXIT
(sleep 6; echo y) | timeout 60 $U --home "$T/b" pair --listen > /dev/null 2>&1 & P=$!
sleep 1; (sleep 5; echo y) | timeout 60 $U --home "$T/a" pair 127.0.0.1:47821 | tail -1; wait $P
echo "--- automatic plan"; $U --home "$T/a" plan "$M"
$U --home "$T/a" serve "$M" --peer-layers "$N" --port 47890 > "$T/serve.log" 2>&1 & S=$!
for _ in $(seq 120); do curl -sf http://127.0.0.1:47890/health >/dev/null && break; kill -0 $S 2>/dev/null || break; sleep 1; done
sleep 1; cat "$T/serve.log"
ask() { curl -s -m "$2" http://127.0.0.1:47890/v1/chat/completions -H 'content-type: application/json' -d "{\"messages\":[{\"role\":\"user\",\"content\":\"$1\"}],\"max_tokens\":$3}"; }
echo "--- answer"; ask "What is the capital of Slovakia? /no_think" 90 40 | grep -oE '"content":"[^"]*"|"predicted_per_second":[0-9.]+'
echo "--- listening sockets (only loopback for engines)"
netstat -ano -p tcp | tr -d '\r' | awk '/LISTENING/{print $2,$5}' | while read -r a p; do n=$(tasklist //FI "PID eq $p" //FO CSV //NH 2>/dev/null | cut -d'"' -f2); case $n in *rpc*|llama*|usync*) echo "$n $a";; esac; done
echo "--- kill B while generating"; (ask "Write a long story." 60 400 >/dev/null; echo "request ended with curl exit $?") & Q=$!
sleep 5; t=$(date +%s); taskkill //F //PID "$(cat /proc/$B/winpid)" >/dev/null; wait $S; echo "serve exit $? after $(( $(date +%s)-t )) s"; wait $Q
tail -4 "$T/serve.log"; echo "--- leftovers"; tasklist | grep -iE 'rpc-server|llama-server' || echo none; echo "--- B log"; cat "$T/b.log"
