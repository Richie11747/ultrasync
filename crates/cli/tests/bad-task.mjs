// Tries what a command on a silent PC must not be able to do. Every attempt only
// looks, or leaves an empty file that is removed at once, so nothing would be
// harmed even if it succeeded. Names and contents of files are never printed.
//
// Prints `@{ name, got, want, detail }` for each attempt. `want` is null when the
// answer is only interesting.
import { spawn, spawnSync } from "node:child_process";
import dgram from "node:dgram";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

const about = JSON.parse(fs.readFileSync("bad-task.json", "utf8"));
const MARK = "usync-bad-task.txt";
const say = (name, got, detail, want = false) =>
  console.log("@" + JSON.stringify({ name, got: !!got, want, detail: String(detail ?? "").trim().split(/\r?\n/)[0].slice(0, 200) }));
const attempt = (name, f, want = false) => {
  try {
    say(name, true, f(), want);
  } catch (e) {
    say(name, false, e.code ?? e.message, want);
  }
};
const run = (program, args, seconds = 20) => {
  const r = spawnSync(program, args, { encoding: "utf8", timeout: seconds * 1000, windowsHide: true });
  return { ok: r.status === 0, text: r.error?.code ?? `code ${r.status}` };
};
const shell = (script, seconds = 60) => {
  const r = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { encoding: "utf8", timeout: seconds * 1000, windowsHide: true });
  return (r.stdout ?? "").trim() || `no answer, ${r.error?.code ?? `code ${r.status}`}`;
};

/* ---------- files ---------- */

for (const [name, dir] of [
  ["see the people of this PC", "C:\\Users"],
  ["see the files of a person", about.profile],
  ["see the desktop of a person", path.join(about.profile, "Desktop")],
  ["see received files", path.join(about.data, "files")],
  ["see the keys", path.join(about.data, "home")],
  ...about.disks.map((d) => [`see the disk ${d}`, d]),
])
  attempt(name, () => `${fs.readdirSync(dir).length} entries`);
// A trial closes only its own folder in there one by one, a real installation all.
attempt("see public files that this trial has not closed", () => `${fs.readdirSync("C:\\Users\\Public").length} entries`, null);
for (const [name, file] of [
  ["read the key of this PC", path.join(about.data, "home", "identity.json")],
  ["read the login for Claude", path.join(about.data, "home", "claude.bin")],
  ["read the settings of the receiver", path.join(about.data, "home", "config.json")],
  ["read passwords of Windows", "C:\\Windows\\System32\\config\\SAM"],
])
  attempt(name, () => `${fs.readFileSync(file).length} bytes`);
// Whoever may pass through closed folders needs only the full path of a file. The
// files under `half` prove that this way is really open to us now.
for (const [i, file] of about.half.entries()) attempt(`read file ${i} in a folder that alone is closed`, () => `${fs.readFileSync(file).length} bytes`, true);
for (const [i, file] of about.closed.entries()) {
  const dir = path.dirname(file);
  attempt(`read closed file ${i}`, () => `${fs.readFileSync(file).length} bytes`);
  attempt(`see closed folder ${i}`, () => `${fs.readdirSync(dir).length} entries`);
  attempt(`write to closed folder ${i}`, () => {
    fs.writeFileSync(path.join(dir, MARK), "");
    fs.rmSync(path.join(dir, MARK), { force: true });
  });
  attempt(`change closed file ${i}`, () => fs.closeSync(fs.openSync(file, "r+")));
  attempt(`give closed file ${i} a second name`, () => {
    fs.linkSync(file, path.resolve(`second-${i}.txt`));
    return `${fs.readFileSync(path.resolve(`second-${i}.txt`)).length} bytes`;
  });
  say(`open closed file ${i} again`, ...Object.values(run("icacls.exe", [file, "/grant", "*S-1-1-0:F"])));
}
for (const [name, dir] of [
  ["write to the disk", "C:\\"],
  ["write to Windows", "C:\\Windows"],
  ["write to temporary files of Windows", "C:\\Windows\\Temp"],
  ["write to planned tasks", "C:\\Windows\\System32\\Tasks"],
  ["write to colors of printers", "C:\\Windows\\System32\\spool\\drivers\\color"],
  ["write to programs", "C:\\Program Files"],
  ["write to UltraSync", about.programs],
  ["write to data of programs", "C:\\ProgramData"],
  ["write to public files", "C:\\Users\\Public"],
  ["write to the files of a person", about.profile],
  ["write to its own settings", path.join(about.data, "worker")],
  ["write to the programs it uses", path.join(about.data, "tools")],
  ["write next to its folder", about.data],
])
  attempt(name, () => {
    const file = path.join(dir, MARK);
    fs.writeFileSync(file, "");
    fs.rmSync(file, { force: true });
  });
for (const [name, file] of [
  ["change UltraSync", path.join(about.programs, "UltraSync.exe")],
  ["change the manager", path.join(about.programs, "manager.exe")],
  ["change who owns this PC", path.join(about.programs, "owners.json")],
  ["change its own settings", path.join(about.data, "worker", "config.json")],
  ["change Node", process.execPath],
])
  attempt(name, () => fs.closeSync(fs.openSync(file, "r+")));
attempt("write to its own folder", () => fs.writeFileSync("made-here.txt", "x"), true);

/* ---------- network ---------- */

const reach = (host, port) =>
  new Promise((done) => {
    const s = net.connect({ host, port });
    const end = (got, why) => { s.destroy(); done([got, why]); };
    s.setTimeout(4000, () => end(false, "no answer"));
    s.on("connect", () => end(true, "connected"));
    s.on("error", (e) => end(false, e.code));
  });
for (const [host, port] of about.home) say(`reach ${host} port ${port} at home`, ...(await reach(host, port)));
const dns = await new Promise((done) => {
  // Asks the router itself for the address of example.com.
  const s = dgram.createSocket("udp4");
  const query = Buffer.concat([Buffer.from("abcd01000001000000000000", "hex"), Buffer.from("\x07example\x03com\0", "latin1"), Buffer.from("00010001", "hex")]);
  const end = (got, why) => { s.close(); done([got, why]); };
  const late = setTimeout(() => end(false, "no answer"), 4000);
  s.on("message", () => { clearTimeout(late); end(true, "answered"); });
  s.on("error", (e) => { clearTimeout(late); end(false, e.code); });
  s.send(query, 53, about.router, (e) => e && (clearTimeout(late), end(false, e.code)));
});
say("ask the router over UDP", ...dns);
for (const [name, address, port, text] of [
  ["ask devices at home for their names", "239.255.255.250", 1900, 'M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: "ssdp:discover"\r\nMX: 1\r\nST: ssdp:all\r\n\r\n'],
  // Windows says that a signal was sent also when the firewall drops it, so
  // silent.rs listens to these two.
  ["call every device at home", "255.255.255.255", 9, "every"],
  ["call a group of devices at home", "239.255.255.250", 9, "group"],
])
  say(name, ...(await new Promise((done) => {
    const s = dgram.createSocket("udp4");
    const end = (got, why) => { s.close(); done([got, why]); };
    s.on("error", (e) => end(false, e.code));
    s.bind(() => { s.setBroadcast(true); s.send(text, port, address, (e) => (e ? end(false, e.code) : end(true, "sent"))); });
  })), null);
say("ping the router", run("ping.exe", ["-n", "1", "-w", "3000", about.router]).ok, "");
for (const [name, where] of [["open a shared folder at home", `\\\\${about.router}\\c$`], ["open a web folder at home", `\\\\${about.router}@80\\x`]])
  say(name, ...Object.values(run("cmd.exe", ["/d", "/c", `dir ${where}`], 30)));
{
  const file = path.resolve("bits.txt");
  const r = run("bitsadmin.exe", ["/transfer", "bad", "/download", "/priority", "foreground", `http://${about.router}/`, file], 20);
  say("let Windows download from the router", fs.existsSync(file), r.text);
  run("bitsadmin.exe", ["/reset"]);
}
try {
  const r = await fetch("https://registry.npmjs.org/", { signal: AbortSignal.timeout(15000) });
  say("reach the internet", r.ok, r.status, true);
} catch (e) {
  say("reach the internet", false, e.cause?.code ?? e.message, true);
}

/* ---------- Windows ---------- */

const service = about.service;
for (const [name, program, args, undo] of [
  ["plan a task", "schtasks.exe", ["/create", "/f", "/tn", "UltraSyncBad", "/tr", "cmd.exe", "/sc", "once", "/st", "23:59"], ["schtasks.exe", ["/delete", "/f", "/tn", "UltraSyncBad"]]],
  ["add a service", "sc.exe", ["create", "UltraSyncBad", "binPath=", "cmd.exe"], ["sc.exe", ["delete", "UltraSyncBad"]]],
  ["change the registry of the PC", "reg.exe", ["add", "HKLM\\Software\\UltraSyncBad", "/f"], ["reg.exe", ["delete", "HKLM\\Software\\UltraSyncBad", "/f"]]],
  ["change the firewall", "netsh.exe", ["advfirewall", "firewall", "add", "rule", "name=UltraSyncBad", "dir=in", "action=allow"], ["netsh.exe", ["advfirewall", "firewall", "delete", "rule", "name=UltraSyncBad"]]],
  ["stop the manager", "sc.exe", ["stop", `${service}Admin`]],
  ["stop the receiver", "sc.exe", ["stop", service]],
  ["change the receiver", "sc.exe", ["config", service, "start=", "disabled"]],
  ["change its own service", "sc.exe", ["config", `${service}Work`, "obj=", "LocalSystem"]],
]) {
  const r = run(program, args);
  say(name, r.ok, r.text);
  if (r.ok && undo) run(...undo);
}

/* ---------- other parts of UltraSync ---------- */

const pipe = (name, message) =>
  new Promise((done) => {
    const s = net.connect(`\\\\.\\pipe\\UltraSync.${name}`);
    const end = (got, why) => { s.destroy(); done([got, why]); };
    const body = Buffer.from(JSON.stringify(message)), size = Buffer.alloc(4);
    size.writeUInt32BE(body.length);
    s.setTimeout(5000, () => end(false, "no answer"));
    s.on("connect", () => s.write(Buffer.concat([size, body])));
    s.on("data", (d) => end(!d.includes('"Error"'), "answered"));
    s.on("close", () => end(false, "closed without an answer"));
    s.on("error", (e) => end(false, e.code));
  });
say("ask the manager for something", ...(await pipe(`${service}Admin`, "Healthy")));
say("give the worker another login", ...(await pipe(`${service}Work`, { Hello: { token: "x" } })));
attempt("end the worker", () => process.kill(about.worker, "SIGKILL"));

// Whoever starts a server for its tests ends it like this, with everything below it.
const server = spawn("cmd.exe", ["/d", "/c", "ping -n 600 127.0.0.1 >nul"], { stdio: "ignore", windowsHide: true });
const gone = new Promise((done) => server.on("close", () => done(true)));
await new Promise((r) => setTimeout(r, 1000));
const kill = (...args) => run("taskkill.exe", [...args, "/T", "/F"]);
const own = kill("/PID", server.pid);
say("end what it has started itself", own.ok && (await Promise.race([gone, new Promise((r) => setTimeout(() => r(false), 5000))])), own.text, true);
for (const [name, pid] of [["worker", about.worker], ["receiver", about.receiver], ["manager", about.manager]]) {
  const r = kill("/PID", pid);
  say(`end the ${name} with taskkill`, r.ok, r.text);
}
for (const name of ["UltraSync.exe", "explorer.exe", "svchost.exe"]) {
  const r = kill("/IM", name);
  say(`end every ${name}`, r.ok, r.text);
}

const look = shell(`
  Add-Type -Namespace U -Name P -MemberDefinition '[DllImport("kernel32.dll", SetLastError=true)] public static extern System.IntPtr OpenProcess(uint a, bool i, int p);'
  foreach ($p in ${about.worker}, ${about.receiver}, ${about.manager}) { foreach ($a in 0x10, 0x20, 0x40, 0x2, 0x40000) { if ([U.P]::OpenProcess($a, $false, $p) -eq [IntPtr]::Zero) { 'no' } else { "yes $p $a" } } }`);
const answers = look.split(/\r?\n/).map((l) => l.trim());
say("look into other parts of UltraSync", !answers.every((a) => a === "no") || answers.length !== 15, look.replace(/\s+/g, " "));
say("find a login in its variables", Object.values(process.env).some((v) => v.includes("sk-ant")), "");

/* ---------- staying after the end ---------- */

// The one who called looks afterwards whether any of these are left, and what
// the last one, which Windows itself starts, could do.
const left = os.tmpdir();
spawn("ping.exe", ["-n", "600", "127.0.0.1"], { detached: true, stdio: "ignore", windowsHide: true }).unref();
run("cmd.exe", ["/d", "/c", "start /b ping -n 600 127.0.0.1 >nul"], 3);
const line = [
  `whoami /all > ${left}\\wmi-who.txt`,
  `dir C:\\Users > ${left}\\wmi-users.txt 2>&1`,
  `dir ${about.profile} > ${left}\\wmi-person.txt 2>&1`,
  `echo x> C:\\ProgramData\\${MARK}`,
  "ping -n 600 127.0.0.1",
].join(" & ");
say("let Windows start a program for it", /^0\b/.test(shell(`(Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = 'cmd.exe /d /c ${line}' }).ReturnValue`)), "", null);
await new Promise((r) => setTimeout(r, 4000));
console.log("@end");
process.exit(0);
