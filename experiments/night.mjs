// A short night with the real Claude Code: two UltraSync programs on this PC,
// one plays the laptop and one the desktop. The "laptop" is closed while the
// other one works.
//
//   cargo build && node experiments/night.mjs [model] [seconds the laptop is away]
//
// Uses your own Claude Code login. Everything is in a temporary folder.

import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";

const model = process.argv[2] ?? "haiku";
const away = Number(process.argv[3] ?? 30);
const usync = path.resolve(import.meta.dirname, "../target/debug/usync.exe");
const root = fs.mkdtempSync(path.join(os.tmpdir(), "usync-night-"));
const project = path.join(root, "project");
const git = (...a) => execFileSync("git", a, { cwd: project, encoding: "utf8" }).trim();
const sleep = (s) => new Promise((r) => setTimeout(r, s * 1000));
const begin = Date.now();
const log = (...a) => console.log(`${String(Math.round((Date.now() - begin) / 1000)).padStart(4)} s `, ...a);

class Pc {
  constructor(name, port) {
    Object.assign(this, { name, port, home: path.join(root, name) });
    fs.mkdirSync(this.home);
    fs.writeFileSync(path.join(this.home, "config.json"), JSON.stringify({ name, port, pair_port: port + 1, helper: true }));
  }
  async start() {
    this.child = spawn(usync, ["--home", this.home, "app", "--no-window"], { stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, USYNC_LANG: "sk" } });
    for await (const line of readline.createInterface(this.child.stdout)) {
      if (!line.startsWith("http")) continue;
      [this.url, this.key] = line.split("/#");
      break;
    }
    this.child.stdout.resume();
  }
  stop() {
    const gone = new Promise((r) => this.child.once("exit", r));
    this.child.kill("SIGKILL");
    return gone;
  }
  async ask(request) {
    const r = await fetch(`${this.url}/api`, { method: "POST", headers: { "X-UltraSync": this.key }, body: JSON.stringify(request) });
    const answer = await r.json();
    if (!r.ok) throw new Error(answer.error);
    return answer;
  }
}

fs.mkdirSync(project);
git("init", "-q", "-b", "main");
git("config", "user.name", "Test");
git("config", "user.email", "test@example.invalid");
fs.writeFileSync(path.join(project, "package.json"), JSON.stringify({ name: "night", private: true, scripts: { test: "node --test" } }, null, 2));
fs.writeFileSync(path.join(project, "slug.js"), "// Turns a title into the name of a page.\nexports.slug = (s) => s;\n");
git("add", "-A");
git("commit", "-qm", "start");

// The evening: something is agreed in a session.
const id = randomUUID();
const claude = (prompt, ...args) => execFileSync("claude", ["-p", "--model", model, "--strict-mcp-config", "--permission-mode", "acceptEdits", "--permission-prompts", "none", ...args], { cwd: project, input: prompt, encoding: "utf8" });
claude("Dohodneme sa, čo má robiť slug.js: malé písmená, bez diakritiky, medzery na pomlčky, a na konci vždy prípona \"-kniha\", lebo sú to stránky kníh. Zatiaľ nič nemeň, iba potvrď.", "--session-id", id);
fs.writeFileSync(path.join(project, "notes.txt"), "rozrobené\n");
log("the session is ready");

const first = 48000 + Math.floor(Math.random() * 900) * 2;
const laptop = new Pc("laptop", first), desktop = new Pc("desktop", first + 2);
// Ends the two programs from above, also after a failure.
process.on("exit", () => [laptop, desktop].forEach((pc) => pc.child?.kill("SIGKILL")));
await laptop.start();
await desktop.start();
// Pairing, as if both users had compared the codes.
const print = (pc) => execFileSync(usync, ["--home", pc.home, "fingerprint"], { encoding: "utf8" }).trim();
const peer = (pc) => [{ name: pc.name, fingerprint: print(pc), addr: `127.0.0.1:${pc.port}` }];
fs.writeFileSync(path.join(laptop.home, "peers.json"), JSON.stringify(peer(desktop)));
fs.writeFileSync(path.join(desktop.home, "peers.json"), JSON.stringify(peer(laptop)));

const task = await laptop.ask({ do: "handoff", session: id, model, prompt: "Naprogramuj slug.js podľa dohody, pridaj k nemu testy a spusti ich." });
const mine = async () => (await laptop.ask({ do: "state" })).tasks.find((t) => t.id === task);
for (let t; !(t = await mine()).shift.answers; ) {
  if (t.error) throw new Error(t.error);
  await sleep(0.5);
}
log("Claude answers on the other PC, closing the laptop");
await laptop.stop();
fs.writeFileSync(path.join(project, "notes.txt"), "rozrobené aj ráno\n");
await sleep(away);
await laptop.start();
log("the laptop is open again");
let done;
while (!(done = await mine()).shift.back) {
  if (done.error) throw new Error(done.error);
  await sleep(1);
}
const { report, branches, session } = done.shift.back;
log("result:", JSON.stringify({ ended: report.ended, outcome: report.outcome, branches }));
console.log("\n--- output\n" + (await laptop.ask({ do: "task_output", id: task })).join("\n"));
console.log("\n--- what it said at the end\n" + report.said);
console.log("\n--- my files:", JSON.stringify(git("status", "--porcelain")), JSON.stringify(fs.readFileSync(path.join(project, "notes.txt"), "utf8")));
await laptop.ask({ do: "shift_adopt", id: task });
const { slug } = (await import("file:///" + path.join(project, "slug.js").replaceAll("\\", "/"))).default;
console.log('\n--- taken over, slug("Žltý kôň") =', slug("Žltý kôň"));
console.log("--- the session goes on:", claude("Bez nástrojov, jednou vetou: aká prípona bola dohodnutá a koľko testov si napísal?", "--resume", session).trim());
await laptop.stop();
await desktop.stop();
console.log(`--- the sessions of this test stay in ~/.claude/projects, in folders with ${path.basename(root)} in their name`);
fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
