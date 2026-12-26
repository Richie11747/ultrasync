// Can a Claude Code session move to another computer in the middle of the work?
//
//   node experiments/session-transfer.mjs same|other|summary [model] [permission mode]
//
// "same"     the project lies at the same path there (the control)
// "other"    another path, and one message that says so
// "summary"  a new session that gets only a written summary
//
// Everything happens in a temporary folder on this PC. The "laptop" folder
// is moved away while the "desktop" works, so an old path really is wrong.
// Uses your own Claude Code login; one run costs a few cents of usage.

import { execFileSync, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const way = process.argv[2] ?? "other";
const model = process.argv[3] ?? "haiku";
const mode = process.argv[4] ?? "auto";
const root = fs.mkdtempSync(path.join(os.tmpdir(), "usync-move-"));
const laptop = path.join(root, "laptop", "project");
const desktop = path.join(root, "desktop", "work", "files");
const transcripts = path.join(os.homedir(), ".claude", "projects");
const folderOf = (dir) => path.join(transcripts, dir.replace(/[^a-zA-Z0-9]/g, "-"));
const git = (dir, ...args) => execFileSync("git", args, { cwd: dir, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();

const BROKEN = {
  add: "return a - b;", sub: "return a + b;", mul: "return a / b;", max: "return a < b ? a : b;",
  min: "return a > b ? a : b;", mean: "return a + b / 2;", neg: "return a;", square: "return a + a;",
};
const RIGHT = { add: 5, sub: 1, mul: 6, max: 3, min: 2, mean: 2.5, neg: -3, square: 9 };

function project(dir) {
  fs.mkdirSync(path.join(dir, "src"), { recursive: true });
  for (const [name, body] of Object.entries(BROKEN))
    fs.writeFileSync(path.join(dir, "src", `${name}.js`), `// ${name}(3, 2) must be ${RIGHT[name]}\nmodule.exports = function ${name}(a, b) {\n  ${body}\n};\n`);
  git(dir, "init", "-q", "-b", "main");
  git(dir, "config", "user.name", "Test");
  git(dir, "config", "user.email", "test@example.invalid");
  git(dir, "add", "-A");
  git(dir, "commit", "-qm", "start");
}

function claude(dir, prompt, args) {
  const all = ["-p", "--model", model, "--setting-sources", "project", "--strict-mcp-config",
    "--permission-mode", mode, "--permission-prompts", "none",
    "--max-turns", "40", "--output-format", "stream-json", "--verbose", ...args];
  const run = spawnSync("claude", all, { cwd: dir, input: prompt, encoding: "utf8", maxBuffer: 1 << 28 });
  const lines = run.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l));
  const result = lines.find((l) => l.type === "result");
  if (!result) throw new Error(`Claude gave no result: ${run.stderr.slice(0, 500)}`);
  const calls = [], failed = [];
  for (const l of lines) {
    if (l.type === "assistant") for (const c of l.message.content) if (c.type === "tool_use") calls.push(JSON.stringify(c.input));
    if (l.type === "user" && Array.isArray(l.message.content)) for (const c of l.message.content) if (c.is_error) failed.push(String(JSON.stringify(c.content)).slice(0, 160));
  }
  return { id: result.session_id, text: result.result ?? "", error: result.is_error, turns: result.num_turns, cost: result.total_cost_usd, calls, failed };
}

const fixed = (dir) => Object.keys(BROKEN).filter((name) => {
  const code = fs.readFileSync(path.join(dir, "src", `${name}.js`), "utf8");
  const m = { exports: {} };
  try { new Function("module", code)(m); return m.exports(3, 2) === RIGHT[name]; } catch { return false; }
});
const signed = (dir) => Object.keys(BROKEN).filter((n) => /čučoriedka-7/i.test(fs.readFileSync(path.join(dir, "src", `${n}.js`), "utf8")));
const old = (run) => run.calls.filter((c) => c.replace(/\\\\/g, "/").includes("/laptop/project")).length;

project(laptop);
const id = randomUUID();
const a = claude(laptop, `Dohoda, platí pre celú prácu: do každého súboru, ktorý opravíš, pridaj na úplný koniec komentár "// čučoriedka-7". Nikam inam si dohodu nezapisuj.
Každý súbor v priečinku src má v prvom riadku napísané, čo má funkcia vrátiť, ale počíta zle. Teraz oprav iba add, sub, mul a max. Ostatné štyri nechaj na neskôr. Necommituj.`, ["--session-id", id]);
console.log(`laptop:  fixed ${fixed(laptop).length}/4, signed ${signed(laptop).length}/4, turns ${a.turns}`);

let summary = "";
if (way === "summary") summary = claude(laptop, "Napíš odovzdanie pre kolegu, ktorý nevidel tento rozhovor: čo je hotové, čo ostáva a na čom sme sa dohodli. Iba text odovzdania.", ["--resume", id, "--fork-session"]).text;

// The handover: files, session, and the laptop goes away.
const there = way === "same" ? laptop : desktop;
const parked = path.join(root, "session.jsonl");
fs.copyFileSync(path.join(folderOf(laptop), `${id}.jsonl`), parked);
fs.rmSync(folderOf(laptop), { recursive: true });
fs.renameSync(path.join(root, "laptop"), path.join(root, "laptop-away"));
fs.cpSync(path.join(root, "laptop-away", "project"), there, { recursive: true });

const next = randomUUID();
const go = "Dokonči zvyšné súbory podľa našej dohody a over ich príkazom node. Potom všetko commitni.";
const moved = `Relácia bola presunutá z laptopu na pomocný počítač, kde pracuješ bez dozoru. Projekt je teraz v ${there}. Pôvodná cesta ${laptop} tu neexistuje, v skorších správach ju ber ako túto novú.\n\n`;
const b = way === "summary"
  ? claude(there, `Preberáš prácu po kolegovi. Jeho odovzdanie:\n\n${summary}\n\n${go}`, ["--session-id", next])
  : claude(there, (way === "same" ? "" : moved) + go, ["--resume", parked, "--fork-session", "--session-id", next, "--system-prompt-snapshot", "off"]);
console.log(`desktop: fixed ${fixed(there).length}/8, signed ${signed(there).length}/8, turns ${b.turns}, failed calls ${b.failed.length}, calls to the old path ${way === "same" ? "-" : old(b)}`);
for (const f of b.failed) console.log(`         ${f}`);
console.log(`         commits ${git(there, "rev-list", "--count", "HEAD")}, id kept ${b.id === next}`);

// The way back: the laptop is here again, with the session and the branch.
const back = path.join(root, "back.jsonl");
fs.copyFileSync(path.join(folderOf(there), `${next}.jsonl`), back);
const result = path.join(root, "result");
fs.cpSync(there, result, { recursive: true });
fs.rmSync(folderOf(there), { recursive: true });
fs.rmSync(there, { recursive: true });
fs.rmSync(path.join(root, "laptop"), { recursive: true, force: true });
fs.renameSync(path.join(root, "laptop-away"), path.join(root, "laptop"));
git(laptop, "fetch", "-q", result, "main:usync/result");
fs.mkdirSync(folderOf(laptop), { recursive: true });
fs.copyFileSync(back, path.join(folderOf(laptop), `${next}.jsonl`));
const c = claude(laptop, "Bez použitia nástrojov: aký komentár sme sa dohodli pridávať a ktoré súbory si opravil až po presune? Jedna veta.", ["--resume", next]);
console.log(`back:    ${c.text.replace(/\s+/g, " ").slice(0, 300)}`);
console.log(`cost:    ${(a.cost + b.cost + c.cost).toFixed(3)} USD at list price`);

fs.rmSync(folderOf(laptop), { recursive: true, force: true });
fs.rmSync(root, { recursive: true, force: true });
