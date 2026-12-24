#!/usr/bin/env bash
# Runs two agents on one PC and walks through pairing, status, bench, a crash
# and an address change. Usage: two-agents-one-pc.sh <empty work directory>
cd "$(dirname "$0")/.." || exit 1
T=${1:?work directory}; U=./target/release/usync.exe
mkdir -p "$T/a" "$T/b"
echo '{"name":"PC-A","port":47810,"pair_port":47811}' > "$T/a/config.json"
echo '{"name":"PC-B","port":47820,"pair_port":47821}' > "$T/b/config.json"
$U --home "$T/a" agent > "$T/a.log" 2>&1 & A=$!
$U --home "$T/b" agent > "$T/b.log" 2>&1 & B=$!
trap 'kill $A $B 2>/dev/null' EXIT
(sleep 12; echo y) | timeout 60 $U --home "$T/b" pair --listen > "$T/pair-b.log" 2>&1 & P=$!
sleep 2
(sleep 10; echo y) | timeout 60 $U --home "$T/a" pair; wait $P; cat "$T/pair-b.log"
echo "--- status"; timeout 30 $U --home "$T/a" status
echo "--- bench"; timeout 60 $U --home "$T/a" bench
echo "--- B stopped, expect offline"; kill $B; sleep 1; timeout 30 $U --home "$T/a" status; echo "exit $?"
echo "--- B on a new port, expect online"
sed -i 's/47820/47830/' "$T/b/config.json"
$U --home "$T/b" agent > "$T/b2.log" 2>&1 & B=$!
sleep 2; timeout 30 $U --home "$T/a" status; echo "exit $?"
echo "--- A unpairs B, expect B rejected"
$U --home "$T/a" unpair PC-B; timeout 30 $U --home "$T/b" status; echo "exit $?"
echo "--- agent logs"; cat "$T/a.log" "$T/b.log" "$T/b2.log"
