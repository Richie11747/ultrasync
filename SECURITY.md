# Security

**Pair only PCs you fully trust.** A paired PC can start an AI worker on yours.
The worker is llama.cpp's RPC server, which its authors call insecure and which
has had remote code execution bugs (for example CVE-2026-34159). Treat pairing
as giving the other PC control of your user account.

It can also run the programs you list with `usync allow`, with any arguments and
with your user rights. The list is empty by default. A program such as ffmpeg
can read and write any of your files.

With `usync commands on`, a paired PC can run **any** command with your user
rights, which is full control of your account. This is off by default. Copies of
the projects stay in `%LOCALAPPDATA%\usync\workspaces` on the PC that ran them.
Paths sent by the other PC are checked: they cannot leave the project folder,
follow links in it, or touch `.git`. The same permission covers sleep, restart
and shutdown from the other PC.

Without these permissions a paired PC can still:

- change and delete files **in folders that you both share**. You confirm each
  folder, and old versions stay for 30 days. A shared program or script that you
  start later runs with your rights, so share folders only with PCs you trust.
- send files to the folder for received files. They never replace anything and
  UltraSync never opens them. This can be turned off.
- see the name, processor, memory and load of this PC.
- with the shared clipboard, which is off by default and must be on on both PCs,
  read each new text or picture that you copy. Entries that password managers mark
  as private are left out; a password copied from elsewhere is not recognized.

What protects you from everyone else:

- All traffic uses TLS 1.3. Each side accepts only the exact certificate pinned
  during pairing. Unpaired devices fail in the handshake.
- The pairing code covers both certificates and random values fixed in advance,
  so someone in the middle has one guess in a million per attempt.
- Unpairing applies to new connections at once. Remove the device on both PCs.
- AI engines listen on 127.0.0.1 only and are reached through the tunnel.
- The engine is a fixed build, checked by SHA-256 before it is unpacked.
- The window is a local page on 127.0.0.1. Every request needs a random key made
  at each start, so other web pages and other PCs cannot control UltraSync.
- Until the firewall allows UltraSync, the window program does not listen on the
  network at all.

Known limits:

- Other programs on the same PC can reach the engines on 127.0.0.1. Programs of
  the same user can also read the key of the window and the private key.
- Engines run with your normal user rights, not in a sandbox.
- The private key in `%LOCALAPPDATA%\usync` is protected only by file permissions.
- Work that is already running for the other PC may finish after unpairing.
- `.ultrasync` in a shared folder contains old versions of files, also deleted ones.
