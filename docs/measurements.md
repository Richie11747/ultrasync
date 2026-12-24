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

## Converting a video on two simulated PCs

usync 0.2.0 (now `--quality`), 1080p, x264 medium, CRF 20. Both agents ran on one PC, each limited
to its own processor cores. The network was loopback, so **a real network is not
included**.

| First "PC" | Second "PC" | Alone | Both |
|---|---|---|---|
| 2 slow cores | 2 slow cores | 182, 181 s | 97, 97 s |
| 3 slow cores | 1 slow core | 132, 132 s | 99, 109 s |
| 4 fast threads + 4 slow cores | 4 slow cores | 125, 141 s | 138, 129 s |

The last row shows no gain. Probably the processor was at its power limit, which
both agents shared; two real PCs do not share it. That is not proven.

- Quality matches one plain ffmpeg run: SSIM 0.9926 and 0.9927, all 3600 frames
  present, timing within 1 ms.
- The second agent was ended during the work: all pieces were still finished.
- **This PC's hardware encoder (`h264_qsv`) alone needed 25 s** where x264 on 8
  threads needed 130 s, with SSIM 0.9873 and a 7 % smaller file. With decoding on
  the graphics chip too, as `usync video` does it: 17 to 22 s.

## Still open

- Everything between two real PCs, including sleep and a pulled cable.
- A model that does not fit on one PC.
- distributed-llama (tensor parallelism) on one and two PCs. It goes into the
  product only if it is at least 15 % faster than one PC.
- All of the above on an idle PC.
