# UltraSync (working title)

Joins two Windows PCs into one small cluster:

- **Shared work.** Converting a video or processing many files runs on both PCs
  at once and finishes sooner.
- **Commands on the other PC.** Builds, tests and other heavy commands can run
  there, by hand or automatically when this PC is busy.
- **Shared memory for AI.** A model too large for either PC can run on both.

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

### Work on both PCs

The PC that helps must allow each program once (`usync allow <program>`; `setup`
does it for ffmpeg). Both PCs need the program installed.

    usync setup              # once per PC: firewall, ffmpeg, start with Windows

    usync video D:\videos    # a file or a folder; graphics chips of both PCs
    usync video film.mp4 --quality       # in pieces on both processors
    usync map --to small --ext jpg photos\*.png -- ffmpeg -i {in} -vf scale=1920:-1 {out}

Each PC takes the next piece when it is free, so a slow PC helps too. If it
disappears, the work finishes without it. This suits heavy work on small files;
over a slow network, light work is faster on one PC (compare with `--alone`).

By default `usync video` uses the hardware encoder of each PC (Intel, NVIDIA or
AMD; only Intel is tested so far). A single video then stays on one PC, because
that is faster than splitting it between two processors.

### Commands on the other PC

    usync commands on                    # on the PC that helps, see SECURITY.md

    usync run -- npm test                # in the project folder on the other one
    usync run --auto -- cargo test       # there only if this PC is busy
    usync run --get target/release/app.exe -- cargo build --release

The folder is copied there (later only the changes), the output appears here, and
changed files come back. Files in `.gitignore`, `.git` and folders such as
`node_modules` and `target` are not copied, so the command may have to install
dependencies first. The needed tools must be installed there. Commands cannot ask
for input. If you edit a file while the command changes it too, yours is kept and
the other one is saved as `.from-other-pc`.

`--auto` uses the other PC when the processor here is over 60 % busy, or less than
2 GB of memory is free, and the other PC is better off.

#### With Claude Code or another coding agent

Add this to the `CLAUDE.md` of your project:

    Run heavy commands (builds, test suites) through the helper PC:
    C:\usync\usync.exe run --auto -- <command>
    Files in .gitignore are not copied there. Bring back ignored results with
    --get <path>.

### AI models

Use a gigabit cable. The first load sends the peer's part of the model over the
network; later loads use a cache on that PC.

## More

[Architecture](docs/architecture.md) · [Measurements](docs/measurements.md) ·
[Security](SECURITY.md) · License: Apache-2.0
