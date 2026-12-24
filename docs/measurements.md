# Measurements

**All numbers here come from one PC** (ThinkPad, i5-1345U, 24 GB RAM) while a game
was using much of the CPU. They show that things work and compare variants. They
do not predict the speed of two PCs.

Engine: llama.cpp b13685. Model: Qwen3-1.7B Q4_K_M (1.3 GB).

| Question | Result, 2026-12-24 |
|---|---|
| Does the official Windows build contain the RPC server? | yes, no own build needed |
| Does `--n-gpu-layers` control the split in the CPU build? | yes |
| Encrypted link between two agents, loopback | 0.46 ms round trip, 1.2 to 1.8 Gbit/s |
| Ethernet of this PC | negotiates only 100 Mbit/s |

## Cost of the encrypted tunnel

Alternating rounds of 32 tokens, median tokens per second, 14 of 29 layers on
the second agent (`experiments/tunnel-overhead.sh`):

| Run | Plain RPC | Tunnel | Loss |
|---|---|---|---|
| 5 rounds | 4.45 | 3.88 | 13 % |
| 8 rounds | 4.79 | 4.52 | 6 % |
| 8 rounds, tunnel at raised priority | 4.80 | 4.40 | 8 % |

The target is at most 10 %. The result is **inconclusive** because the noise is
as large as the effect. Raised priority showed no benefit and was removed.
One PC without any split reached 6.2 in the first run.

## Still open

- Everything between two real PCs, including sleep and a pulled cable.
- A model that does not fit on one PC.
- distributed-llama (tensor parallelism) on one and two PCs. It goes into the
  product only if it is at least 15 % faster than one PC.
- All of the above on an idle PC.
