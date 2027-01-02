# UltraSync (working title)

Joins two Windows PCs, also an older one, directly and without a cloud.

![The window of UltraSync with two connected PCs](docs/images/overview.png)

- **Shared folders.** The same files on both PCs, or a backup in one direction.
  Deleted and replaced files can be brought back for 30 days.
- **Files and clipboard.** Drag files into the window, or send them with the right
  mouse button in Explorer. Copy text or a picture here and paste it there.
- **The other PC works for you.** Builds, tests and other commands run there. You
  can turn this PC off meanwhile, and the changed files come back by themselves.
- **One command for all checks.** `usync check` runs types, lint, format and tests of a
  project on both PCs at once. While you work, the other PC does them ahead, so the
  result is often there before you ask.
- **It looks after your projects.** Ten minutes after your last change, the other PC
  runs the tests and the build, and shows what failed. It also keeps a backup of the
  project with its whole git history.
- **A silent PC.** A PC that nobody uses works without anyone logged in.
- **Night shifts (new).** Claude Code goes on there while your PC is closed.

When the other PC is off, files and commands wait and go as soon as it is on.

**Status: new.** Tried since the end of December 2026 on one pair of real PCs, a laptop
and an older desktop that works as a silent PC, and tested automatically with two copies
on one PC. What has not been tried yet is listed at the end of the
[measurements](docs/measurements.md). Keep a backup of files you cannot lose.

**[Návod po slovensky](docs/navod-sk.md)**

## Requirements

Two PCs with 64-bit Windows 10 (version 1803 or newer) or Windows 11 on the same
network. An older CPU is fine. The window uses Microsoft Edge WebView2, which
updated Windows already has; without it, the same page opens in the browser.

Two PCs do not become one faster Windows: a game does not get the graphics card or the
memory of the other one. There is no shared mouse and keyboard.

## Use

1. Download `UltraSync.exe` from [Releases](../../releases) to both PCs, to a
   folder where it can stay, and open it. The file is not signed yet, so Windows
   SmartScreen may warn. To build it yourself: `cargo build --release`.
2. Allow connections when it asks. It is enough on one of the two PCs, but they
   find each other more easily with both.
3. Choose the other PC and confirm on both that the codes are the same.
4. On the PC that should work for the other one, turn on **This PC helps** in the
   settings. This gives the other PC full control of your account there, see
   [Security](SECURITY.md).

Closing the window leaves UltraSync running next to the clock. The language is
Slovak on a Slovak or Czech Windows, otherwise English.

### Shared folders

Choose a folder on one PC and confirm it on the other. If both already have
files, they are joined. If a file changed on both PCs, both versions stay, the
older one under a new name with the name of the PC and the time.

When many files disappear at once, UltraSync asks before it deletes them on the
other PC. If a disk is missing, nothing is deleted. Whole disks and folders of
Windows cannot be shared. Links, `node_modules`, `.git` and temporary files are
left out; the list can be changed in the options of the folder.

Do not share a folder that OneDrive or a similar program already synchronizes,
or the live database of a running program.

### Commands

The project folder is copied to the other PC (later only the changes), the output
appears here, and changed files come back. Files in `.gitignore`, `.git` and
folders such as `node_modules` and `target` are not copied, so the command may
have to install dependencies first. The needed tools must be installed there.
Commands cannot ask for input. If you edit a file while the command changes it
too, yours is kept and the other one is saved as `.from-other-pc`.

### The big check

Add a project, and choose what to run: scripts from `package.json` or any command.
The check waits until nobody has changed anything for 10 minutes, needs none of your
Claude limit, and goes on when this PC is closed. Other work always goes first. It
brings back only its output, never files. If something failed, **Repair with Claude**
hands it over, and the repair comes back as a new branch.

The backup holds all branches, tags, stashes and unfinished work of a git project in
one file, which goes to the other PC at most once an hour. Files that look like
passwords are left out. To get everything back: `git clone project.bundle`.

## In a terminal

`usync.exe` is the same program for a terminal. UltraSync must be open on the other
PC, and connections allowed there.

    usync run -- npm test                # in the project folder on the other PC
    usync run --auto -- cargo test       # there only if this PC is busy
    usync run --get target/release/app.exe -- cargo build --release
    usync send photo.jpg D:\music
    usync check                          # all checks of this project, on both PCs
    usync check --browser                # its browser tests (Playwright), on both PCs
    usync status

`run` ends the command when you press Ctrl+C; one started in the window goes on.
`--auto` uses the other PC when the processor here is over 60 % busy, or less than
2 GB of memory is free, and the other PC is better off.

### Checks on both PCs

`usync check` takes the checks from `package.json` that it knows (`tsc`, ESLint,
Prettier, Vitest and similar), or what is chosen for the big check. It shows the whole
output of those that failed and ends with 1 if any did. The first time the other PC
installs the packages, and everything runs here meanwhile.

The other PC is trusted with a check only after both have said the same twice, and they
are compared again from time to time. Tests that fail there never count, because a
slower PC may only have run out of time. A check that changes files stays here.

`usync check --browser` gives each PC some of the files with Playwright tests, so that
both are done at about the same time. What follows after `--` goes to Playwright. Some
tests need what earlier files have left behind, so a failure in a new division counts
only after the file has failed again together with all files before it. That may make the
first runs longer than on one PC. A division in which everything was fine is kept, and
after two wrong ones the other PC gets all files. It has Chromium only.

### Games

With **Give way to games** in the settings, UltraSync notices when a game is in front.
As long as you play, `usync check`, `usync run --auto` and the checks of Claude Code run
on the other PC if they can. Programming tools that go on here, such as Node, Cargo, VS
Code and Claude Code, get the lowest priority and the efficiency mode of Windows, and are
as before 20 seconds after you leave the game. When less than 15 % of the memory is free,
they also give back what they do not use just now. Browsers and voice chat stay as they
are. The page shows how much the other PC has taken over.

`usync run --auto` looks first whether the other PC has the program, and runs the command
here if not. If Claude Code is connected, it hears with your next message that you play,
and is asked to send long commands there. This adds one more entry to its settings. If it
is logged in on the other PC, it also offers to go on there with longer work, so that
nothing but the game is left here.

This helps only while something else works on this PC. A game that runs alone does not
get faster. UltraSync knows the games that Windows itself has recognized, and never
changes anything about them.

Windows 11 can keep its energy saver on although a laptop is plugged in, whatever power
mode is chosen. UltraSync then says so on its page, because turning it off can matter more
than all of the above: a pretended game went from 80 to 119 pictures a second.

### Claude Code

`usync claude on` connects Claude Code with the other PC. In new sessions its `npm` and
`npx` checks in the Bash tool use results from there, and it knows `usync check` and how
to hand work over. This adds one entry to `settings.json` of Claude Code and one skill,
and `usync claude off` takes both back. In PowerShell it starts the real npm. While the
connection is on, PowerShell commands of Claude Code do not get variables that other
`SessionStart` hooks have set.

`usync claude guard` does the same and adds one more entry: before Claude Code stops
working, it hears about checks that were fine before and are not any more, each once.
For that it waits for the other PC up to 15 s. `usync claude on` takes only this back.

For another coding agent, add this to the instructions of a project:

    Run heavy commands (builds, test suites) through the helper PC:
    C:\usync\usync.exe run --auto -- <command>
    Files in .gitignore are not copied there. Bring back ignored results with
    --get <path>.

## More

Version 0.6 could also split AI models and convert videos on both PCs. This was
removed in 0.7 to keep UltraSync simple.

[Architecture](docs/architecture.md) · [Measurements](docs/measurements.md) ·
[Security](SECURITY.md) · License: Apache-2.0
