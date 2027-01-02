# Architecture

One program runs on both PCs. `UltraSync.exe` opens a window, `usync.exe` is the same
for a terminal. There is no master: whoever starts a task coordinates it.

| Crate | Task |
|---|---|
| `core` | settings, identity, protocol messages |
| `net` | discovery (mDNS), pairing, TLS, the lasting link, measuring it |
| `sync` | shared folders |
| `jobs` | runs commands in a copied project |
| `agent` | serves the paired PC; clipboard, received files, pairing, power |
| `service` | the three Windows services of a silent PC |
| `app` | window, icon next to the clock, local page, tasks |
| `cli` | commands, both programs |

## Decisions

- **One TCP connection per purpose**, so bulk data never delays anything else.
- **One lasting link per pair**, for the state of both PCs and short notes such as
  "this folder changed". Everything else gets its own connection when needed. A PC
  that moved is found again by its fingerprint.
- **A PC that does not answer is looked for by its network card** too. The card answers
  even when UltraSync is closed or a firewall lets nobody in, so the window can say
  whether the PC is missing or only UltraSync. It also finds a PC that moved where mDNS
  does not work. This happens only in the network where the PC was last.
- **One open firewall is enough.** If only A can reach B, B asks over the link and
  A opens the connection for it.
- **A command runs in a mirror of the project.** File lists are compared by BLAKE3
  hash and only differences are sent, in both directions. Build folders stay in the
  mirror, so repeated builds are quick.
- **A task from the window belongs to the PC that runs it**, not to a connection. Its
  output and the list of received files wait there until this PC confirms that it
  has the result. This PC keeps a note of the task on its disk and asks for the
  result whenever the other one is reachable. It chooses the number of the task
  itself, so a lost answer cannot start it twice.
- **One command and one shift of Claude at a time.** A shift mostly waits for answers,
  so a command beside it hardly slows it down. Two builds at once would only take turns
  on an old PC. Everything together gets at most three quarters of the memory.
- **A command from the terminal ends with its connection.** A coding agent that
  gives up must not leave something running.
- **Job objects** make Windows end a command with everything it started.
- **Results travel like the project:** a list first, then only what differs, compressed
  with zstd. A file that was edited here in the meantime stays, and the other version is
  put next to it.
- **After a command only files with a new size or time are read.** Reading all of
  them made virus scanners check every new file, which took longer than sending.
- **Folders are compared three ways:** here, there, and what both had last. That
  tells a new file from one deleted on the other side. The PC that starts a session
  decides, the other one answers, and every step checks again that the file is
  still as it was seen.
- **Nothing is overwritten.** The old file moves to `.ultrasync/versions` first.
  Deletions wait until the number of missing files stops growing, and many at once
  need consent. Without the `.ultrasync` folder (another disk, an empty mount) a
  session does not start.
- **Large files travel in blocks of 1 MiB.** Blocks from the old version or from an
  interrupted transfer are reused.
- **Small new files are written in place**, dated 1980 until they are complete.
  Moving them from a temporary folder was several times slower with Windows
  Defender. A scan removes files that a crash left unfinished.
- **The window is a web page inside the program.** Closing it frees the web view
  completely, which matters on an old PC.
- **No TLS session resumption.** It would skip the certificate check and let an
  unpaired PC back in.

## A silent PC

A PC that nobody uses can work only for its owner. Nobody logs in there, so three
Windows services do the work, each under an account of its own:

| Service | May | May not |
|---|---|---|
| receiver | use the network, keep the keys, the queue and received files | see files of people, run commands |
| worker | run commands and Claude Code in a copy of a project | see files of people, the keys or the home network |
| manager | sleep, restart, install a signed version | use the network, take a command or a path |

- **Windows holds the limits**, not a filter of commands: accounts of services, a
  write-restricted token without privileges, permissions of folders, rules of the
  firewall and job objects.
- **The three talk through named pipes.** Each side checks the account or the process
  on the other end.
- **The owner brings everything**: Node, Git and Claude Code from its own disk, and new
  versions of UltraSync signed with the key from pairing. A new version has two minutes
  to reach the owner, or the old one comes back.
- **Every file of people is closed to commands**, not only the folders above them, in
  `lock.rs`. Programs such as Turbopack ask Windows for the full path of their files,
  which needs the right to pass through folders, and with it a closed folder no longer
  protects what is in it. The manager closes everything, looks a second time, and only
  then leaves a mark that the worker reads at its start. Without the mark the worker
  gives up this right too. Removing UltraSync removes these entries again.
- **It sleeps when nobody needs it.** An open connection or running work keeps it awake.

## A night shift

A session of Claude Code is one file, so it can go on elsewhere. The project travels as
a git bundle made with a temporary index, which changes nothing in the project. The
result comes back as a bundle too and becomes a new branch `usync/...`. The original
session stays as it was, because the other PC works on a fork of it.

## Checks done ahead

- **Only commands that UltraSync knows** to look at files and say the same everywhere,
  see `checks.rs`. Two seconds after the last change the other PC runs those that were
  asked for before.
- **The answer belongs to exact files**, by the same hashes as sending the project. A
  change ends what runs there, but not the installation of packages.
- **All checks of a project go as one command with steps.** Those that mostly use one
  processor run at the same time, at most half as many as there are threads and only
  with enough free memory. Each result comes back as soon as it is there.
- **Trust is earned.** Both PCs have to say the same twice, and after ten answers they
  are compared again. Three differences, or a changed file, and the check stays here.
- **One question brings the next ones along.** Most checks begin in the same command that
  has changed a file, so there is no time to do them ahead. But with the first check the
  other PC gets all that usually follow it.
- **Tests run where they are done first.** If the other PC has begun them and needs less
  time than this one, its result is awaited. Otherwise each PC runs one half of the files
  (`--shard` of Vitest). A half that fails there runs here again.
- **Trust belongs to the program.** Other words for the same one, for example ESLint for
  another folder, begin with the trust that it has earned in this project, and are
  compared soon.
- **Browser tests may depend on each other**, because files that run one after another
  share what they change. A failure in a new division counts only after the file has
  failed again with all files before it, and a division that was fine is kept, see
  `browser.rs`. Balancing the times again after each run was tried, and tore something
  else apart each time.

## While someone plays

- **The other PC does not draw the game.** One picture in full HD has 8 MB, so 60 a second
  need 4 Gbit/s. Compressed, they would fit, but then the whole game has to run there,
  which only makes sense if that PC is the faster one. Programs for that exist.
- **It takes the other work instead.** In a laptop the processor and the graphics share one
  limit of power and one memory, so whatever leaves makes the game faster.
- **Windows says what is a game**, from the list for its Game Mode. The game is asked only
  for its name, so nothing that looks for cheats has a reason to mind.
- **Only known programming tools give way**, and only those with the usual priority. What
  was changed is remembered and taken back. After a crash of UltraSync they stay slow until
  they are started again.
- **Energy saver is only pointed out.** It can stay on at the charger and then overrides the
  power mode, and the older question `GetSystemPowerStatus` says it is off. Windows has no
  documented way for a program to turn it off, so the person does it.
- **A command does not move once it runs.** Whoever loses is ended at once, and tests may
  have something to tidy up. The next one goes to the other PC.
- **Claude Code is told, not forced.** Only it knows whether a command needs what stays
  here, such as passwords or a build in an ignored folder.

## Projects that are looked after

- **A big check is a task with steps** that runs only when nobody waits for anything.
  Any other command ends it, and it starts again later. A step that fails does not stop
  the others, except the installation of packages.
- **Its result belongs to exact files.** Their hashes are remembered, so the same state
  is never checked twice, and the window says when something has changed since.
- **It never brings files back.** What it leaves in the copy is removed before the next
  command there.
- **A backup is one git bundle** in a folder shared in one direction, so the old versions
  stay for 30 days as in any other. It is made like the parcel of a night shift, with a
  temporary index, and changes nothing in the project.

## Not built yet

Shared mouse and keyboard, files through the clipboard, more than one other PC in
a folder, an installer, a signed program.
