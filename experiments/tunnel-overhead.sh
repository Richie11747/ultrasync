#!/usr/bin/env bash
# Compares generation speed over plain RPC and over the encrypted tunnel, in
# alternating rounds. Needs the paired homes left by split-model-one-pc.sh.
# Usage: tunnel-overhead.sh <work directory> <model.gguf> [usync.exe] [rounds]
cd "$(dirname "$0")/.." || exit 1
T=${1:?}; M=${2:?}; U=${3:-./target/release/usync.exe}; R=${4:-8}; E=$T/a/engine/b13685
$U --home "$T/b" agent > "$T/o1.log" 2>&1 & A=$!
LLAMA_CACHE=$T/b/cache $E/ggml-rpc-server.exe -H 127.0.0.1 -p 47895 -c > "$T/o2.log" 2>&1 & W=$!
sleep 2
$E/llama-server.exe -m "$M" --rpc 127.0.0.1:47895 -ngl 14 -c 4096 --port 47896 > "$T/o3.log" 2>&1 & D=$!
$U --home "$T/a" serve "$M" --peer-layers 14 --port 47890 > "$T/o4.log" 2>&1 & V=$!
trap 'kill $A $W $D $V 2>/dev/null' EXIT
for p in 47896 47890; do for _ in $(seq 90); do curl -sf http://127.0.0.1:$p/health >/dev/null && break; sleep 1; done; done
q() { curl -s -m 100 http://127.0.0.1:$1/completion -d '{"prompt":"Once upon a time","n_predict":32,"temperature":0,"cache_prompt":false,"ignore_eos":true}' | grep -oE '"predicted_per_second":[0-9.]+' | cut -d: -f2 | cut -c1-5; }
for r in $(seq "$R"); do echo "$(q 47896) $(q 47890)"; done | tee "$T/o.txt"
med() { cut -d' ' -f"$1" "$T/o.txt" | sort -n | awk '{a[NR]=$1} END{print (a[int((NR+1)/2)]+a[int(NR/2)+1])/2}'; }
echo "median tokens/s: plain $(med 1), tunnel $(med 2)"
