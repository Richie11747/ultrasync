# UltraSync (working title)

Joins two Windows PCs into one small cluster. Their memory adds up, so an AI
model too large for either PC can run on both.

**Status: early development.** Tested so far only with two agents on a single
PC, not yet on two separate machines.

**[Návod po slovensky](docs/navod-sk.md)**

## What it does not do

Two PCs do not become one faster Windows. Games and ordinary programs do not
speed up. Splitting a model adds **memory, not speed**: the PCs take turns. When
a model fits on one PC, UltraSync runs it there and says so.

## Requirements

- Two PCs with 64-bit Windows 10 (version 1803 or newer) or Windows 11, on the
  same network. An older CPU is fine, no graphics card is needed.
- For AI models, the [Visual C++ runtime](https://aka.ms/vs/17/release/vc_redist.x64.exe)
  on both PCs, and enough free memory in total for the model.

## Use

Download `usync.exe` from [Releases](../../releases) to both PCs and start it with
a double click. A menu leads through the setup. The file is not signed yet, so
Windows SmartScreen may warn. To build it yourself: `cargo build --release`.

The same from a terminal, on both PCs, as administrator:

    usync firewall

Pair once. Both PCs show a code; confirm only if the codes match.

    usync pair --listen      # first PC
    usync pair               # second PC, or: usync pair 192.168.0.20

Then keep `usync agent` running on both PCs, and on either one:

    usync doctor             # finds a slow cable, a public network, a busy CPU
    usync bench              # measures the encrypted link
    usync pull Qwen/Qwen3-30B-A3B-GGUF Qwen3-30B-A3B-Q4_K_M.gguf
    usync plan  Qwen3-30B-A3B-Q4_K_M
    usync serve Qwen3-30B-A3B-Q4_K_M

`serve` offers an OpenAI-compatible API on `http://127.0.0.1:8080/v1`.

Use a gigabit cable. The first load sends the peer's part of the model over the
network; later loads use a cache on that PC.

## More

[Architecture](docs/architecture.md) · [Measurements](docs/measurements.md) ·
[Security](SECURITY.md) · License: Apache-2.0
