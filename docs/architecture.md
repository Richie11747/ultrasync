# Architecture

One program, `usync.exe`, runs on both PCs. `usync agent` serves requests of the
paired PC. All other commands are clients. There is no master: whoever starts a
task coordinates it.

    PC A: usync serve                                PC B: usync agent
      llama-server -> 127.0.0.1 -> TLS 1.3 tunnel -> 127.0.0.1 -> ggml-rpc-server

| Crate | Task |
|---|---|
| `core` | settings, identity, protocol messages |
| `net` | discovery (mDNS), pairing, TLS, tunnel, link measurement |
| `planner` | decides where a model runs; pure functions |
| `ai` | installs and runs llama.cpp, downloads models, reads GGUF headers |
| `jobs` | shares files between the PCs, converts videos, runs commands in a copied project |
| `agent` | serves the paired PC |
| `cli` | commands |

## Decisions

- **One TCP connection per purpose**, so bulk data never delays anything else.
- **Connect on demand.** Nothing has to be repaired after sleep or a network
  change. A PC that moved is found again by its fingerprint.
- **Worker lifetime is a connection.** The worker runs while its control
  connection lives. Heartbeats end it within 12 s if a cable is pulled.
- **Job objects** make Windows end the engines when `usync` ends, even by a crash.
- **`--n-gpu-layers` is the split.** With a CPU build of llama.cpp the only
  offload device is the peer, so the option states how many layers go there.
- **Jobs are pulled, not assigned.** A free PC takes the next file, so no speed
  estimate is needed. A PC with nothing left repeats a file the other one still
  works on, and the first result counts. A slow or lost PC cannot hold up the end.
- **A job's lifetime is its connection**, as with the worker. Only the file
  extension is taken from the other PC, never a name or path.
- **Videos are cut at key frames without re-encoding**, converted in pieces and
  joined. The sound is converted once, in one piece. The number of frames is
  compared before the result is saved.
- **A command runs in a mirror of the project.** File lists are compared by BLAKE3
  hash and only differences are sent, in both directions. Build folders stay in the
  mirror, so repeated builds are quick. If the connection ends, a job object ends
  the command and everything it started.
- **A background task belongs to the agent**, not to a connection. Its output and
  the list of received files wait in the workspace until the client confirms that
  it has the result.
- **After a command only files with a new size or time are read.** Reading all of
  them made virus scanners check every new file, which took longer than sending.
- **No TLS session resumption.** It would skip the certificate check and let an
  unpaired PC back in.

## Not built yet

Folder transfer, shared mouse, keyboard and clipboard, a window
and installer, tensor parallelism, RDMA over USB4.
