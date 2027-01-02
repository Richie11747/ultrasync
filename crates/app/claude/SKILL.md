---
name: other-pc
description: Uses the second PC of this person through UltraSync. Use it when they want something done "on the desktop", "on the other PC", "overnight" or "while I sleep" (na desktope, na druhom PC, cez noc, odovzdaj to), when they ask what the other PC is doing, or when a long command should not slow this PC down. Also use it before you say that a change in a project with npm is finished, to run all its checks on both PCs.
---

# The other PC

UltraSync connects this PC with a second one that nobody sits at. It works in a copy
of the project, so nothing here changes until a result comes back. These commands
work in the Bash tool:

| Command | What it does |
|---|---|
| `usync check` | runs types, lint, format and tests of this project on both PCs at once |
| `usync check --browser` | runs all browser tests (Playwright) on both PCs, some files on each |
| `usync tasks` | what the other PC is doing, and what it has finished |
| `usync handoff "what is left to do"` | hands over **this session** with the project as it is now |
| `usync handoff --until 6:30 "…"` | the same, and at that time whatever is done comes back |
| `usync handoff --new --wait "…"` | a second Claude does a separate task there; ends when the result is here |
| `usync run -- npm run build` | runs one long command there, with its output here |

## Handing over this session

Do it only when the person asks for it. Write down in one or two sentences what is
left and when it is finished, because nobody answers questions there. Once the
command says that the other PC has it, stop working on the task here and tell the
person that this PC may sleep. The result comes back as a new branch `usync/…` and
as a session that can go on. Their branch and unfinished files stay untouched.

## A second Claude for a separate task

Good for work that does not touch the files you are changing: tests for a finished
part, a review, documentation, looking for the cause of an error. Both use up the
same subscription, so offer it, and start it only when the person agrees.

1. Start `usync handoff --new --wait "…"` in the background. The text has to say
   everything that Claude there needs to know: it does not see this conversation.
2. Go on here. When the command ends, it prints a summary and the branch.
3. Read the changes with `git diff HEAD...usync/…` before you rely on them. Merge
   only when the person wants it.

## Checks

Before you say that a change is finished, run `usync check` in the project folder. It
prints one line for each check, then the whole output of those that failed, and ends
with 1 if any did. It is faster than running them one after another.

`npm run typecheck`, `npx eslint`, `npm test` and similar checks need nothing special.
The other PC does them ahead after every change, and you get the answer from
whichever PC has it first. A line starting with `usync:` says when it
came from there. This works only in the Bash tool: PowerShell starts the real npm.

When the person plays a game on this PC, start long commands with `usync run --auto -- …`.
They then go to the other PC, and run here if it is off or does not have the program.
For more than a few minutes of work, offer `usync handoff`: then this PC is free for the game.

Run all browser tests with `usync check --browser` instead of `npx playwright test`, and in
the background, because they take minutes. A few files of them are quicker without it, and
`usync run -- npx playwright test e2e/login.spec.ts` keeps this PC free.

The other PC is trusted with a check only after both have said the same twice, and
tests that fail there are run here again. If a result looks wrong anyway, run it here
with `USYNC_OFF=1 npm run typecheck`.

## What must not go there

Files that look like passwords, such as `.env.local`, stay here on purpose. So do
not hand over anything that needs them: tests against a live database, deploying,
or websites where someone has to log in. Never work around it by copying the values.
