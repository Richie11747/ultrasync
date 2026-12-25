# UltraSync (working title)

Joins two Windows PCs, also an older one, directly and without a cloud.

![The window of UltraSync with two connected PCs](docs/images/overview.png)

- **Shared folders.** The same files on both PCs, in both directions or as a
  backup in one. Deleted and replaced files can be brought back for 30 days.
- **Files and clipboard.** Drag files into the window to send them. Copy text or
  a picture on one PC and paste it on the other.
- **Shared work.** Converting videos or processing many files runs on both PCs at
  once. Builds, tests and other commands can run on the other PC.
- **Shared memory for AI.** A model too large for either PC can run on both.

**Status: early development.** Tested so far only with two copies on a single PC,
not yet on two separate machines. Keep a backup of files you cannot lose.

**[Návod po slovensky](docs/navod-sk.md)**

## What it does not do

Two PCs do not become one faster Windows. Games and ordinary programs do not
speed up. Splitting a model adds **memory, not speed**: the PCs take turns. When
a model fits on one PC, UltraSync runs it there and says so. There is no shared
mouse and keyboard, and copying files through the clipboard is not possible yet.

## Requirements

- Two PCs with 64-bit Windows 10 (version 1803 or newer) or Windows 11, on the
  same network. An older CPU is fine, no graphics card is needed. With the window
  closed, UltraSync takes about 10 MB of memory.
- The window uses Microsoft Edge WebView2, which Windows 11 and updated Windows 10
  already have. Without it, the same page opens in the browser.
- For videos ffmpeg, for AI models the Visual C++ runtime. UltraSync offers to
  install both.

## Use

1. Download `UltraSync.exe` from [Releases](../../releases) to both PCs, to a
   folder where it can stay, and open it. The file is not signed yet, so Windows
   SmartScreen may warn. To build it yourself: `cargo build --release`.
2. Allow connections when it asks. It is enough on one of the two PCs, but the
   PCs find each other more easily with both.
3. Choose the other PC and confirm on both that the codes are the same.

Closing the window leaves UltraSync running next to the clock. The language is
Slovak on a Slovak or Czech Windows, otherwise English.

### Shared folders

Choose a folder on one PC and confirm it on the other. If both already have
files, they are joined. If a file changed on both PCs, both versions stay, the
older one under a new name with the name of the PC and the time.

When many files disappear at once, UltraSync asks before it deletes them on the
other PC. If a disk is missing, nothing is deleted. Old versions are in the hidden
folder `.ultrasync` and in the options of each folder. Whole disks and folders
of Windows cannot be shared. Links, `node_modules`, `.git` and temporary files
are left out; the list can be changed.

Do not share a folder that OneDrive or a similar program already synchronizes,
or the live database of a running program.

## In a terminal

`usync.exe` is the same program for a terminal; `usync menu` is a text menu. The
other PC must have UltraSync open, or run `usync agent`.

    usync setup              # once per PC: firewall, ffmpeg, start with Windows
    usync pair --listen      # on one PC
    usync pair               # on the other, or: usync pair 192.168.0.20

    usync status             # the other PC and its free memory
    usync update             # newest version; both PCs need the same one

    usync doctor             # finds a slow cable, a public network, a busy CPU
    usync bench              # measures the encrypted link
    usync pull Qwen/Qwen3-30B-A3B-GGUF Qwen3-30B-A3B-Q4_K_M.gguf
    usync plan  Qwen3-30B-A3B-Q4_K_M
    usync serve Qwen3-30B-A3B-Q4_K_M

`serve` offers an OpenAI-compatible API on `http://127.0.0.1:8080/v1`.

### Work on both PCs

The PC that helps must allow each program once (`usync allow <program>`; for ffmpeg
there is a switch in the settings). Both PCs need the program installed.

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

    usync commands on        # on the PC that helps, or in its settings; see SECURITY.md

    usync run -- npm test                # in the project folder on the other one
    usync run --auto -- cargo test       # there only if this PC is busy
    usync run --get target/release/app.exe -- cargo build --release
    usync run --parts 6 -- npx jest --shard={part}/{parts}     # on both at once

    usync run --background -- npm run build      # then turn this PC off
    usync tasks                                  # later
    usync result                                 # output and changed files

The folder is copied there (later only the changes), the output appears here, and
changed files come back. Files in `.gitignore`, `.git` and folders such as
`node_modules` and `target` are not copied, so the command may have to install
dependencies first. The needed tools must be installed there. Commands cannot ask
for input. If you edit a file while the command changes it too, yours is kept and
the other one is saved as `.from-other-pc`.

A background task needs the other PC to stay on, not this one. A project has one
at a time, and its result waits until you fetch it or `usync cancel` it.

With `--parts`, each PC takes the next part when it is free. If the connection is
lost, that part is repeated here, so use it for commands that can be repeated.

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
network; later loads of a large model use a cache on that PC.

A split model can be made a little faster with a small model of the same family
that guesses ahead:

    usync serve Qwen3-4B-Q4_K_M --draft Qwen3-0.6B-Q8_0

In our test this gained 10 % when writing code and 23 % when editing given code. With a 1.7B model it was
slower, so try it with yours ([measurements](docs/measurements.md)).

## More

[Architecture](docs/architecture.md) · [Measurements](docs/measurements.md) ·
[Security](SECURITY.md) · License: Apache-2.0
