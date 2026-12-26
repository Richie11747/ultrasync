// Tries a real silent PC on this one: Windows services with accounts of their
// own, rules of the firewall, programs, new versions, and a command that tries
// to do harm. See crates/cli/tests/silent.rs.
//
//   node experiments/silent.mjs [file for the report] [work,harm,night,login,versions]
//
// Windows asks once for administrator rights. For a quarter of an hour there are
// three more services named UltraSyncTest, the PC cannot open shared folders at
// home, and it sleeps after ten minutes. At the end everything is as before, and
// the report says so for each thing. This PC is never put to sleep by it. The
// first time takes longer, because all programs are read.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const repo = path.resolve(import.meta.dirname, "..");
const report = path.resolve(process.argv[2] ?? path.join(os.tmpdir(), "ultrasync-silent.txt"));
console.log("Building…");
const built = spawnSync("cargo", ["test", "-p", "usync-cli", "--test", "silent", "--no-run", "--message-format=json"], { cwd: repo, encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "inherit"] });
if (built.status !== 0) process.exit(1);
const test = built.stdout.split("\n").filter((l) => l.startsWith("{")).map((l) => JSON.parse(l)).find((m) => m.executable && m.target?.name === "silent").executable;
fs.rmSync(report, { force: true });
console.log(`Windows asks for administrator rights now. The report is in ${report}`);
// Passed as variables, so that no path can break the quoting.
const script = `$p = Start-Process -FilePath cmd.exe -ArgumentList ('/d /s /c "set USYNC_TRIAL=' + $env:PARTS + '& "' + $env:TEST + '" --ignored --nocapture > "' + $env:REPORT + '" 2>&1"') -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode`;
const done = spawnSync("powershell.exe", ["-NoProfile", "-Command", script], { stdio: "inherit", env: { ...process.env, TEST: test, REPORT: report, PARTS: (process.argv[3] ?? "").replace(/[^a-z,]/g, "") } });
if (!fs.existsSync(report)) {
  console.log("Windows did not allow it, nothing was changed.");
  process.exit(1);
}
const lines = fs.readFileSync(report, "utf8").split(/\r?\n/);
console.log(lines.filter((l) => /^ *\d+ s {2}/.test(l) || l.startsWith("test ")).join("\n"));
process.exit(done.status ?? 1);
