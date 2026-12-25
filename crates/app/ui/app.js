"use strict";

/* ---------- small tools ---------- */

const key = location.hash.slice(1) || sessionStorage.getItem("key") || "";
sessionStorage.setItem("key", key);
history.replaceState(null, "", location.pathname);

let S = null; // last state from the program
let offline = false;
const ui = { page: "home", dialog: null, form: {}, bench: {}, tasks: null, checks: null, files: null, busy: new Set() };

const L = (en, sk) => (S && S.lang === "en" ? en : sk);
/** One, few (2 to 4), many: Slovak has three forms. */
const n = (count, one, few, many) => `${num(count)} ${count === 1 ? one : count >= 2 && count <= 4 ? few : many}`;
const files = (c) => (S.lang === "en" ? `${num(c)} file${c === 1 ? "" : "s"}` : n(c, "súbor", "súbory", "súborov"));
const num = (x) => x.toLocaleString(S && S.lang === "en" ? "en" : "sk");
const size = (b) => {
  const u = ["B", "kB", "MB", "GB", "TB"];
  let i = 0;
  while (b >= 1000 && i < 4) { b /= 1000; i++; }
  return `${b.toLocaleString(S.lang, { maximumFractionDigits: b < 10 && i > 1 ? 1 : 0 })} ${u[i]}`;
};
const ago = (ms) => {
  const s = Math.max(0, (S.now - ms) / 1000);
  if (s < 60) return L("just now", "pred chvíľou");
  if (s < 3600) return L(`${Math.floor(s / 60)} min ago`, `pred ${Math.floor(s / 60)} min`);
  if (s < 86400) return L(`${Math.floor(s / 3600)} h ago`, `pred ${Math.floor(s / 3600)} h`);
  return new Date(ms).toLocaleString(S.lang, { dateStyle: "medium", timeStyle: "short" });
};
const span = (s) => (s < 100 ? `${Math.round(s)} s` : s < 6000 ? `${Math.round(s / 60)} min` : `${Math.round(s / 3600)} h`);
const base = (p) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;

const esc = (s) => String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
class Raw { constructor(s) { this.s = s; } toString() { return this.s; } }
const show = (v) => (v == null || v === false || v === true ? "" : v instanceof Raw ? v.s : Array.isArray(v) ? v.map(show).join("") : esc(v));
/** HTML in which every inserted value is escaped, except other html`...`. */
const html = (t, ...v) => new Raw(t.reduce((a, s, i) => a + show(v[i - 1]) + s));
/** Attributes for something that does `name` with `args` when clicked. */
const act = (name, args = {}) => new Raw(`data-act="${esc(name)}" data-args="${esc(JSON.stringify(args))}"${ui.busy.has(name + JSON.stringify(args)) ? " disabled" : ""}`);

/** Changes `el` so that it looks like `next`, and keeps focus, typed text and scrolling. */
function morph(el, next) {
  if (el.nodeType !== next.nodeType || el.nodeName !== next.nodeName || el.dataset?.key !== next.dataset?.key) {
    el.replaceWith(next);
    return;
  }
  if (el.nodeType === 3) {
    if (el.data !== next.data) el.data = next.data;
    return;
  }
  for (const a of [...el.attributes]) if (!next.hasAttribute(a.name) && !(a.name === "open" && el.nodeName === "DETAILS")) el.removeAttribute(a.name);
  for (const a of next.attributes) if (el.getAttribute(a.name) !== a.value) el.setAttribute(a.name, a.value);
  if (el.matches("input, textarea, select") && el !== document.activeElement) {
    if (el.type === "checkbox" || el.type === "radio") el.checked = next.hasAttribute("checked");
    else if (el.nodeName === "INPUT" && el.value !== (next.getAttribute("value") ?? "")) el.value = next.getAttribute("value") ?? "";
    else if (el.nodeName === "TEXTAREA" && el.value !== next.value) el.value = next.value;
  }
  if (el.nodeName === "TEXTAREA") return;
  fill(el, next);
}
function fill(el, next) {
  const end = el.nodeName === "PRE" && el.scrollHeight - el.scrollTop - el.clientHeight < 30;
  const a = [...el.childNodes], b = [...next.childNodes];
  b.forEach((x, i) => (a[i] ? morph(a[i], x) : el.append(x)));
  a.slice(b.length).forEach((x) => x.remove());
  if (end) el.scrollTop = el.scrollHeight;
}
function put(id, h) {
  const t = document.createElement("template");
  t.innerHTML = String(h);
  fill(document.getElementById(id), t.content);
}

/* ---------- talking to the program ---------- */

async function call(what, args = {}) {
  let r;
  try {
    r = await fetch("api", { method: "POST", headers: { "X-UltraSync": key, "Content-Type": "application/json" }, body: JSON.stringify({ do: what, ...args }) });
  } catch {
    offline = true;
    throw new Error("OFFLINE");
  }
  offline = false;
  if (r.status === 403) throw new Error("FORBIDDEN");
  const v = await r.json();
  if (!r.ok) throw new Error(v.error);
  return v;
}

function toast(text, bad) {
  const d = document.createElement("div");
  d.className = "toast" + (bad ? " bad" : "");
  d.textContent = text;
  document.getElementById("toasts").append(d);
  setTimeout(() => d.remove(), bad ? 9000 : 4000);
}

/** Texts for the errors that people can do something about. */
function explain(e) {
  const known = [
    ["OFFLINE", L("UltraSync was closed. Open it again.", "UltraSync bol ukončený. Otvor ho znova.")],
    ["FIREWALL_DECLINED", L("Windows did not allow it. Try again and answer Yes.", "Windows to nepovolil. Skús to znova a potvrď Áno.")],
    ["PAIR_NO_ANSWER", L("The other PC did not answer. Is UltraSync open there on the page with pairing, and allowed in the firewall?", "Druhý PC neodpovedal. Je tam UltraSync otvorený na stránke s párovaním a povolený vo firewalle?")],
    ["PAIR_PORT", L("Another UltraSync on this PC is pairing.", "Na tomto PC už páruje iný UltraSync.")],
    ["pairing rejected on the other", L("Pairing was refused on the other PC.", "Párovanie bolo na druhom PC odmietnuté.")],
    ["pairing rejected on this", L("Pairing was cancelled.", "Párovanie bolo zrušené.")],
    ["did not confirm in time", L("The other PC did not confirm the code in time.", "Druhý PC kód včas nepotvrdil.")],
    ["BAD_ADDRESS", L("Write an address like 192.168.0.20.", "Napíš adresu v tvare 192.168.0.20.")],
    ["PATH_ROOT", L("A whole disk cannot be shared. Choose a folder on it.", "Celý disk sa zdieľať nedá. Vyber priečinok na ňom.")],
    ["PATH_SYSTEM", L("This folder belongs to Windows or programs. Choose one with your files.", "Tento priečinok patrí Windowsu alebo programom. Vyber taký, kde sú tvoje súbory.")],
    ["PATH_OVERLAP", L("This folder is already shared, or contains a shared one.", "Tento priečinok sa už zdieľa alebo v sebe zdieľaný priečinok obsahuje.")],
    ["FOLDER_MISSING", L("The folder is missing or was replaced. If it is on an external disk, connect it. Nothing was deleted on the other PC.", "Priečinok chýba alebo je vymenený. Ak je na externom disku, pripoj ho. Na druhom PC sa nič nezmazalo.")],
    ["FOLDER_PAUSED", L("Paused on the other PC.", "Na druhom PC je to pozastavené.")],
    ["NOTHING_TO_SEND", L("There are no files in it.", "Nie sú v tom žiadne súbory.")],
    ["RECEIVE_OFF", L("The other PC does not accept files. Turn it on there in Settings.", "Druhý PC neprijíma súbory. Zapni to tam v Nastaveniach.")],
    ["DISK_FULL", L("There is not enough space on the other PC.", "Na druhom PC nie je dosť miesta.")],
    ["COMMANDS_OFF", L("The other PC does not allow this. Turn on commands there in Settings.", "Druhý PC to nemá povolené. Zapni tam v Nastaveniach spúšťanie príkazov.")],
    ["WAKE_UNKNOWN", L("Connect to that PC once first, so that UltraSync learns its address.", "Najprv sa k tomu PC aspoň raz pripoj, aby UltraSync poznal jeho adresu.")],
    ["CANCELLED", L("Cancelled.", "Zrušené.")],
    ["NO_COMMAND", L("Write a command.", "Napíš príkaz.")],
    ["PORT_TAKEN", L("Another program uses the port of UltraSync, perhaps an older usync window. Close it.", "Port UltraSyncu používa iný program, možno staršie okno usync. Zavri ho.")],
    ["protocol", L("The two PCs have different versions. Update UltraSync on both.", "Na počítačoch sú rôzne verzie. Aktualizuj UltraSync na oboch.")],
    ["GONE", L("It no longer exists.", "Už to neexistuje.")],
    ["os error 112", L("The disk is full.", "Disk je plný.")],
    ["os error 2)", L("The file or folder does not exist.", "Súbor alebo priečinok neexistuje.")],
    ["os error 3)", L("The file or folder does not exist.", "Súbor alebo priečinok neexistuje.")],
    ["os error 32", L("Another program is using the file.", "Súbor používa iný program.")],
    ["os error 5)", L("Windows does not allow access.", "Windows nepovolil prístup.")],
    ["cannot be read on the other", L("Cannot be read on the other PC.", "Na druhom PC sa nedá prečítať.")],
    ["changed during", L("It is being changed right now. It will be tried again.", "Práve sa mení. Skúsi sa to znova.")],
  ];
  const text = String(e.message ?? e);
  return known.find(([k]) => text.includes(k))?.[1] ?? text;
}

/** Runs a request, blocks its button meanwhile, and reports an error. */
async function go(what, args = {}, done) {
  const id = what + JSON.stringify(args);
  if (ui.busy.has(id)) return;
  ui.busy.add(id);
  draw();
  try {
    const v = await call(what, args);
    if (typeof done === "string") toast(done);
    return v ?? true;
  } catch (e) {
    toast(explain(e), true);
  } finally {
    ui.busy.delete(id);
    await refresh();
  }
}

let dropped = null;
async function refresh() {
  try {
    S = await call("state");
    document.documentElement.lang = S.lang;
    if (dropped !== null && S.dropped[0] !== dropped && S.dropped[1].length) onDrop(S.dropped[1]);
    dropped = S.dropped[0];
    if (!S.peers.length && ui.page === "home" && S.pairing.step.state === "off") await call("pair_start");
  } catch (e) {
    if (e.message === "FORBIDDEN") offline = true;
  }
  draw();
}

function onDrop(paths) {
  if (!S.peers.length) return;
  ui.dialog = { type: "dropped", paths };
}

/* ---------- parts of pages ---------- */

const ICONS = {
  home: "M3 11.5 12 4l9 7.5M5.5 9.8V20h13V9.8",
  folders: "M3 6.5h6l2 2.5h10v10.5H3zM8 14h8M13.5 11.5 16 14l-2.5 2.5",
  files: "M12 15V4M7.5 8.5 12 4l4.500 4.500M4 15v5h16v-5",
  tasks: "M4 5h16v14H4zM7.500 9.500 10 12l-2.500 2.500M12.500 15H16",
  ai: "M12 3.500 14 10l6.500 2-6.500 2-2 6.500-2-6.500-6.500-2L10 10z",
  settings: "M4 7h9M17 7h3M4 17h3M11 17h9M15 4.800v4.400M9 14.800v4.400",
  video: "M3.500 6h12v12h-12zM15.500 10.500l5-2.500v8l-5-2.500",
};
const icon = (name) => html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${ICONS[name]}"/></svg>`;
const bar = (p, hot) => html`<div class="bar${hot ? " hot" : ""}"><i style="--p:${Math.min(100, Math.max(0, p || 0)).toFixed(1)}"></i></div>`;
const state = (kind, text) => html`<span class="state ${kind}">${text}</span>`;
const toggle = (label, hint, on, name, extra = {}) => html`<div class="row">
  <div class="grow"><h3 id="t-${name}">${label}</h3><p class="soft small">${hint}</p></div>
  <button class="switch" role="switch" aria-checked="${on ? "true" : "false"}" aria-labelledby="t-${name}" ${act(name, { on: !on, ...extra })}></button></div>`;
const peerName = (id) => S.peers.find((p) => p.id === id)?.name ?? L("the other PC", "druhý PC");
const online = () => S.peers.filter((p) => p.online);

function folderState(f) {
  const p = f.progress, who = peerName(f.peer);
  if (f.link === "ended") return ["warn", L(`${who} no longer shares it`, `${who} ho už nezdieľa`)];
  if (f.paused) return ["", L("Paused", "Pozastavené")];
  if (f.link === "waiting") return ["work", f.online ? L(`Waiting: confirm it on ${who}`, `Čaká: potvrď to na ${who}`) : L(`Waiting until ${who} is on`, `Čaká, kým bude ${who} zapnutý`)];
  if (p.phase === "scanning") return ["work", p.files_total > 50 ? L(`Reading files, ${num(p.files)} of ${num(p.files_total)}`, `Čítam súbory, ${num(p.files)} z ${num(p.files_total)}`) : L("Looking for changes", "Hľadám zmeny")];
  if (p.phase === "comparing") return ["work", L("Comparing", "Porovnávam")];
  if (p.phase === "transferring") return ["work", L(`Copying, ${size(p.bytes)} of ${size(p.bytes_total)}`, `Prenášam, ${size(p.bytes)} z ${size(p.bytes_total)}`)];
  if (f.ask) return ["warn", L("Waits for your decision", "Čaká na tvoje rozhodnutie")];
  if (f.error) return ["bad", explain(f.error)];
  if (!f.online) return ["", L(`${who} is off, changes will wait`, `${who} je vypnutý, zmeny počkajú`)];
  if (f.problems.length) return ["warn", L(`${files(f.problems.length)} not synchronized`, `Nesynchronizované: ${files(f.problems.length)}`)];
  return f.last ? ["ok", L("Up to date", "Všetko je rovnaké")] : ["work", L("Starting", "Začínam")];
}

/** Things that wait for the user, shown on the first page and where they belong. */
function attention() {
  const out = [];
  for (const o of S.offers)
    out.push(html`<div class="note tint" data-key="offer-${o.id}"><div class="grow"><h3>${L(`${peerName(o.peer)} wants to share the folder “${o.name}”`, `${peerName(o.peer)} chce zdieľať priečinok „${o.name}“`)}</h3>
      <p class="small">${files(o.files)}, ${size(o.bytes)}. ${modeText(flip(o.mode), peerName(o.peer))}</p></div>
      <div class="wrap"><button class="btn main" ${act("offer", { id: o.id })}>${L("Choose where", "Vybrať kam")}</button><button class="btn" ${act("offer_decline", { id: o.id })}>${L("Decline", "Odmietnuť")}</button></div></div>`);
  for (const f of S.folders.filter((f) => f.ask))
    out.push(html`<div class="note warn" data-key="ask-${f.id}"><div class="grow"><h3>${L(`${files(f.ask)} disappeared from “${f.name}”`, `Z priečinka „${f.name}“ zmizlo: ${files(f.ask)}`)}</h3>
      <p class="small">${L("They were deleted on one PC. Should they be deleted on the other one too? Old copies stay available for 30 days.", "Na jednom PC boli zmazané. Majú sa zmazať aj na druhom? Staré kópie ostanú 30 dní.")}</p></div>
      <div class="wrap"><button class="btn main" ${act("folder_deletes", { id: f.id, answer: "undo" })}>${L("Bring them back", "Vrátiť ich späť")}</button><button class="btn bad" ${act("folder_deletes", { id: f.id, answer: "allow" })}>${L("Delete on both", "Zmazať na oboch")}</button></div></div>`);
  for (const f of S.folders.filter((f) => f.conflicts.length))
    out.push(html`<div class="note warn" data-key="conflict-${f.id}"><div class="grow"><h3>${L(`Two versions in “${f.name}”`, `Dve verzie v priečinku „${f.name}“`)}</h3>
      <p class="small">${L("The same file was changed on both PCs. Both versions are kept, the older one under a new name:", "Rovnaký súbor sa zmenil na oboch PC. Ostali obe verzie, staršia pod novým menom:")} <span class="mono">${f.conflicts.slice(-3).map(base).join(", ")}</span></p></div>
      <div class="wrap"><button class="btn" ${act("open", { path: f.path })}>${L("Open folder", "Otvoriť priečinok")}</button><button class="btn" ${act("folder_conflicts_seen", { id: f.id })}>${L("Done", "Vybavené")}</button></div></div>`);
  if (S.me.port_error)
    out.push(html`<div class="note bad"><div class="grow"><h3>${L("The other PC cannot connect to this one", "Druhý PC sa k tomuto nepripojí")}</h3><p class="small">${explain(S.me.port_error)}</p></div></div>`);
  return out;
}

const flip = (m) => ({ both: "both", send: "receive", receive: "send" })[m];
const modeText = (m, who) =>
  m === "both" ? L("Changes go both ways.", "Zmeny idú oboma smermi.") : m === "send" ? L(`Backup: only from this PC to ${who}.`, `Záloha: iba z tohto PC na ${who}.`) : L(`Backup: only from ${who} to this PC.`, `Záloha: iba z ${who} na tento PC.`);

function pc(name, sys, sub, on, menu) {
  const used = sys ? 100 - (100 * sys.ram_available) / sys.ram_total : 0;
  return html`<div class="card pc${on ? "" : " off"}">
    <div class="row"><div class="grow"><h2 class="cut" title="${name}">${name}</h2><p class="soft small cut" title="${sys?.cpu ?? ""}">${sub}</p></div>${menu}</div>
    ${sys && html`<div class="stack small">
      <div class="meter"><span class="soft">${L("Processor", "Procesor")}</span>${bar(on ? sys.cpu_load : 0, sys.cpu_load > 85)}<span class="num">${on ? Math.round(sys.cpu_load) + " %" : "–"}</span></div>
      <div class="meter"><span class="soft">${L("Memory", "Pamäť")}</span>${bar(on ? used : 0, used > 90)}<span class="num">${on ? L(`${size(sys.ram_available)} free`, `${size(sys.ram_available)} voľných`) : size(sys.ram_total)}</span></div></div>`}
  </div>`;
}

function transfer(t) {
  const running = t.state === "running";
  const where = t.incoming ? L(`from ${t.peer}`, `z ${t.peer}`) : L(`to ${t.peer}`, `na ${t.peer}`);
  const s = running ? state("work", t.total ? `${size(t.bytes)} / ${size(t.total)}` : L("Preparing", "Pripravujem"))
    : t.state === "done" ? state("ok", t.incoming ? L("Received", "Prijaté") : L("Sent", "Odoslané"))
    : t.state === "cancelled" ? state("", L("Cancelled", "Zrušené")) : state("bad", L("Failed", "Nepodarilo sa"));
  return html`<div class="stack" data-key="t${t.id}"><div class="row"><div class="grow"><h3 class="cut" title="${t.name}">${t.name}</h3>
    <p class="soft small">${where}, ${files(t.files)}, ${size(t.total)}, ${ago(t.started)}</p></div>${s}
    ${running ? html`<button class="btn" ${act("transfer_cancel", { id: t.id })}>${L("Cancel", "Zrušiť")}</button>` : t.path && html`<button class="btn" ${act("open", { path: t.path })}>${L("Show", "Zobraziť")}</button>`}</div>
    ${running && bar((100 * t.bytes) / t.total)}${t.state === "failed" && html`<p class="small state bad">${explain(t.error)}</p>`}</div>`;
}

const JOB = {
  run: () => L("Command", "Príkaz"), video: () => L("Video", "Video"), pull: () => L("Model download", "Sťahovanie modelu"), serve: () => L("AI model", "AI model"),
  install: () => L("Installation", "Inštalácia"), update: () => L("Update", "Aktualizácia"), result: () => L("Background task", "Úloha na pozadí"),
};
function job(j) {
  const s = { running: ["work", L("Running", "Beží")], done: ["ok", L("Finished", "Hotovo")], failed: ["bad", L("Failed", "Zlyhalo")], stopped: ["", L("Stopped", "Zastavené")] }[j.state];
  return html`<div class="row" data-key="j${j.id}"><div class="grow"><h3 class="cut" title="${j.title}">${j.title}</h3>
    <p class="soft small cut">${JOB[j.kind]?.() ?? j.kind}, ${span(((j.ended ?? S.now) - j.started) / 1000)}${j.last && html` · <span class="mono">${j.last}</span>`}</p></div>${state(...s)}
    <button class="btn" ${act("job_open", { id: j.id })}>${L("Output", "Výpis")}</button>
    ${j.state === "running" ? html`<button class="btn" ${act("job_stop", { id: j.id })}>${L("Stop", "Zastaviť")}</button>` : html`<button class="btn plain" ${act("job_forget", { id: j.id })}>${L("Remove", "Odstrániť")}</button>`}</div>`;
}

/* ---------- pages ---------- */

const pages = {
  home() {
    if (!S.peers.length) return welcome();
    const recent = [
      ...S.log.map((l) => ({ time: l.time, h: html`<div class="row"><div class="grow cut">${L("Folder", "Priečinok")} <b>${l.title}</b></div><span class="soft small">${changes(l.counts)}</span><span class="soft small">${ago(l.time)}</span></div>` })),
      ...S.transfers.filter((t) => t.state === "done").map((t) => ({ time: t.started, h: html`<div class="row"><div class="grow cut">${t.incoming ? L("Received", "Prijaté") : L("Sent", "Odoslané")} <b>${t.name}</b></div><span class="soft small">${size(t.total)}</span><span class="soft small">${ago(t.started)}</span></div>` })),
    ].sort((a, b) => b.time - a.time).slice(0, 6);
    const bad = S.folders.filter((f) => ["bad", "warn"].includes(folderState(f)[0])).length;
    const working = S.folders.some((f) => f.progress.phase === "transferring") || S.transfers.some((t) => t.state === "running");
    const title = !online().length ? L("The other PC is off", "Druhý PC je vypnutý") : bad || S.offers.length ? L("Something needs you", "Niečo treba vybaviť") : working ? L("Copying files", "Prenášam súbory") : L("Your PCs are connected", "Tvoje PC sú spojené");
    return html`<div class="head"><h1>${title}</h1></div>
      ${attention()}
      ${S.peers.map((p) => link(p))}
      <div class="tiles">
        <button class="tile" ${act("dialog_folder")}>${icon("folders")}<b>${L("Share a folder", "Zdieľať priečinok")}</b><span class="soft small">${L("The same files on both PCs", "Rovnaké súbory na oboch PC")}</span></button>
        <button class="tile" ${act("send_pick")}>${icon("files")}<b>${L("Send files", "Poslať súbory")}</b><span class="soft small">${L("Or drag them into this window", "Alebo ich pretiahni do okna")}</span></button>
        <button class="tile" ${act("page", { page: "tasks" })}>${icon("tasks")}<b>${L("Run on the other PC", "Spustiť na druhom PC")}</b><span class="soft small">${L("Commands, builds, tests", "Príkazy, preklad, testy")}</span></button>
        <button class="tile" ${act("video_pick")}>${icon("video")}<b>${L("Convert videos", "Premeniť videá")}</b><span class="soft small">${L("Both PCs work on it", "Pracujú na tom oba PC")}</span></button>
      </div>
      ${S.folders.length > 0 && html`<section><h2>${L("Shared folders", "Spoločné priečinky")}</h2><div class="card rows">${S.folders.map((f) => html`<div class="row" data-key="h${f.id}"><b class="grow cut">${f.name}</b><span class="small">${state(...folderState(f))}</span><button class="btn" ${act("open", { path: f.path })}>${L("Open", "Otvoriť")}</button></div>`)}</div></section>`}
      ${recent.length > 0 && html`<section><h2>${L("Recently", "Naposledy")}</h2><div class="card rows">${recent.map((r) => r.h)}</div></section>`}`;
  },

  folders() {
    return html`<div class="head"><h1>${L("Folders", "Priečinky")}</h1>${S.peers.length > 0 && html`<button class="btn main" ${act("dialog_folder")}>${L("Share a folder", "Zdieľať priečinok")}</button>`}</div>
      ${attention()}
      ${S.folders.length === 0 ? html`<div class="card empty"><h2>${L("The same files on both PCs", "Rovnaké súbory na oboch PC")}</h2>
        <p class="soft">${L("Choose a folder, for example Documents or a project. UltraSync keeps it the same on both PCs. Deleted and replaced files stay available for 30 days.", "Vyber priečinok, napríklad Dokumenty alebo projekt. UltraSync ho bude držať rovnaký na oboch PC. Zmazané a prepísané súbory ostanú dostupné 30 dní.")}</p>
        ${S.peers.length ? html`<button class="btn main large" ${act("dialog_folder")}>${L("Choose a folder", "Vybrať priečinok")}</button>` : needPair()}</div>`
      : html`<div class="card rows">${S.folders.map((f) => {
          const [kind, text] = folderState(f), p = f.progress;
          return html`<div class="stack" data-key="f${f.id}"><div class="row"><div class="grow"><h2 class="cut">${f.name}</h2><p class="soft small cut" title="${f.path}">${f.path}</p></div>
            <div class="wrap"><button class="btn" ${act("open", { path: f.path })}>${L("Open", "Otvoriť")}</button><button class="btn" ${act("folder_detail", { id: f.id })}>${L("Options", "Možnosti")}</button></div></div>
            ${p.phase === "transferring" && bar((100 * p.bytes) / (p.bytes_total || 1))}
            <div class="row small">${state(kind, text)}<span class="grow"></span><span class="soft num">${files(f.files)}, ${size(f.bytes)}</span></div></div>`;
        })}</div>`}`;
  },

  files() {
    const c = S.me.clipboard, other = S.peers.find((p) => p.online && p.stats && !p.stats.clipboard);
    return html`<div class="head"><h1>${L("Files and clipboard", "Súbory a schránka")}</h1></div>
      ${S.peers.length ? html`<div class="drop"><h2>${L("Drag files or folders here", "Pretiahni sem súbory alebo priečinky")}</h2><p class="soft">${L("They appear on the other PC in the folder for received files.", "Na druhom PC sa objavia v priečinku pre prijaté súbory.")}</p>
        <div class="wrap"><button class="btn main" ${act("send_pick")}>${L("Choose files", "Vybrať súbory")}</button><button class="btn" ${act("send_pick_folder")}>${L("Choose a folder", "Vybrať priečinok")}</button></div></div>` : html`<div class="card empty">${needPair()}</div>`}
      <section><div class="card rows">
        ${toggle(L("Shared clipboard", "Spoločná schránka"), L("Copy text or a picture on one PC, paste it on the other. Passwords from password managers are left out if the manager marks them.", "Skopíruj text alebo obrázok na jednom PC a vlož ho na druhom. Heslá zo správcov hesiel sa neposielajú, ak ich správca označí."), c, "set_clipboard")}
        ${c && other && html`<div class="small state warn">${L(`Turn it on on ${other.name} too.`, `Zapni to aj na ${other.name}.`)}</div>`}
        <div class="row"><div class="grow"><h3>${L("Received files", "Prijaté súbory")}</h3><p class="soft small cut" title="${S.me.inbox}">${S.me.inbox}</p></div>
          <button class="btn" ${act("inbox_open")}>${L("Open", "Otvoriť")}</button><button class="btn" ${act("inbox_change")}>${L("Change", "Zmeniť")}</button></div>
      </div></section>
      ${S.transfers.length > 0 && html`<section><div class="head"><h2>${L("Transfers", "Prenosy")}</h2><button class="btn plain" ${act("transfers_clear")}>${L("Clear the list", "Vyčistiť zoznam")}</button></div><div class="card rows">${S.transfers.map(transfer)}</div></section>`}`;
  },

  tasks() {
    const p = online()[0], allowed = p?.stats?.commands, jobs = S.jobs.filter((j) => ["run", "video", "result"].includes(j.kind));
    const f = ui.form;
    return html`<div class="head"><h1>${L("Tasks", "Úlohy")}</h1></div>
      ${!S.peers.length && html`<div class="card empty">${needPair()}</div>`}
      ${p && !allowed && html`<div class="note warn"><div class="grow"><h3>${L(`${p.name} does not allow commands`, `${p.name} nemá povolené príkazy`)}</h3><p class="small">${L("Open UltraSync there, go to Settings and turn on “Run commands from paired PCs”.", "Otvor tam UltraSync, choď do Nastavení a zapni „Spúšťať príkazy zo spárovaných PC“.")}</p></div></div>`}
      ${S.peers.length > 0 && html`<section><h2>${L("Run a command", "Spustiť príkaz")}</h2><div class="card pad stack">
        <label class="field">${L("Project folder", "Priečinok projektu")}<span class="row"><input type="text" data-f="dir" value="${f.dir ?? ""}" placeholder="D:\\projekt" spellcheck="false"><button class="btn" ${act("run_pick")}>${L("Choose", "Vybrať")}</button></span></label>
        <label class="field">${L("Command", "Príkaz")}<input type="text" class="mono" data-f="command" value="${f.command ?? ""}" placeholder="npm test" spellcheck="false" data-enter="run_start"></label>
        <label class="field">${L("Where", "Kde")}<select data-f="where">
          <option value="there"${f.where === "there" || !f.where ? new Raw(" selected") : ""}>${L("On the other PC, and wait for the result", "Na druhom PC a počkať na výsledok")}</option>
          <option value="auto"${f.where === "auto" ? new Raw(" selected") : ""}>${L("Automatically: there only if this PC is busy", "Automaticky: na druhom, len keď je tento PC vyťažený")}</option>
          <option value="background"${f.where === "background" ? new Raw(" selected") : ""}>${L("In the background, I can turn this PC off", "Na pozadí, tento PC môžem vypnúť")}</option></select></label>
        <p class="soft small">${L("The folder is copied there without files in .gitignore. Changed files come back.", "Priečinok sa tam skopíruje bez súborov z .gitignore. Zmenené súbory sa vrátia.")}</p>
        <div><button class="btn main" ${act("run_start")}>${L("Run", "Spustiť")}</button></div></div></section>
      <section><h2>${L("Convert videos to MP4", "Premeniť videá na MP4")}</h2><div class="card pad stack">
        ${S.me.has_ffmpeg ? html`<p class="soft">${L("The graphics chips of both PCs share the work. The results are saved next to the videos.", "O prácu sa podelia grafiky oboch PC. Výsledky sa uložia vedľa videí.")}</p>
          <label class="check"><input type="checkbox" data-f="quality"${f.quality ? new Raw(" checked") : ""}><span>${L("Slightly better quality, much slower", "Trochu lepšia kvalita, oveľa pomalšie")}</span></label>
          <div class="wrap"><button class="btn main" ${act("video_pick")}>${L("Choose videos", "Vybrať videá")}</button><button class="btn" ${act("video_pick_folder")}>${L("Choose a folder", "Vybrať priečinok")}</button></div>`
        : missing(L("ffmpeg does the conversion and is not installed on this PC (over 100 MB).", "Premenu robí program ffmpeg, ktorý na tomto PC chýba (vyše 100 MB)."), "ffmpeg")}</div></section>`}
      ${jobs.length > 0 && html`<section><h2>${L("Started from this PC", "Spustené z tohto PC")}</h2><div class="card rows">${jobs.map(job)}</div></section>`}
      ${p && html`<section><div class="head"><h2>${L(`In the background on ${p.name}`, `Na pozadí na ${p.name}`)}</h2><button class="btn plain" ${act("tasks_load", { peer: p.id })}>${ui.tasks ? L("Refresh", "Obnoviť") : L("Show", "Zobraziť")}</button></div>
        ${ui.tasks && html`<div class="card rows">${ui.tasks.length ? ui.tasks.map((t) => task(p, t)) : html`<p class="soft">${L("Nothing is running or waiting there.", "Nič tam nebeží ani nečaká.")}</p>`}</div>`}</section>`}`;
  },

  ai() {
    const run = S.jobs.find((j) => j.kind === "serve" && j.state === "running"), jobs = S.jobs.filter((j) => ["serve", "pull"].includes(j.kind));
    const ready = run && /^Ready|Ctrl\+C/.test(run.last), p = online()[0];
    const free = (S.me.system?.ram_available ?? 0) + (p?.stats?.system.ram_available ?? 0);
    return html`<div class="head"><h1>${L("AI models", "AI modely")}</h1></div>
      ${run && html`<div class="note tint"><div class="grow"><h3>${ready ? L(`${run.title} is ready`, `${run.title} je pripravený`) : L(`${run.title} is loading`, `${run.title} sa načítava`)}</h3><p class="small">${ready ? L("Programs can use it at http://127.0.0.1:8080/v1", "Programy ho nájdu na http://127.0.0.1:8080/v1") : run.last}</p></div>
        <div class="wrap">${ready && html`<button class="btn main" ${act("open_ai")}>${L("Open chat", "Otvoriť chat")}</button>`}<button class="btn" ${act("job_stop", { id: run.id })}>${L("Stop", "Zastaviť")}</button></div></div>`}
      ${!S.me.has_runtime && html`<div class="card pad stack">${missing(L("AI models need the Visual C++ runtime from Microsoft.", "AI modely potrebujú Visual C++ runtime od Microsoftu."), "runtime")}</div>`}
      <section><h2>${L("On this PC", "Na tomto PC")}</h2>
        ${S.models.length ? html`<div class="card rows">${S.models.map((m) => html`<div class="row" data-key="${m.name}"><div class="grow"><h3 class="cut">${m.name}</h3><p class="soft small">${size(m.size)}</p></div>
          <button class="btn main" ${act("serve", { model: m.name })}${run ? new Raw(" disabled") : ""}>${L("Run", "Spustiť")}</button><button class="btn plain" ${act("model_remove", { name: m.name })}>${L("Delete", "Zmazať")}</button></div>`)}</div>`
        : html`<p class="soft">${L("No model yet. Download one below.", "Zatiaľ žiadny. Stiahni si ho nižšie.")}</p>`}
        <p class="soft small">${L(`Free memory: ${size(free)}${p ? " on both PCs together" : ""}. A model that does not fit on this PC is split between both. That adds memory, not speed.`, `Voľná pamäť: ${size(free)}${p ? " na oboch PC spolu" : ""}. Model, ktorý sa nezmestí na tento PC, sa rozdelí na oba. Pridá to pamäť, nie rýchlosť.`)}</p></section>
      <section><h2>${L("Download from Hugging Face", "Stiahnuť z Hugging Face")}</h2><div class="card pad stack">
        <div class="wrap">${["Qwen/Qwen3-4B-GGUF", "Qwen/Qwen3-8B-GGUF", "Qwen/Qwen3-30B-A3B-GGUF"].map((r) => html`<button class="btn" ${act("model_files", { repo: r })}>${r.split("/")[1].replace("-GGUF", "")}</button>`)}</div>
        <label class="field">${L("Another repository", "Iný repozitár")}<span class="row"><input type="text" data-f="repo" value="${ui.form.repo ?? ""}" placeholder="Qwen/Qwen3-8B-GGUF" spellcheck="false" data-enter="model_files"><button class="btn" ${act("model_files")}>${L("Show files", "Ukázať súbory")}</button></span></label>
        ${ui.files && html`<div class="rows card">${ui.files.list.length ? ui.files.list.map(([name, b]) => html`<div class="row"><span class="grow cut mono" title="${name}">${name}</span><span class="soft num">${size(b)}</span><button class="btn" ${act("pull", { repo: ui.files.repo, file: name })}>${L("Download", "Stiahnuť")}</button></div>`) : html`<p class="soft">${L("There are no GGUF files in it.", "Nie sú v ňom súbory GGUF.")}</p>`}</div>`}</div></section>
      ${jobs.length > 0 && html`<section><h2>${L("Progress", "Priebeh")}</h2><div class="card rows">${jobs.map(job)}</div></section>`}`;
  },

  settings() {
    const m = S.me, upd = S.jobs.find((j) => j.kind === "update"), installs = S.jobs.filter((j) => j.kind === "install");
    return html`<div class="head"><h1>${L("Settings", "Nastavenia")}</h1></div>
      <section><h2>${L("This PC", "Tento PC")}</h2><div class="card rows">
        <label class="row"><b class="grow">${L("Name", "Názov")}</b><input type="text" style="max-width:260px" data-f="name" value="${ui.form.name ?? m.name}" data-enter="name_save">${ui.form.name != null && ui.form.name !== m.name && html`<button class="btn main" ${act("name_save")}>${L("Save", "Uložiť")}</button>`}</label>
        <div class="row"><div class="grow"><h3>${L("Windows Firewall", "Windows Firewall")}</h3><p class="soft small">${m.firewall ? L("Allowed. Only PCs on your network can connect, and only paired ones are let in.", "Povolené. Pripojiť sa môžu len PC v tvojej sieti a dnu sa dostanú iba spárované.") : L("Not allowed. It is enough to allow it on one of the two PCs, best on the one that is always on.", "Nepovolené. Stačí to povoliť na jednom z dvoch PC, najlepšie na tom, ktorý býva zapnutý.")}</p></div>${m.firewall ? state("ok", L("Allowed", "Povolené")) : html`<button class="btn main" ${act("firewall")}>${L("Allow", "Povoliť")}</button>`}</div>
        ${toggle(L("Start with Windows", "Spúšťať s Windowsom"), L("Quietly, only as an icon next to the clock.", "Potichu, iba ako ikona pri hodinách."), m.autostart, "set_autostart")}
        ${toggle(L("Keep this PC awake", "Neuspávať tento PC"), L("So that the other PC can use it at any time. The screen may turn off.", "Aby ho druhý PC mohol kedykoľvek používať. Obrazovka sa vypnúť môže."), m.awake, "set_awake")}
      </div></section>
      <section><h2>${L("What paired PCs may do here", "Čo tu smú spárované PC")}</h2><div class="card rows">
        ${toggle(L("Send files here", "Posielať sem súbory"), L("Only into the folder for received files. Nothing is overwritten.", "Iba do priečinka pre prijaté súbory. Nič sa neprepíše."), m.receive, "set_receive")}
        ${m.has_ffmpeg ? toggle(L("Convert videos here", "Premieňať tu videá"), L("Lets the other PC use ffmpeg on this one.", "Dovolí druhému PC používať tu ffmpeg."), m.ffmpeg, "set_ffmpeg") : missing(L("Help with converting videos: ffmpeg is not installed (over 100 MB).", "Pomoc s videami: chýba ffmpeg (vyše 100 MB)."), "ffmpeg")}
        ${toggle(L("Run commands from paired PCs", "Spúšťať príkazy zo spárovaných PC"), L("Also sleep, restart and shutdown. Gives full control of your account on this PC, so only between your own PCs.", "Aj uspanie, reštart a vypnutie. Dáva plnú kontrolu nad tvojím účtom na tomto PC, preto iba medzi vlastnými PC."), m.commands, "commands")}
      </div></section>
      ${installs.length > 0 && html`<section><div class="card rows">${installs.map(job)}</div></section>`}
      <section><div class="head"><h2>${L("Paired PCs", "Spárované PC")}</h2><button class="btn" ${act("pair_more")}>${L("Pair a PC", "Spárovať PC")}</button></div>
        ${S.peers.length > 0 && html`<div class="card rows">${S.peers.map((p) => html`<div class="row"><div class="grow"><h3 class="cut">${p.name}</h3><p class="soft small mono cut">${p.addr}</p></div>${p.online ? state("ok", L("Connected", "Pripojený")) : state("", L("Off", "Vypnutý"))}<button class="btn bad" ${act("unpair_ask", { peer: p.id })}>${L("Remove", "Odstrániť")}</button></div>`)}</div>`}</section>
      <section><h2>${L("Check and update", "Kontrola a aktualizácia")}</h2><div class="card rows">
        <div class="stack"><div class="row"><div class="grow"><h3>${L("Check this PC", "Skontrolovať tento PC")}</h3><p class="soft small">${L("Finds a slow cable, a public network or missing programs.", "Nájde pomalý kábel, verejnú sieť alebo chýbajúce programy.")}</p></div><button class="btn" ${act("doctor")}>${L("Check", "Skontrolovať")}</button></div>
          ${ui.checks && html`<div class="stack small">${ui.checks.lines.map((l) => html`<span class="mono">${l}</span>`)}${ui.checks.problems.length ? ui.checks.problems.map((l) => html`<span class="state warn" style="white-space:normal">${l}</span>`) : state("ok", L("No problems found", "Žiadny problém sa nenašiel"))}</div>`}</div>
        <div class="stack"><div class="row"><div class="grow"><h3>UltraSync ${S.version}</h3><p class="soft small">${upd ? upd.last || L("Checking", "Kontrolujem") : L("Both PCs need the same version.", "Oba PC potrebujú rovnakú verziu.")}</p></div>
          ${upd?.state === "done" && upd.last.startsWith("Updated") ? html`<button class="btn main" ${act("restart")}>${L("Restart UltraSync", "Reštartovať UltraSync")}</button>` : html`<button class="btn" ${act("update")}${upd?.state === "running" ? new Raw(" disabled") : ""}>${L("Look for updates", "Hľadať aktualizáciu")}</button>`}</div></div>
      </div></section>
      <div class="row soft small"><span class="grow">${L("When you close this window, UltraSync goes on next to the clock.", "Keď okno zavrieš, UltraSync beží ďalej pri hodinách.")}</span><button class="btn bad" ${act("quit_ask")}>${L("Quit UltraSync", "Ukončiť UltraSync")}</button></div>`;
  },
};

const changes = ([out, into, gone]) => [out && L(`${num(out)} sent`, n(out, "odoslaný", "odoslané", "odoslaných")), into && L(`${num(into)} received`, n(into, "prijatý", "prijaté", "prijatých")), gone && L(`${num(gone)} deleted`, n(gone, "zmazaný", "zmazané", "zmazaných"))].filter(Boolean).join(", ") || L("two versions", "dve verzie");
const needPair = () => html`<p class="soft">${L("First connect the other PC.", "Najprv pripoj druhý PC.")}</p><button class="btn main" ${act("pair_more")}>${L("Connect a PC", "Pripojiť PC")}</button>`;
const missing = (text, what) => {
  const j = S.jobs.find((j) => j.kind === "install" && j.state === "running");
  return html`<div class="row"><p class="grow">${text}</p><button class="btn" ${act("install_ask", { what })}${j ? new Raw(" disabled") : ""}>${j ? L("Installing", "Inštalujem") : L("Install", "Nainštalovať")}</button></div>`;
};

function task(p, t) {
  const st = t.state === "Running" ? ["work", L("Running", "Beží")] : t.state === "Interrupted" ? ["bad", L("Interrupted", "Prerušená")] : t.state.Finished.code === 0 ? ["ok", L("Finished", "Hotová")] : ["bad", L(`Failed, code ${t.state.Finished.code}`, `Zlyhala, kód ${t.state.Finished.code}`)];
  return html`<div class="row"><div class="grow"><h3 class="cut mono">${t.line}</h3><p class="soft small">${L(`started ${span(t.age)} ago`, `spustená pred ${span(t.age)}`)}</p></div>${state(...st)}
    <button class="btn" ${act("task_result", { id: t.id })}>${L("Get the result", "Vyzdvihnúť")}</button><button class="btn plain" ${act("task_cancel", { peer: p.id, id: t.id })}>${t.state === "Running" ? L("End", "Ukončiť") : L("Drop", "Zahodiť")}</button></div>`;
}

function link(p) {
  const b = ui.bench[p.id], s = p.stats;
  const power = html`<button class="btn plain" ${act("power", { peer: p.id })}>${p.online ? L("Power", "Napájanie") : L("Wake up", "Zobudiť")}</button>`;
  const old = p.error?.includes("protocol");
  return html`<div class="pair" data-key="${p.id}">
    ${pc(S.me.name, S.me.system, L("This PC", "Tento PC"), true)}
    <div class="wire${p.online ? " on" : ""} small">${p.online ? (b ? html`<span class="num"><b>${num(Math.round(Math.min(b.up_mbps, b.down_mbps)))}</b> Mbit/s<br><span class="soft">${b.rtt_p50_ms.toLocaleString(S.lang, { maximumFractionDigits: 1 })} ms</span></span>` : html`<button class="btn" ${act("bench", { peer: p.id })}>${L("Measure", "Zmerať")}</button>`) : html`<span class="soft">${L("Not connected", "Nespojené")}</span>`}</div>
    ${pc(p.name, s?.system, p.online ? (s ? s.system.cpu : L("Connected", "Pripojený")) : L("Off or UltraSync is not running there", "Vypnutý alebo tam nebeží UltraSync"), p.online, power)}</div>
    ${b && Math.min(b.up_mbps, b.down_mbps) < 120 && html`<p class="soft small">${L("This connection is slow. A Cat5e cable or better usually gives ten times more.", "Toto spojenie je pomalé. Kábel Cat5e alebo lepší zvyčajne dá desaťkrát viac.")}</p>`}
    ${old && html`<div class="note warn"><div class="grow">${explain(p.error)}</div><button class="btn" ${act("page", { page: "settings" })}>${L("Update", "Aktualizovať")}</button></div>`}
    ${!p.online && !old && html`<div class="row soft small"><span class="grow">${L(`Open UltraSync on ${p.name}. It connects by itself.`, `Otvor UltraSync na ${p.name}. Spojí sa to samo.`)}</span><button class="btn plain" ${act("retry")}>${L("Try now", "Skúsiť hneď")}</button></div>`}`;
}

function pairing() {
  const { step, found } = S.pairing;
  if (step.state === "code" || step.state === "confirmed")
    return html`<div class="stack"><p>${L("Both PCs must show the same code:", "Oba PC musia ukazovať rovnaký kód:")}</p><div class="code">${step.code}</div>
      ${step.state === "code" ? html`<div class="wrap"><button class="btn main large" ${act("pair_decide", { yes: true })}>${L("The codes are the same", "Kódy sú rovnaké")}</button><button class="btn large" ${act("pair_decide", { yes: false })}>${L("They differ", "Líšia sa")}</button></div>` : html`<p class="soft">${L("Now confirm it on the other PC too.", "Teraz to potvrď aj na druhom PC.")}</p>`}</div>`;
  if (step.state === "connecting") return html`<p class="soft">${L("Connecting…", "Spájam…")}</p>`;
  return html`<div class="stack">
    ${step.state === "failed" && html`<div class="note bad"><div class="grow">${explain(step.error)}</div><button class="btn" ${act("pair_start")}>${L("Try again", "Skúsiť znova")}</button></div>`}
    ${found.map((d) => html`<div class="card pad row"><div class="grow"><h3>${d.name}</h3><p class="soft small mono">${d.addrs[0].split(":")[0]}</p></div><button class="btn main" ${act("pair_connect", { addrs: d.addrs })}>${L("Connect", "Spojiť")}</button></div>`)}
    ${step.state !== "failed" && !found.length && html`<p>${state("work", L("Looking for the other PC on your network…", "Hľadám druhý PC v tvojej sieti…"))}</p>`}
    <details><summary class="soft">${L("It is not found? Enter its address", "Nenašiel sa? Zadaj jeho adresu")}</summary><div class="row" style="margin-top:8px"><input type="text" data-f="ip" value="${ui.form.ip ?? ""}" placeholder="192.168.0.20" style="max-width:220px" data-enter="pair_ip"><button class="btn" ${act("pair_ip")}>${L("Connect", "Spojiť")}</button></div></details></div>`;
}

function welcome() {
  const m = S.me;
  return html`<div class="stack"><h1>${L("Connect your two PCs", "Spoj svoje dva počítače")}</h1><p class="soft">${L("Shared folders, files, clipboard and work, straight between them, without the cloud.", "Spoločné priečinky, súbory, schránka aj práca, priamo medzi nimi a bez cloudu.")}</p></div>
    <div class="card pad"><ol class="steps">
      <li class="${m.firewall ? "done" : ""}"><div class="stack"><h2>${L("Allow connections", "Povoľ spojenie")}</h2>${m.firewall ? html`<p class="soft">${L("Done.", "Hotovo.")}</p>` : html`<p class="soft">${L("Windows will ask for administrator rights, answer Yes. Only PCs on your network will be able to connect.", "Windows si vypýta práva správcu, potvrď Áno. Pripojiť sa budú môcť len PC v tvojej sieti.")}</p><div><button class="btn main" ${act("firewall")}>${L("Allow", "Povoliť")}</button></div>`}</div></li>
      <li><div class="stack"><h2>${L("Open UltraSync on the other PC", "Otvor UltraSync na druhom PC")}</h2><p class="soft">${L("Copy UltraSync.exe there, open it and do step 1 there too.", "Skopíruj tam UltraSync.exe, otvor ho a urob aj tam krok 1.")}</p></div></li>
      <li><div class="stack"><h2>${L("Connect them", "Spoj ich")}</h2>${pairing()}</div></li></ol></div>`;
}

/* ---------- dialogs ---------- */

const dialogs = {
  folder(d) {
    const who = S.peers.find((p) => p.id === d.peer) ?? S.peers[0];
    const pick = (v, title, text) => html`<label><input type="radio" name="mode" value="${v}" data-d="mode"${d.mode === v ? new Raw(" checked") : ""}><span><b>${title}</b><br><span class="soft small">${text}</span></span></label>`;
    return html`<h2>${L("Share a folder", "Zdieľať priečinok")}</h2>
      <label class="field">${L("Folder on this PC", "Priečinok na tomto PC")}<span class="row"><input type="text" data-d="path" value="${d.path ?? ""}" spellcheck="false"><button class="btn" ${act("folder_pick")}>${L("Choose", "Vybrať")}</button></span></label>
      ${S.peers.length > 1 && html`<label class="field">${L("With", "S kým")}<select data-d="peer">${S.peers.map((p) => html`<option value="${p.id}"${p.id === who.id ? new Raw(" selected") : ""}>${p.name}</option>`)}</select></label>`}
      <div class="choice" role="radiogroup" aria-label="${L("Direction", "Smer")}">
        ${pick("both", L("The same on both PCs", "Rovnaké na oboch PC"), L("Changes, new files and deletions go both ways.", "Zmeny, nové súbory aj mazanie idú oboma smermi."))}
        ${pick("send", L(`Backup to ${who.name}`, `Záloha na ${who.name}`), L("Nothing that happens there changes this PC.", "Nič, čo sa stane tam, nezmení tento PC."))}</div>
      <p class="soft small">${L(`${who.name} must confirm and choose where to put it. If there are files in it already, they are joined and nothing is lost.`, `${who.name} to potvrdí a vyberie, kam ho dať. Ak v ňom už sú súbory, spoja sa a nič sa nestratí.`)}</p>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn main" ${act("folder_create")}${d.path ? "" : new Raw(" disabled")}>${L("Share", "Zdieľať")}</button></div>`;
  },
  offer(d) {
    const o = S.offers.find((o) => o.id === d.id);
    if (!o) return null;
    return html`<h2>${L(`Where to put “${o.name}”?`, `Kam dať priečinok „${o.name}“?`)}</h2><p>${files(o.files)}, ${size(o.bytes)}. ${modeText(flip(o.mode), peerName(o.peer))}</p>
      <p class="soft small">${L("A new folder is made in your profile, in the folder UltraSync. If you already have the same files here, choose that folder and they will be joined.", "Nový priečinok vznikne v tvojom profile v priečinku UltraSync. Ak tie isté súbory už na tomto PC máš, vyber ten priečinok a spoja sa.")}</p>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn" ${act("offer_pick", { id: o.id })}>${L("Choose a folder", "Vybrať priečinok")}</button><button class="btn main" ${act("offer_accept", { id: o.id })}>${L("Make a new folder", "Vytvoriť nový")}</button></div>`;
  },
  detail(d) {
    const f = S.folders.find((f) => f.id === d.id);
    if (!f) return null;
    const [kind, text] = folderState(f), p = f.progress;
    return html`<div class="head"><h2>${f.name}</h2><button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div>
      <div class="stack"><div class="row">${state(kind, text)}<span class="grow"></span><span class="soft small">${f.last && L(`last checked ${ago(f.last)}`, `overené ${ago(f.last)}`)}</span></div>
      ${p.phase === "transferring" && html`${bar((100 * p.bytes) / (p.bytes_total || 1))}<p class="soft small mono cut">${p.name}</p>`}
      <p class="soft small">${modeText(f.mode, peerName(f.peer))} <span class="mono">${f.path}</span></p></div>
      <div class="wrap">${f.link === "ended" ? html`<button class="btn main" ${act("folder_sync", { id: f.id })}>${L("Offer it again", "Ponúknuť znova")}</button>` : html`<button class="btn" ${act("folder_sync", { id: f.id })}>${L("Synchronize now", "Synchronizovať teraz")}</button><button class="btn" ${act("folder_pause", { id: f.id, paused: !f.paused })}>${f.paused ? L("Continue", "Pokračovať") : L("Pause", "Pozastaviť")}</button>`}
        <button class="btn bad" ${act("folder_remove_ask", { id: f.id })}>${L("Stop sharing", "Prestať zdieľať")}</button></div>
      ${f.problems.length > 0 && html`<section><h3>${L("Not synchronized", "Nesynchronizované")}</h3><div class="card rows small">${f.problems.map(([name, why]) => html`<div><div class="mono cut" title="${name}">${name}</div><div class="soft">${explain(why)}</div></div>`)}</div></section>`}
      <section><h3>${L("Old versions", "Staré verzie")}</h3>
        ${!d.versions ? html`<div><button class="btn" ${act("versions", { id: f.id })}>${L("Show replaced and deleted files", "Ukázať prepísané a zmazané súbory")}</button></div>`
        : !d.versions.list.length ? html`<p class="soft small">${L("None yet. Replaced and deleted files stay here for 30 days.", "Zatiaľ žiadne. Prepísané a zmazané súbory tu ostanú 30 dní.")}</p>`
        : html`<div class="card rows small">${d.versions.list.map((v) => html`<div class="row"><span class="grow cut mono" title="${v.path}">${v.path}</span><span class="soft num">${v.time.slice(0, 16).replace(/(\d+)-(\d+)$/, "$1:$2")}</span><button class="btn" ${act("folder_restore", { id: f.id, version: v.id })}>${L("Restore", "Obnoviť")}</button></div>`)}</div>
          ${d.versions.total > d.versions.list.length && html`<p class="soft small">${L(`The newest ${d.versions.list.length} of ${num(d.versions.total)}.`, `Najnovších ${d.versions.list.length} z ${num(d.versions.total)}.`)}</p>`}`}</section>
      <section><h3>${L("Left out", "Vynechané")}</h3><p class="soft small">${L("Names that are not synchronized, one per line. * stands for anything.", "Názvy, ktoré sa nesynchronizujú, jeden na riadok. * znamená čokoľvek.")}</p>
        <textarea rows="5" class="mono" data-d="skip" spellcheck="false">${d.skip ?? f.skip.join("\n")}</textarea>
        ${d.skip != null && d.skip !== f.skip.join("\n") && html`<div><button class="btn main" ${act("skip_save", { id: f.id })}>${L("Save", "Uložiť")}</button></div>`}</section>`;
  },
  job(d) {
    const j = S.jobs.find((j) => j.id === d.id);
    if (!j) return null;
    return html`<div class="head"><h2 class="cut">${j.title}</h2>${j.state === "running" && html`<button class="btn" ${act("job_stop", { id: j.id })}>${L("Stop", "Zastaviť")}</button>`}<button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div><pre class="out" tabindex="0">${(d.lines ?? []).join("\n") || L("No output yet.", "Zatiaľ bez výpisu.")}</pre>`;
  },
  confirm(d) {
    return html`<h2>${d.title}</h2><p>${d.text}</p><div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn ${d.bad ? "bad" : "main"}" ${act("confirmed")}>${d.yes}</button></div>`;
  },
  dropped(d) {
    const p = online()[0];
    return html`<h2>${d.paths.length === 1 ? base(d.paths[0]) : L(`${d.paths.length} items`, n(d.paths.length, "položka", "položky", "položiek"))}</h2><p class="soft">${L("What to do with it?", "Čo s tým?")}</p>
      <div class="stack">${p ? S.peers.filter((p) => p.online).map((p) => html`<button class="btn main large" ${act("dropped_send", { peer: p.id })}>${L(`Send to ${p.name}`, `Poslať na ${p.name}`)}</button>`) : html`<p class="state warn">${L("The other PC is off, so it cannot be sent now.", "Druhý PC je vypnutý, teraz sa to poslať nedá.")}</p>`}
      ${d.paths.length === 1 && html`<button class="btn large" ${act("dropped_share")}>${L("Share as a folder", "Zdieľať ako priečinok")}</button>`}
      ${S.me.has_ffmpeg && html`<button class="btn large" ${act("dropped_video")}>${L("Convert videos to MP4", "Premeniť videá na MP4")}</button>`}</div>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button></div>`;
  },
  power(d) {
    const p = S.peers.find((p) => p.id === d.peer);
    if (!p) return null;
    if (!p.online) return html`<h2>${L(`Wake up ${p.name}`, `Zobudiť ${p.name}`)}</h2><p>${L("Sends a signal over the network cable. It works only if “Wake on LAN” is turned on in the BIOS of that PC.", "Pošle signál cez sieťový kábel. Funguje, len ak má ten PC v BIOS-e zapnuté „Wake on LAN“.")}</p>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn main" ${act("wake", { peer: p.id })}>${L("Wake up", "Zobudiť")}</button></div>`;
    const b = (action, text) => html`<button class="btn large" ${act("power_act", { peer: p.id, action })}${p.stats?.commands ? "" : new Raw(" disabled")}>${text}</button>`;
    return html`<h2>${p.name}</h2>${!p.stats?.commands && html`<p class="state warn" style="white-space:normal">${explain("COMMANDS_OFF")}</p>`}<p class="soft">${L("Restart and shutdown start after 30 seconds. Unsaved work on that PC is lost.", "Reštart a vypnutie začnú po 30 sekundách. Neuložená práca na tom PC sa stratí.")}</p>
      <div class="wrap">${b("sleep", L("Sleep", "Uspať"))}${b("restart", L("Restart", "Reštartovať"))}${b("shutdown", L("Shut down", "Vypnúť"))}</div><div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button></div>`;
  },
  pair() {
    return html`<div class="head"><h2>${L("Connect a PC", "Pripojiť PC")}</h2><button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div>
      <p class="soft">${L("On the other PC, open UltraSync. If it is already paired with something, go to Settings and choose Pair a PC.", "Na druhom PC otvor UltraSync. Ak už je s niečím spárovaný, choď v ňom do Nastavení a zvoľ Spárovať PC.")}</p>
      ${!S.me.firewall && html`<div class="note warn"><div class="grow">${L("This PC does not allow connections yet, so the search may find nothing.", "Tento PC ešte nemá povolené spojenie, hľadanie preto nemusí nič nájsť.")}</div><button class="btn main" ${act("firewall")}>${L("Allow", "Povoliť")}</button></div>`}${pairing()}`;
  },
};

const ask = (title, text, yes, then, bad = true) => { ui.dialog = { type: "confirm", title, text, yes, then, bad }; };

/* ---------- what buttons do ---------- */

const close = () => {
  if (ui.dialog?.type === "pair") call("pair_stop").catch(() => {});
  ui.dialog = null;
};
const sendTo = async (paths, peer) => {
  if (!paths?.length) return;
  const p = peer ?? online()[0]?.id;
  if (!p) return toast(L("The other PC is off.", "Druhý PC je vypnutý."), true);
  if (await go("send", { peer: p, paths })) ui.page = "files";
};
const video = async (paths) => {
  if (paths?.length && (await go("video", { paths, quality: !!ui.form.quality }))) ui.page = "tasks";
};

const actions = {
  page({ page }) {
    ui.page = page;
    ui.form = {};
    document.querySelector("main")?.scrollTo(0, 0);
  },
  close,
  async confirmed() {
    const { then } = ui.dialog;
    ui.dialog = null;
    await then();
  },
  dialog_folder() { ui.dialog = { type: "folder", mode: "both" }; },
  async folder_pick() {
    const p = await go("pick_folder");
    if (typeof p === "string" && ui.dialog) ui.dialog.path = p;
  },
  async folder_create() {
    const d = ui.dialog;
    if (await go("folder_add", { path: d.path.trim().replace(/^"|"$/g, ""), peer: d.peer ?? S.peers[0].id, mode: d.mode })) {
      ui.dialog = null;
      ui.page = "folders";
    }
  },
  offer({ id }) { ui.dialog = { type: "offer", id }; },
  async offer_accept({ id }) {
    if (await go("offer_accept", { id })) (ui.dialog = null), (ui.page = "folders");
  },
  async offer_pick({ id }) {
    const path = await go("pick_folder");
    if (typeof path === "string" && (await go("offer_accept", { id, path }))) (ui.dialog = null), (ui.page = "folders");
  },
  folder_detail({ id }) { ui.dialog = { type: "detail", id, wide: true }; },
  async versions({ id }) {
    const v = await go("folder_versions", { id });
    if (v && ui.dialog) ui.dialog.versions = v;
  },
  async folder_restore(a) {
    if (await go("folder_restore", a, L("Restored.", "Obnovené."))) await actions.versions({ id: a.id });
  },
  async skip_save({ id }) {
    if (await go("folder_skip", { id, skip: ui.dialog.skip.split("\n") }, L("Saved.", "Uložené."))) ui.dialog.skip = null;
  },
  folder_remove_ask({ id }) {
    ask(L("Stop sharing?", "Prestať zdieľať?"), L("The files stay on both PCs, only later changes no longer travel.", "Súbory ostanú na oboch PC, iba ďalšie zmeny sa už neprenesú."), L("Stop sharing", "Prestať zdieľať"), () => go("folder_remove", { id }));
  },
  async send_pick() { await sendTo(await go("pick_files")); },
  async send_pick_folder() {
    const p = await go("pick_folder");
    if (typeof p === "string") await sendTo([p]);
  },
  async dropped_send({ peer }) {
    const { paths } = ui.dialog;
    ui.dialog = null;
    await sendTo(paths, peer);
  },
  dropped_share() { ui.dialog = { type: "folder", mode: "both", path: ui.dialog.paths[0] }; },
  async dropped_video() {
    const { paths } = ui.dialog;
    ui.dialog = null;
    await video(paths);
  },
  async video_pick() {
    if (!S.me.has_ffmpeg) return actions.page({ page: "tasks" });
    await video(await go("pick_files"));
  },
  async video_pick_folder() {
    const p = await go("pick_folder");
    if (typeof p === "string") await video([p]);
  },
  inbox_open: () => go("open", { path: S.me.inbox }),
  async inbox_change() {
    const path = await go("pick_folder");
    if (typeof path === "string") await go("set_inbox", { path });
  },
  async run_pick() {
    const p = await go("pick_folder");
    if (typeof p === "string") ui.form.dir = p;
  },
  async run_start() {
    const f = ui.form;
    if (!f.dir?.trim()) return toast(L("Choose the project folder.", "Vyber priečinok projektu."), true);
    const r = await go("run", { dir: f.dir.trim().replace(/^"|"$/g, ""), command: f.command ?? "", background: f.where === "background", auto: f.where === "auto" });
    if (r) ui.dialog = { type: "job", id: r.id, wide: true };
  },
  async tasks_load({ peer }) {
    const t = await go("tasks", { peer });
    if (Array.isArray(t)) ui.tasks = t;
  },
  async task_result({ id }) {
    const r = await go("task_result", { id });
    if (r) ui.dialog = { type: "job", id: r.id, wide: true };
  },
  async task_cancel(a) {
    if (await go("task_cancel", a)) await actions.tasks_load({ peer: a.peer });
  },
  async job_open({ id }) {
    ui.dialog = { type: "job", id, wide: true };
    await output();
  },
  async model_files({ repo }) {
    repo ??= ui.form.repo?.trim();
    if (!repo) return;
    const list = await go("model_files", { repo });
    if (Array.isArray(list)) ui.files = { repo, list };
  },
  model_remove({ name }) {
    ask(L("Delete the model?", "Zmazať model?"), name, L("Delete", "Zmazať"), () => go("model_delete", { name }));
  },
  async bench({ peer }) {
    const b = await go("bench", { peer });
    if (b) ui.bench[peer] = b;
  },
  async doctor() {
    const c = await go("doctor");
    if (c) ui.checks = c;
  },
  async name_save() {
    if (await go("set_name", { name: ui.form.name ?? "" }, L("Saved.", "Uložené."))) delete ui.form.name;
  },
  commands({ on }) {
    if (!on) return go("set_commands", { on });
    ask(L("Allow commands?", "Povoliť príkazy?"), L("Every paired PC will be able to run anything here under your account, for example read and delete your files. Allow it only between your own PCs.", "Každý spárovaný PC tu bude môcť pod tvojím účtom spustiť čokoľvek, napríklad čítať a mazať tvoje súbory. Povoľ to iba medzi vlastnými PC."), L("Allow", "Povoliť"), () => go("set_commands", { on }), false);
  },
  install_ask({ what }) {
    const name = what === "ffmpeg" ? "ffmpeg" : "Visual C++ runtime";
    ask(L(`Install ${name}?`, `Nainštalovať ${name}?`), L("It is downloaded with winget, the installer from Microsoft. By continuing you accept the license of the program.", "Stiahne sa cez winget, inštalátor od Microsoftu. Pokračovaním prijímaš licenciu programu."), L("Install", "Nainštalovať"), () => go("install", { what }), false);
  },
  pair_more() {
    if (!S.peers.length) return actions.page({ page: "home" });
    ui.dialog = { type: "pair" };
    return go("pair_start");
  },
  pair_ip: () => go("pair_connect", { addrs: [ui.form.ip ?? ""] }),
  unpair_ask({ peer }) {
    ask(L(`Remove ${peerName(peer)}?`, `Odstrániť ${peerName(peer)}?`), L("Sharing with it ends. The files stay on both PCs.", "Zdieľanie s ním sa skončí. Súbory ostanú na oboch PC."), L("Remove", "Odstrániť"), () => go("unpair", { peer }));
  },
  power({ peer }) { ui.dialog = { type: "power", peer }; },
  async power_act(a) {
    if (await go("power_act", a, L("Done.", "Hotovo."))) ui.dialog = null;
  },
  async wake(a) {
    if (await go("wake", a, L("The signal was sent. Starting may take a minute.", "Signál je odoslaný. Štart môže trvať minútu."))) ui.dialog = null;
  },
  quit_ask() {
    ask(L("Quit UltraSync?", "Ukončiť UltraSync?"), L("Folders stop synchronizing and the other PC cannot reach this one until you open it again.", "Priečinky sa prestanú synchronizovať a druhý PC sa sem nedostane, kým ho znova neotvoríš."), L("Quit", "Ukončiť"), () => go("quit"));
  },
};

/* ---------- drawing and events ---------- */

let last = {};
function draw() {
  if (!S) return;
  if (S.pairing.step.state === "done" && ui.dialog?.type === "pair") {
    toast(L(`Connected with ${S.pairing.step.name}.`, `Spojené s ${S.pairing.step.name}.`));
    close();
  }
  const count = { home: 0, folders: S.offers.length + S.folders.filter((f) => f.ask || f.conflicts.length || f.error).length, tasks: S.jobs.filter((j) => j.state === "running" && ["run", "video", "result"].includes(j.kind)).length, files: S.transfers.filter((t) => t.state === "running").length };
  const names = { home: L("Overview", "Prehľad"), folders: L("Folders", "Priečinky"), files: L("Files", "Súbory"), tasks: L("Tasks", "Úlohy"), ai: L("AI", "AI"), settings: L("Settings", "Nastavenia") };
  const body = html`<nav aria-label="UltraSync"><div class="brand">UltraSync</div>
    ${Object.entries(names).map(([p, name]) => html`<button ${act("page", { page: p })}${ui.page === p ? new Raw(' aria-current="page"') : ""} title="${name}">${icon(p)}<span class="label">${name}</span>${count[p] > 0 && html`<span class="badge">${count[p]}</span>`}</button>`)}
    <div class="foot small">${online().length && !offline ? state("ok", online().map((p) => p.name).join(", ")) : state("", S.peers.length ? L("Not connected", "Nespojené") : L("No PC yet", "Zatiaľ bez PC"))}</div></nav>
    <main><div class="page" data-key="${ui.page}">${offline ? html`<div class="note bad">${explain("OFFLINE")}</div>` : pages[ui.page]()}</div></main>`;
  const box = ui.dialog && dialogs[ui.dialog.type](ui.dialog);
  if (ui.dialog && !box) ui.dialog = null;
  const layer = box ? html`<div class="dialog${ui.dialog.wide ? " wide" : ""}" role="dialog" aria-modal="true" data-key="${ui.dialog.type}">${box}</div>` : "";
  if (last.body !== String(body)) put("app", (last.body = String(body)));
  if (last.layer !== String(layer)) {
    const opened = !last.layer || last.type !== ui.dialog?.type;
    put("layer", (last.layer = String(layer)));
    last.type = ui.dialog?.type;
    document.getElementById("app").inert = !!box;
    if (box && opened) (document.querySelector("#layer input, #layer .btn.main:not(:disabled), #layer button"))?.focus();
  }
}

/** New output of the job whose window is open. */
async function output() {
  const d = ui.dialog;
  if (d?.type !== "job") return;
  const j = S?.jobs.find((j) => j.id === d.id);
  if (!j || (d.done && d.lines)) return;
  try {
    d.lines = await call("job_output", { id: d.id });
    d.done = j.state !== "running";
  } catch { /* shown by refresh */ }
}

document.addEventListener("click", async (e) => {
  if (e.target.id === "layer" && !["confirm"].includes(ui.dialog?.type)) {
    close();
    return draw();
  }
  const el = e.target.closest("[data-act]");
  if (!el || el.disabled) return;
  // A switch inside a label must not click twice.
  e.preventDefault();
  await run(el.dataset.act, JSON.parse(el.dataset.args));
});
async function run(name, args) {
  if (actions[name]) await actions[name](args);
  else await go(name, args);
  await output();
  draw();
}
document.addEventListener("input", (e) => {
  const { f, d } = e.target.dataset;
  const v = e.target.type === "checkbox" ? e.target.checked : e.target.value;
  if (f) ui.form[f] = v;
  if (d && ui.dialog) ui.dialog[d] = v;
  if (f || d) draw();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && ui.dialog) {
    close();
    draw();
  }
  if (e.key === "Enter" && e.target.dataset?.enter) run(e.target.dataset.enter, {});
});
// The program handles dropped files; the page must not open them.
for (const t of ["dragover", "drop"]) document.addEventListener(t, (e) => e.preventDefault());
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest("input, textarea, pre")) e.preventDefault();
});

(async function loop() {
  if (!document.hidden) {
    await refresh();
    await output();
    draw();
  }
  setTimeout(loop, 1000);
})();
document.addEventListener("visibilitychange", () => document.hidden || refresh());
