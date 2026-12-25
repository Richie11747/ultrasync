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

## Over a simulated network

usync 0.5.0 development version, both agents on one PC with
`experiments/slow-link.py` between them. It limits speed and adds delay, and it
can cut the connection. The round trip was about 2 ms in both cases.

| Test | 100 Mbit/s | 1 Gbit/s |
|---|---|---|
| Sending a project, 100 MB and 2000 small files, version 0.4 | 40 s | 19 s |
| The same now | 10 s | 3 s |
| The same project again, unchanged | 0.7 s | 0.9 s |
| Qwen3-1.7B, half on each side, tokens per second | 7.0 to 7.7 | 8.6 to 10.1 |
| Qwen3-1.7B on one PC | 10.3 to 12.9 | 14.7 to 15.2 |

With the connection cut, a running command was reported as lost after 10 s and
ended on the other side. Videos were finished.

A command split into 8 parts, each agent limited to one slow core: 49 to 51 s on
one, 27 to 30 s on both.

### A small model that guesses ahead

Split over the simulated 100 Mbit/s link, half of the layers on each side, 120
tokens, temperature 0, draft model Qwen3-0.6B Q8. Tokens per second:

| Large model, task | Without | 2 guesses | 3 guesses |
|---|---|---|---|
| Qwen3-4B, writing code | 4.64 to 4.98 | 5.07 to 5.09 | 5.21 to 5.40 |
| Qwen3-4B, editing given code | 4.49 to 4.67 | 4.82 to 4.89 | 5.61 to 5.65 |
| Qwen3-1.7B, writing code | 7.1 to 7.5 | | 5.0 to 5.1 |

Three rounds for 4B, two for 1.7B. The whole 4B model on one PC reached 7.5 to 7.8,
so splitting a model that fits on one PC still makes no sense.

### Shared folders and the window, version 0.6

Both copies on one PC with Windows Defender, connected directly, so the disk and
processor did the work of two PCs. 5000 files of 5 kB and one of 537 MB:

| Test | Time |
|---|---|
| Reading the folder for the first time | 8 s |
| First copy, new files written in place | 10 s |
| The same with files moved from a temporary folder | 52 s |
| 5 bytes changed in the 537 MB file | 4 to 7 s |
| One new small file | 2.5 s, of which 2 s wait whether it is still being written |
| A folder with 100 files renamed | 4.5 s |

All files were identical afterwards. Creating 600 small files a second and more
is possible only without moving them between folders; that alone limits it to about
150 a second here.

Memory of `UltraSync.exe`: 160 MB with the window open, most of it the web view,
and 10 MB with the window closed.

## Still open

- Everything between two real PCs, including sleep and a pulled cable.
- Waking, restarting and shutting down the other PC, and the firewall prompt.
- The shared clipboard after a locked PC is unlocked.
- A model that does not fit on one PC.
- distributed-llama (tensor parallelism) on one and two PCs. It goes into the
  product only if it is at least 15 % faster than one PC.
- All of the above on an idle PC.
