# Measurements

**All numbers here come from one PC** (ThinkPad, i5-1345U, 24 GB RAM) with two
copies of UltraSync. They show that things work and compare variants. They do not
predict the speed of two PCs.

| Question | Result |
|---|---|
| Encrypted link between two copies, loopback | 0.4 ms round trip, 1.2 to 2.5 Gbit/s |
| Ethernet of this PC | negotiates only 100 Mbit/s |

## Sending a project, version 0.5

`experiments/slow-link.py` stood between both copies. It limits speed, adds delay
(about 2 ms round trip) and can cut the connection.

| Test | 100 Mbit/s | 1 Gbit/s |
|---|---|---|
| Sending a project, 100 MB and 2000 small files | 10 s | 3 s |
| The same project again, unchanged | 0.7 s | 0.9 s |

With the connection cut, a command from the terminal was reported as lost after
10 s and ended on the other side.

## Shared folders and the window, version 0.6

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

## The silent PC, version 0.8

`node experiments/silent.mjs` sets the three services up on this PC, uses them, tries
to do harm and removes everything. On 2026-12-26 the last full run passed 120 checks and
failed 2, both mistakes of the trial itself. After their repair only the parts with work
and harm ran again, and all 106 checks passed. It has found these mistakes, which are
fixed:

- A bad new version could stay, because the old one had just said that all is well.
- Commands could ping devices at home.
- The trial itself could not see processes of the services, so it had always found
  that none was left.

A browser without a window works there only with `--no-sandbox`. Windows keeps two empty
profiles of the services until its next start, and they are removed then.

The way from 0.6.0 was tried with two copies: the old program sends the new one, which
then replaces the old one and keeps its keys and settings.

## The big check, version 0.9

Two copies on this PC again, with a real Next.js project of 350 tests: installing the
packages, typecheck, lint, format, tests and build took 533 s together the first time.
Two tests ran out of their 30 s there, so the window now says when a slower PC may be
the only reason. The project was the same afterwards, also for git.

Claude Code repaired a small project with one wrong number in 27 s, in a branch of its
own, and the check after taking it over was fine. Backups of four real projects (26 to
138 commits, 0.2 to 4.7 MB) were ready 3 to 5 s after adding them. Clones of them had
all branches, tags and unfinished files.

`experiments/silent.mjs` with 0.9.0 took 704 s and found nothing wrong: 3 programs ready
in 155 s, all 55 attempts of a harmful command were made, going back from a version that
cannot reach its owner took 149 s, and Windows was as before at the end.

## Results that come back quickly

Measured on 2026-12-28 with two copies on this PC and `experiments/slow-link.py` at
100 Mbit/s between them. The project has 350 files, and its command makes the real output
of a Next.js build, 1360 files with 57 MB, by copying it, which alone takes 2 to 3 s.
Two rounds each:

| Test | Before | Now |
|---|---|---|
| Sending the project for the first time | 5.7 to 7.4 s | 1.4 s |
| The next command, nothing changed | 3 s | 0.2 to 0.4 s |
| Command and its whole output back | 33 to 46 s | 10 to 12 s |
| The same when the output is already here | 50 to 54 s | 5.5 to 6.3 s |

Files were read, sent and written one after another, while the virus scanner looked at
each. Now 16 go at once, only those that differ travel, and they are compressed: this
output to a quarter, source code to a half. The content now takes about 1.3 s on the way.
Of the rest, 3 to 4 s go to the first reading of the new files, which the scanner checks.

## A faster check instead of a second PC

On 2026-12-28 the typecheck of the project from the big check (three runs each, on this
PC, nothing else changed):

| Compiler | Time |
|---|---|
| TypeScript 5.9.3 | 16 to 23 s |
| TypeScript 7.1.2, written in Go | 1.6 to 2.9 s |

Both found the same four mistakes in a file made for that. An older PC cannot be faster
than this by doing the typecheck ahead, so with TypeScript 7 that is not worth it.
typescript-eslint 8.78 does not take TypeScript 7 yet, so a project needs both for now.

## Two real PCs

On 2026-12-29 a desktop with an i5-6400 (4 cores, 8 GB, Windows 10) worked as a silent PC
for a laptop with 12 threads (Windows 11), over a cable at
100 Mbit/s. The project was a website made with Next.js, 359 files, 381 tests. Two runs each:

| Work | Laptop | Desktop, called from the laptop |
|---|---|---|
| Typecheck | 22.2 and 8.4 s | 5.5 s |
| Lint | 25.8 and 21.2 s | 12.2 s |
| Tests | 26.8 and 23.4 s | 28.5 and 28.9 s |
| All three, one after another | 66 and 78 s | 45 s |
| Tests on the laptop, the other two on the desktop | | 34 and 32 s |

- The packages took 242 s to install the first time, while Claude Code was still being
  copied there. The laptop needed 119 s.
- Sending the whole project took 1.7 s with 0.8.0, and the next command 0.4 to 0.6 s.
- A command that makes 1360 files with 57 MB came back in 11 to 15 s, all files the same.
- The desktop took a new version from the laptop by itself, within 10 s.
- The big check ran 309 s with the packages and found real mistakes in unfinished work.
- Commands could not open `C:\Users` there.

It also showed what two copies on one PC had not:

- The processor of a silent PC always seemed idle, because services may not read the
  counters of Windows. The load now comes from `GetSystemTimes`.
- Programs could not ask Windows for the full path of a file, which it refuses to a
  process without the right to pass through closed folders. For Node there is
  `scripts/real-paths.cjs`. `next build` still failed, because its part written in Rust asks
  Windows directly. Giving the right back would have opened files of people in folders
  that were only closed at the top. Version 1.0 closes every file, see below.
- After an update, Node and Git came only 5 minutes later.

Earlier, with 0.6.0, a file of 18 MB arrived there, and a signal over the cable woke it up
within 10 s.

## Both real PCs at once, version 1.0

Measured on 2026-12-29 and 30 with the same two PCs and cable, in a clone of the same
project with 42 files of tests. Every round begins with a changed file.

| Work | Laptop alone | With the desktop |
|---|---|---|
| `usync check`: types, lint, format and tests | 31.9 and 31.4 s | 22.8, 21.6, 20.1 and 18.9 s |
| The same again after a minute, nothing changed | the same | 0.0 to 0.1 s, once 16.6 s |
| The four one after another, with npm | 45 and 43 s | |
| Typecheck and lint at once on the desktop | | 13.5 and 13.3 s |
| `next build`, only on the desktop | 29.9 s | 91.4 s the first time, then 31.7 s |

- Before the desktop is trusted, everything also runs here, which took 32 to 35 s.
- The first installation of packages took about two minutes to four. It used to begin
  again after every change of a file, so whoever was writing code never got any help.
- **Running tests in parts was built, measured and removed.** `npm test` became 13 %
  faster (17.3 instead of 19.9 s), and `usync check` slower, 22.4 instead of 20.9 s. Hence
  tests that nobody has run ahead still take 19 to 23 s; the goal was 17.
- A wrong type, a hook of React in a condition and a failing test were all found, with the
  desktop and, for the test, also without it.
- In a new session of Claude Code, `npm run typecheck` in its Bash tool came from the
  desktop. Its PowerShell started the real npm.
- **A restart without logging in:** the desktop was back 17 to 18 s after it left. A
  command that waited for its turn was finished afterwards. One that had already begun
  stays interrupted on purpose, because running it twice could do harm.
- New versions were on the desktop within 8 s, seven times.
- A command for a project in which the desktop does checks ahead begins there after 0.9 to
  2.4 s. Before that was repaired, it was refused.
- After ten answers that nobody has compared, this PC runs a check once more itself. Such
  a round took 26 to 28 s, and 58 s right after a new version.

`next build` failed there at first, with both Turbopack and webpack, because SWC asks
Windows for full paths. Now commands may pass through folders once every file of people is
closed to them, see `lock.rs`. On the real desktop they had that right within a minute
after the update, and `C:\Users`, the public files, the profile `Default` and the keys and
received files of UltraSync still refused them.

The whole trial of the silent PC on the laptop took 552 s and found nothing wrong. No
command could read, change or open a closed file, and Windows was as before afterwards.

## What people really wait for, version 1.1

Real work with Claude Code showed where the time goes. **About three of four typechecks
begin in the same command that has just changed a file.** Work done ahead cannot help
there, because there is no time before it. Hardly any command ran in PowerShell, so
sharing checks from there was not worth building.

So the first test is: change a file, and then types, lint and tests one after another in
the same command. Every round changes the file again.

| | Rounds | Time |
|---|---|---|
| Laptop alone | 1 (another one, the first after a pause, took 91.2 s) | 45.2 s |
| Version 1.0, once trusted | 4 | 38.3 to 40.5 s |
| Version 1.1, once trusted | 9 | 28.6 to 31.2 s |

- Lint is quicker because it begins there together with the types (7.7 s and before 10.8 s).
  The types alone gain nothing: 6.3 s, and 5.2 s before.
- The tests take 16.6 instead of 22 s, because each PC runs one half. Halves had been
  removed from 1.0, where they gained only 13 % and slowed `usync check` down. There the
  tests still run whole.
- Every tenth round is slower, 36.4 s, because both PCs are compared again.

**Browser tests**, 87 tests in 15 files with Playwright and `next dev`:

| | Time |
|---|---|
| Laptop alone | 516 and 558 s |
| Desktop, only the tests | 443 s (laptop 495 s) |
| `usync check --browser`, division kept | 268 and 265 s |

- Before this, they never ended there: `taskkill` of Windows needs a service that commands
  on a silent PC may not use, so Playwright waited for ever for the end of its server.
- These tests depend on each other. The first idea, to balance the files again after
  every run and learn from failures, needed 619 s and then 1000 s, and **said once that
  something was wrong when nothing was**. Now a division that was fine is kept, and a new
  one is wrong only if the same files also fail together with all files before them.
- Here the first division was already a good one. A project with less luck pays with one
  or two runs that are longer than on one PC.

## Other work during a game

On 2026-12-31 on the laptop (i5-1345U, Iris Xe), which has a much better graphics chip
than the desktop (HD 530). The game was a pretended one: a picture in full HD drawn with
Direct3D 11, and some work for the processor before each. The other work were 8 threads in
Node. The three ways took turns every 1.5 s, 30 times each, because a real game was open
too and disturbed everything:

| Other work | Pictures a second | Worst 1 % |
|---|---|---|
| none here, as when the other PC does it | 48.5 | 91 ms |
| here, but giving way | 33.7 | 92 ms |
| here as usual | 30.5 | 105 ms |

- Compared in pairs, no work here gave 43 % more pictures than work as usual (better in 23
  of 30), and work that gives way 13 % more (better in 22 of 30). It did a quarter less.
- A first try with 5 s for each way and 5 rounds showed nothing, because the differences
  between the rounds were larger than those between the ways.
- With a real game in front, UltraSync recognized it, left its priority alone and slowed 39
  processes of VS Code, Claude Code and Node down. Turned off, all were as before.
- Windows passes a low priority on to whatever a slow program starts, so at first a server
  started during a game stayed slow after it. Now it gets the usual priority back too.
  A game that a slow program has started is never left slow.
- Looking at another window for 5 s in the middle of a game changed nothing, as intended.
  After the game had ended, all tools had their usual priority again within 19 s.
- With a real game in front, the processor was 54 to 91 % busy, of which the game
  took 24, but its graphics only 17 %. So the processor is what others should leave alone.
- At 85 % of the memory in use, the tools went from 2.4 to 0.3 GB, and after 20 minutes
  of work they had 1.5. 3.6 GB were free before and 6.0 then, but other programs come and
  go too.
- A program that only this PC has made `usync run --auto` fail during a game. Now it asks
  first, and runs such a command here. 8 s of work on the desktop took 10.7 s in all.
- **Not measured:** pictures a second in a real game.

## Energy saver at the charger

On 2027-01-01 on the same laptop, plugged in, 58 °C, power mode Balanced. Windows had its
energy saver always on. The same pretended game ran alone, three times 10 s for each line,
first with the saver, then without, then with it again:

| Energy saver | Full HD | 1280 × 720 | Worst 1 %, Full HD | Power of the chip, Full HD |
|---|---|---|---|---|
| on | 80 | 107 | 17.8 ms | 6.7 W |
| off | 119 | 177 | 13.8 ms | 10.2 W |

- With the saver on, the processor ran at 66 to 79 % of its nominal speed, without it at
  118 to 181 %. No run with it on was as fast as any without it.
- Choosing another power mode changed nothing as long as the saver was on.
- **Not measured:** a real game. One that already reaches the limit of the screen, often
  60, cannot show more.

## Still open

- A pulled cable, and falling asleep and waking up as a silent PC.
- A night shift on the real silent PC, which needs a login for Claude Code there.
- Shutting down the other PC, and the firewall prompt.
- The shared clipboard after a locked PC is unlocked.

Measurements of AI models and video conversion belong to version 0.6, which was
the last one with these functions.
