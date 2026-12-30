# Security

**Pair only PCs you fully trust.**

With **This PC helps** turned on, a paired PC can run **any** command with your
user rights, which is full control of your account. It can also put this PC to
sleep, restart it and shut it down. This is off by default. Copies of the projects
stay in `%LOCALAPPDATA%\usync\workspaces` on the PC that ran them. Paths sent by
the other PC are checked: they cannot leave the project folder, follow links in
it, or touch `.git`.

Without this permission a paired PC can still:

- change and delete files **in folders that you both share**. You confirm each
  folder, and old versions stay for 30 days. A shared program or script that you
  start later runs with your rights, so share folders only with PCs you trust.
- send files to the folder for received files. They never replace anything and
  UltraSync never opens them.
- see the name, processor, memory and load of this PC.
- with the shared clipboard, which is off by default and must be on on both PCs,
  read each new text or picture that you copy. Entries that password managers mark
  as private are left out; a password copied from elsewhere is not recognized.

A **silent PC** works for its owner without anyone logged in. Commands run there under
an account of their own and can use the internet, but not files of people, the keys of
UltraSync, or other devices at home. Limits that you should know:

- A project that you send there, and everything its commands can read in it, can reach
  the internet.
- Windows sends pings and opens shared folders itself, so a rule cannot tell who asks.
  While a PC is silent, **nobody** on it can ping devices at home or open their shared
  folders.
- Commands may pass through closed folders, because `next build` and other programs
  need that. They get this right only while **every single file** of people on that PC
  refuses them, not only the folders above. UltraSync checks that at each start, once a
  day, and for new disks and folders within a minute. A new disk takes the right away
  at once. Two things stay open until the next check: a file that is moved from a folder
  of Windows or programs, which keeps its old permissions, and a file or folder that
  someone shares with everyone, because Windows puts that before what we refuse.
- `taskkill` is ours there, because the one of Windows needs a service that commands may
  not use. It has no rights of its own, so commands end only what belongs to them.
- The limits hold as long as Windows and its firewall do. They are tried with a harmful
  command on a real installation, see [measurements](docs/measurements.md).

The **big check** sends a project to the other PC by itself after changes, and its
backup contains the whole git history. Files that look like passwords stay here, unless
you allow them for the project. Only names of files are compared, and only in the last
commit of each branch: a password deleted in an older commit still travels in the
history. **Repair with Claude** gives Claude the output of the failed checks.

What protects you from everyone else:

- All traffic uses TLS 1.3. Each side accepts only the exact certificate pinned
  during pairing. Unpaired devices fail in the handshake.
- The pairing code covers both certificates and random values fixed in advance,
  so someone in the middle has one guess in a million per attempt.
- Unpairing applies to new connections at once. Remove the device on both PCs.
- The window is a local page on 127.0.0.1. Every request needs a random key made
  at each start, so other web pages and other PCs cannot control UltraSync.
- Until the firewall allows UltraSync, the window program does not listen on the
  network at all.

Known limits:

- Programs of the same user can read the key of the window and the private key.
- The private key in `%LOCALAPPDATA%\usync` is protected only by file permissions.
- Work that is already running for the other PC may finish after unpairing.
- `.ultrasync` in a shared folder contains old versions of files, also deleted ones.
