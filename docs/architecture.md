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
- **No TLS session resumption.** It would skip the certificate check and let an
  unpaired PC back in.

## Not built yet

File transfer and remote jobs, shared mouse, keyboard and clipboard, a window
and installer, tensor parallelism, RDMA over USB4.
