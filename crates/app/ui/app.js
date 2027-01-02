"use strict";

/* ---------- small tools ---------- */

const key = location.hash.slice(1) || sessionStorage.getItem("key") || "";
sessionStorage.setItem("key", key);
history.replaceState(null, "", location.pathname);

let S = null; // last state from the program
let offline = false;
const ui = { page: "home", dialog: null, form: {}, checks: null, checking: false, update: null, busy: new Set() };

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
  const text = String(e.message ?? e);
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
    ["ALREADY_ADDED", L("This project is already here.", "Tento projekt tu už je.")],
    ["PATH_OVERLAP", L("This folder is already shared, or contains a shared one.", "Tento priečinok sa už zdieľa alebo v sebe zdieľaný priečinok obsahuje.")],
    ["FOLDER_MISSING", L("The folder is missing or was replaced. If it is on an external disk, connect it. Nothing was deleted on the other PC.", "Priečinok chýba alebo je vymenený. Ak je na externom disku, pripoj ho. Na druhom PC sa nič nezmazalo.")],
    ["FOLDER_PAUSED", L("Paused on the other PC.", "Na druhom PC je to pozastavené.")],
    ["NOTHING_TO_SEND", L("There are no files in it.", "Nie sú v tom žiadne súbory.")],
    ["DISK_FULL", L("There is not enough space on the other PC.", "Na druhom PC nie je dosť miesta.")],
    ["HELPER_OFF", L("The other PC does not allow this. Open Settings there and turn on “This PC helps”.", "Druhý PC to nemá povolené. Otvor tam Nastavenia a zapni „Tento PC pomáha“.")],
    ["PROJECT_BUSY", L("Another command is still running in this folder.", "V tomto priečinku ešte beží iný príkaz.")],
    ["RESULT_WAITING", L("The result of an earlier command in this folder has not come back yet. Try it again in a moment.", "Výsledok skoršieho príkazu v tomto priečinku sa ešte nevrátil. Skús to o chvíľu.")],
    ["TASK_GONE", L("The other PC no longer has this task. Run it again.", "Druhý PC už túto úlohu nemá. Spusti ju znova.")],
    ["FOLDER_GONE", L("This folder does not exist.", "Tento priečinok neexistuje.")],
    ["NOT_PAIRED", L("First connect the other PC.", "Najprv pripoj druhý PC.")],
    ["WAKE_UNKNOWN", L("Connect to that PC once first, so that UltraSync learns its address.", "Najprv sa k tomu PC aspoň raz pripoj, aby UltraSync poznal jeho adresu.")],
    ["CANCELLED", L("Cancelled.", "Zrušené.")],
    ["NO_COMMAND", L("Write a command.", "Napíš príkaz.")],
    ["NOT_PROJECT", L("There is neither git nor package.json in this folder. Choose the folder of a project.", "V tomto priečinku nie je git ani package.json. Vyber priečinok projektu.")],
    ["MADE_WAY", L("Other work went first. The check starts again by itself.", "Prednosť dostala iná práca. Kontrola sa spustí znova sama.")],
    ["NOT_GIT", L("Claude's result comes back through git, and this folder is not a git project. Run git init and a first commit in it.", "Výsledok od Clauda sa vracia cez git a tento priečinok nie je git projekt. Spusti v ňom git init a sprav prvý commit.")],
    ["GIT_MISSING", L("Git is not installed.", "Git nie je nainštalovaný.")],
    ["GIT_SHALLOW", L("Only a part of the git history is here. Run git fetch --unshallow in the project.", "Je tu len časť histórie gitu. Spusti v projekte git fetch --unshallow.")],
    ["GIT_BUSY", L("First finish or cancel the merge or rebase in this project.", "Najprv v tomto projekte dokonči alebo zruš rozrobený merge alebo rebase.")],
    ["SECRET_IN_GIT", L("In git there is a file that looks like a password, so nothing was sent: ", "V gite je súbor, ktorý vyzerá ako heslo, preto sa nič neposlalo: ") + text.split("SECRET_IN_GIT: ")[1] + L(".", ".")],
    ["CHANGED_HERE", L("You have changed the same places in the meantime, so nothing was overwritten. Choose Continue and let Claude join it.", "Tie isté miesta si medzitým zmenil, preto sa nič neprepísalo. Zvoľ Pokračovať a nechaj Clauda, nech to spojí.")],
    ["NO_CHANGES", L("No file was changed.", "Žiadny súbor sa nezmenil.")],
    ["CLAUDE_MISSING", L("Claude Code is not on the other PC.", "Na druhom PC nie je Claude Code.")],
    ["CLAUDE_NO_AUTO", L("Claude Code did not start in the mode in which it can work alone, so it was ended. Update Claude Code on the other PC.", "Claude Code sa nespustil v režime, v ktorom vie pracovať sám, preto bol ukončený. Aktualizuj Claude Code na druhom PC.")],
    ["CLAUDE_LOGIN", L("Claude Code is not logged in on the other PC. Give it a login in Settings.", "Na druhom PC nie je Claude Code prihlásený. Prihlásenie mu dáš v Nastaveniach.")],
    ["SESSION_GONE", L("The session of Claude Code was not found.", "Relácia Claude Code sa nenašla.")],
    ["RULES_DAMAGED", L("The settings of Claude Code cannot be read, and without your rules it must not work alone. Repair settings.json.", "Nastavenia Claude Code sa nedajú prečítať a bez tvojich pravidiel nesmie pracovať sám. Oprav settings.json.")],
    ["PART_MISSING", L("The part of UltraSync that runs commands is not running on the other PC. Restart that PC.", "Na druhom PC nebeží časť UltraSyncu, ktorá spúšťa príkazy. Reštartuj ho.")],
    ["PART_FALSE", L("Another program on that PC pretends to be UltraSync. Nothing was started.", "Iný program na tom PC sa vydáva za UltraSync. Nič sa nespustilo.")],
    ["DISK_OPEN", L("A disk is connected to that PC that anyone can read, usually a USB stick. Nothing runs there until it is disconnected: ", "Na tom PC je pripojený disk, ktorý môže čítať ktokoľvek, zvyčajne USB kľúč. Kým ho neodpojíš, nič sa tam nespustí: ") + text.split("DISK_OPEN: ")[1]],
    ["TOKEN_WRONG", L("This is not the token. It is long and begins with sk-ant-.", "Toto nie je token. Je dlhý a začína sa na sk-ant-.")],
    ["ADMIN_DECLINED", L("Windows did not allow it. Try again and answer Yes.", "Windows to nepovolil. Skús to znova a potvrď Áno.")],
    ["ADMIN_NEEDED", L("This needs administrator rights on this PC.", "Na toto treba na tomto PC práva správcu.")],
    ["FOLDER_TAKEN", L("There is a folder of another program where UltraSync wants to keep its data: ", "Tam, kde chce mať UltraSync svoje dáta, je priečinok iného programu: ") + text.split("FOLDER_TAKEN: ")[1]],
    ["SILENT_HERE", L("This PC only works for others.", "Tento PC iba pracuje pre iné.")],
    ["POWER_DENIED", L("Windows on that PC does not allow it.", "Windows na tom PC to nepovolil.")],
    ["UPDATE_RUNS", L("Another version is just being tried there.", "Práve sa tam skúša iná verzia.")],
    ["UPDATE_FOREIGN", L("That PC belongs to another one and takes new versions only from it.", "Ten PC patrí inému a nové verzie berie iba od neho.")],
    ["UPDATE_OLD", L("There is already a newer version there.", "Je tam už novšia verzia.")],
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
    ui.failed = String(e.message);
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
    if (S.silent) return draw();
    if (dropped !== null && S.dropped[0] !== dropped && S.dropped[1].length) await onDrop(S.dropped);
    dropped = S.dropped[0];
    if (!S.peers.length && ui.page === "home" && S.pairing.step.state === "off") await call("pair_start");
  } catch (e) {
    if (e.message === "FORBIDDEN") offline = true;
  }
  draw();
}

/** A single folder can be sent or shared; everything else is sent at once. */
async function onDrop([number, paths, folder]) {
  dropped = number;
  if (!S.peers.length) return;
  if (folder && paths.length === 1) ui.dialog = { type: "dropped", paths };
  else await go("send", { paths });
}

/* ---------- parts of pages ---------- */

const GEAR = "M4 7h9M17 7h3M4 17h3M11 17h9M15 4.800v4.400M9 14.800v4.400";
const icon = (path) => html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${path}"/></svg>`;
const bar = (p, hot) => html`<div class="bar${hot ? " hot" : ""}"><i style="--p:${Math.min(100, Math.max(0, p || 0)).toFixed(1)}"></i></div>`;
const state = (kind, text) => html`<span class="state ${kind}">${text}</span>`;
const toggle = (label, hint, on, name) => html`<div class="row">
  <div class="grow"><h3 id="t-${name}">${label}</h3><p class="soft small">${hint}</p></div>
  <button class="switch" role="switch" aria-checked="${on ? "true" : "false"}" aria-labelledby="t-${name}" ${act(name, { on: !on })}></button></div>`;
const other = () => S.peers.find((p) => p.online) ?? S.peers[0];
const silent = (p) => p?.stats?.silent;
const peerName = (id) => S.peers.find((p) => p.id === id)?.name ?? L("the other PC", "druhý PC");

function folderState(f) {
  const p = f.progress, who = peerName(f.peer);
  if (f.link === "ended") return ["warn", L(`${who} no longer shares it`, `${who} ho už nezdieľa`)];
  if (f.paused) return ["", L("Paused", "Pozastavené")];
  if (f.link === "waiting") return ["work", f.online ? L(`Confirm it on ${who}`, `Potvrď to na ${who}`) : L(`Waits for ${who}`, `Čaká na ${who}`)];
  if (p.phase === "scanning") return ["work", p.files_total > 50 ? L(`Reading files, ${num(p.files)} of ${num(p.files_total)}`, `Čítam súbory, ${num(p.files)} z ${num(p.files_total)}`) : L("Looking for changes", "Hľadám zmeny")];
  if (p.phase === "comparing") return ["work", L("Comparing", "Porovnávam")];
  if (p.phase === "transferring") return ["work", L(`Copying, ${size(p.bytes)} of ${size(p.bytes_total)}`, `Prenášam, ${size(p.bytes)} z ${size(p.bytes_total)}`)];
  if (f.ask) return ["warn", L("Waits for your decision", "Čaká na tvoje rozhodnutie")];
  if (f.error) return ["bad", explain(f.error)];
  if (!f.online) return ["", L("Changes will wait", "Zmeny počkajú")];
  if (f.problems.length) return ["warn", L(`${files(f.problems.length)} not synchronized`, `Nesynchronizované: ${files(f.problems.length)}`)];
  return f.last ? ["ok", L("Up to date", "Všetko je rovnaké")] : ["work", L("Starting", "Začínam")];
}

/** Things that wait for the user. */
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

function pc(name, sys, sub, on, button) {
  const used = sys ? 100 - (100 * sys.ram_available) / sys.ram_total : 0;
  return html`<div class="card pc${on ? "" : " off"}">
    <div class="row"><div class="grow"><h2 class="cut" title="${name}">${name}</h2><p class="soft small cut" title="${sys?.cpu ?? ""}">${sub}</p></div>${button}</div>
    ${sys && html`<div class="stack small">
      <div class="meter"><span class="soft">${L("Processor", "Procesor")}</span>${bar(on ? sys.cpu_load : 0, sys.cpu_load > 85)}<span class="num">${on ? Math.round(sys.cpu_load) + " %" : "–"}</span></div>
      <div class="meter"><span class="soft">${L("Memory", "Pamäť")}</span>${bar(on ? used : 0, used > 90)}<span class="num">${on ? L(`${size(sys.ram_available)} free`, `${size(sys.ram_available)} voľných`) : size(sys.ram_total)}</span></div></div>`}
  </div>`;
}

function link(p) {
  const old = p.error?.includes("protocol"), s = p.stats;
  const button = html`<button class="btn" ${act("power", { peer: p.id })}>${p.online ? L("Power", "Napájanie") : L("Wake up", "Zobudiť")}</button>`;
  return html`<div class="stack" data-key="${p.id}"><div class="pair">
    ${pc(S.me.name, S.me.system, S.me.playing ? L("This PC, a game has priority", "Tento PC, prednosť má hra") : L("This PC", "Tento PC"), true)}
    <div class="wire${p.online ? " on" : ""}" role="img" aria-label="${p.online ? L("Connected", "Spojené") : L("Not connected", "Nespojené")}"></div>
    ${pc(p.name, s?.system, p.online ? s?.system.cpu ?? L("Connected", "Pripojený") : silent(p) ? L("Asleep", "Spí") : L("Off, or UltraSync is not open there", "Vypnutý alebo tam nebeží UltraSync"), p.online, button)}</div>
    ${bringing(p)}
    ${helped()}
    ${saver()}
    ${old && !silent(p) && html`<div class="note warn"><div class="grow">${explain(p.error)}</div><button class="btn" ${act("page", { page: "settings" })}>${L("Update", "Aktualizovať")}</button></div>`}
    ${!p.online && !old && html`<div class="row soft small"><span class="grow">${absent(p)}${L("What you send or start now waits and goes as soon as it is on.", "Čo teraz pošleš alebo spustíš, počká a odíde, len čo sa zapne.")}</span><button class="btn plain" ${act("retry")}>${L("Connect now", "Spojiť hneď")}</button></div>`}</div>`;
}

/** What is known about a PC that does not answer. */
function absent(p) {
  if (silent(p) || !p.place) return;
  if (p.place.here) return html`<b>${L("It is in this network, but UltraSync does not answer there.", "Je v tejto sieti, ale UltraSync na ňom neodpovedá.")}</b> ${L("Open UltraSync on it. If its screen is dark, it is only asleep: choose Wake up.", "Otvor na ňom UltraSync. Ak má tmavú obrazovku, iba spí: zvoľ Zobudiť.")}<br>`;
  return html`<b>${L("It cannot be seen in this network.", "V tejto sieti ho nevidno.")}</b> ${L("Try Wake up. If that does not help, turn it on with its button and check that its cable goes to the same router as this PC.", "Skús Zobudiť. Ak to nepomôže, zapni ho tlačidlom a skontroluj, či jeho kábel vedie do toho istého routera ako tento PC.")}<br>`;
}

/** What the other PC has done here instead of this one while someone played. */
function helped() {
  const t = S.me.taken;
  if (!t?.count) return;
  const work = t.ms < 90000 ? `${Math.max(1, Math.round(t.ms / 1000))} s` : `${Math.round(t.ms / 60000)} min`;
  return html`<p class="soft small">${S.me.playing ? L("Taken over from this PC during this game", "Pri tejto hre zobral tomuto PC") : L("Taken over from this PC during the last game", "Pri poslednej hre zobral tomuto PC")}: ${t.count}× ${L(`work, ${work}`, `prácu, ${work}`)}</p>`;
}

/** Windows can save energy on the charger too, and then a game gets less of it. */
function saver() {
  if (!S.me.saving) return;
  return html`<p class="soft small">${L("Energy saver is on although this PC is plugged in, and it may slow games down. To turn it off, click the battery icon at the bottom right.", "Šetrič energie je zapnutý, aj keď je tento PC v nabíjačke, a môže spomaliť hry. Vypneš ho po kliknutí na ikonu batérie vpravo dole.")}</p>`;
}

/** What a silent PC is just getting from here. Nobody has to do anything about it. */
function bringing(p) {
  const s = p.step;
  if (!s) return;
  const what = { update: L("the new UltraSync", "novú verziu UltraSyncu"), node: "Node", git: "Git", claude: "Claude Code" }[s.what] ?? s.what;
  if (s.error) return html`<div class="note warn"><div class="grow"><h3>${L(`${p.name} could not get ${what}`, `Na ${p.name} sa nepodarilo dostať ${what}`)}</h3><p class="small">${explain(s.error)} ${L("It is tried again in a few minutes.", "O pár minút sa to skúsi znova.")}</p></div></div>`;
  return html`<div class="stack small"><div class="row"><span class="grow">${L(`Bringing ${what} to ${p.name}`, `Prenášam na ${p.name}: ${what}`)}</span><span class="soft num">${s.total > 0 && `${size(s.done)} / ${size(s.total)}`}</span></div>${bar((100 * s.done) / (s.total || 1))}</div>`;
}

function sending() {
  const list = S.transfers.filter((t) => open(t)).concat(S.transfers.filter((t) => !open(t)).slice(0, 3));
  return html`<section><div class="head"><h2>${L("Send files", "Poslať súbory")}</h2>${S.transfers.some((t) => !open(t)) && html`<button class="btn plain" ${act("transfers_clear")}>${L("Clear the list", "Vyčistiť zoznam")}</button>`}<button class="btn plain" ${act("inbox_open")}>${L("Received files", "Prijaté súbory")}</button></div>
    <div class="card"><div class="drop"><p class="grow">${L("Drag files or folders anywhere into this window", "Pretiahni súbory alebo priečinky kamkoľvek do okna")}</p>
      <div class="wrap"><button class="btn main" ${act("send_pick")}>${L("Choose files", "Vybrať súbory")}</button><button class="btn" ${act("send_pick_folder")}>${L("Choose a folder", "Vybrať priečinok")}</button></div></div>
      ${list.length > 0 && html`<div class="rows after">${list.map(transfer)}</div>`}</div></section>`;
}
const open = (x) => x.state === "running" || x.state === "waiting";

function transfer(t) {
  const running = t.state === "running";
  const s = t.state === "waiting" ? state("work", L(`Waits for ${t.peer}`, `Čaká na ${t.peer}`))
    : running ? state("work", t.total ? `${size(t.bytes)} / ${size(t.total)}` : L("Preparing", "Pripravujem"))
    : t.state === "done" ? state("ok", t.incoming ? L("Received", "Prijaté") : L("Sent", "Odoslané"))
    : t.state === "cancelled" ? state("", L("Cancelled", "Zrušené")) : state("bad", L("Failed", "Nepodarilo sa"));
  const what = [t.incoming ? L(`from ${t.peer}`, `z ${t.peer}`) : L(`to ${t.peer}`, `na ${t.peer}`), t.files > 0 && `${files(t.files)}, ${size(t.total)}`, ago(t.started)].filter(Boolean).join(", ");
  return html`<div class="stack" data-key="t${t.id}"><div class="row"><div class="grow"><h3 class="cut" title="${t.name}">${t.name}</h3><p class="soft small cut">${what}</p></div>${s}
    ${open(t) ? html`<button class="btn" ${act("transfer_cancel", { id: t.id })}>${L("Cancel", "Zrušiť")}</button>` : t.path && html`<button class="btn" ${act("open", { path: t.path })}>${L("Show", "Zobraziť")}</button>`}</div>
    ${running && bar((100 * t.bytes) / t.total)}${t.state === "failed" && html`<p class="small state bad">${explain(t.error)}</p>`}</div>`;
}

function folders() {
  return html`<section><div class="head"><h2>${L("Shared folders", "Spoločné priečinky")}</h2>${S.folders.length > 0 && html`<button class="btn" ${act("dialog_folder")}>${L("Share a folder", "Zdieľať priečinok")}</button>`}</div>
    <div class="card rows">${S.folders.length === 0 ? html`<div class="row"><p class="grow">${L("Choose a folder and it will be the same on both PCs. Deleted and replaced files can be brought back for 30 days.", "Vyber priečinok a bude rovnaký na oboch PC. Zmazané a prepísané súbory sa dajú 30 dní vrátiť.")}</p><button class="btn main" ${act("dialog_folder")}>${L("Share a folder", "Zdieľať priečinok")}</button></div>`
      : S.folders.map((f) => {
        const p = f.progress;
        return html`<div class="stack" data-key="f${f.id}"><div class="row"><div class="grow"><h3 class="cut">${f.name}</h3><p class="soft small cut" title="${f.path}">${files(f.files)}, ${size(f.bytes)}</p></div>${state(...folderState(f))}
          <button class="btn" ${act("open", { path: f.path })}>${L("Open", "Otvoriť")}</button><button class="btn" ${act("folder_detail", { id: f.id })}>${L("Options", "Možnosti")}</button></div>
          ${p.phase === "transferring" && bar((100 * p.bytes) / (p.bytes_total || 1))}</div>`;
      })}</div></section>`;
}

function running() {
  const p = other(), f = ui.form, name = p.name, list = S.tasks.filter((t) => !t.shift);
  if (p.online && p.stats && !p.stats.helper && !list.length)
    return html`<section><h2>${L("Let the other PC work", "Nechať pracovať druhý PC")}</h2><div class="card pad"><p>${L(`Builds, tests and other commands can run on ${name}. Turn it on there: Settings, “This PC helps”.`, `Preklad kódu, testy a iné príkazy môžu bežať na ${name}. Zapni to tam: Nastavenia, „Tento PC pomáha“.`)}</p></div></section>`;
  return html`<section><h2>${L(`Run on ${name}`, `Spustiť na ${name}`)}</h2>
    <div class="card"><div class="pad stack"><div class="run">
        <label class="field">${L("Project folder", "Priečinok projektu")}<span class="row tight"><input type="text" data-f="dir" value="${f.dir ?? S.recent[0]?.[0] ?? ""}" placeholder="D:\\projekt" spellcheck="false"><button class="btn" ${act("run_pick")}>${L("Choose", "Vybrať")}</button></span></label>
        <label class="field">${L("Command", "Príkaz")}<span class="row tight"><input type="text" class="mono" data-f="command" value="${f.command ?? ""}" placeholder="npm test" spellcheck="false" data-enter="run_start"><button class="btn main" ${act("run_start")}>${L("Run", "Spustiť")}</button></span></label></div>
      ${S.recent.length > 0 && html`<div class="wrap">${S.recent.map(([dir, command]) => html`<button class="chip" title="${dir}" ${act("run", { dir, command })}><span class="mono cut">${command}</span><span class="soft cut">${base(dir)}</span></button>`)}</div>`}
      ${!list.length && html`<p class="soft small">${L("The folder is copied there and changed files come back by themselves. You can turn this PC off meanwhile.", "Priečinok sa tam skopíruje a zmenené súbory sa vrátia samy. Tento PC môžeš medzitým vypnúť.")}</p>`}</div>
      ${list.length > 0 && html`<div class="rows after">${list.map(task)}</div>`}</div></section>`;
}

/* ---------- work for Claude Code on the other PC ---------- */

const time = (ms) => new Date(ms).toLocaleTimeString(S.lang, { hour: "numeric", minute: "2-digit" });
/** The few signs of Markdown that matter, the rest stays as it was written. */
const marked = (text) => new Raw(esc(text).replace(/`([^`\n]+)`/g, '<span class="mono">$1</span>').replace(/\*\*([^*\n]+)\*\*/g, "<b>$1</b>").replace(/^#+ +(.+)$/gm, "<b>$1</b>").replace(/^(\s*)[-*] /gm, "$1• "));

/** May this PC be closed? Only once everything is there and Claude has answered. */
function departure() {
  const work = S.tasks.filter(open), p = other();
  if (!work.some((t) => t.shift)) return;
  const handed = work.every((t) => t.handed), answers = S.tasks.some((t) => t.shift?.answers && (open(t) || S.now - t.ended < 600000));
  if (handed && answers && p.online)
    return html`<div class="note tint" data-key="leave"><div class="grow"><h3>${L("You can close this PC", "Laptop môžeš zavrieť")}</h3><p class="small">${L(`Claude is working on ${p.name}. The result comes when you open this PC again.`, `Claude pracuje na ${p.name}. Výsledok príde, keď laptop znova otvoríš.`)}</p></div></div>`;
  if (handed && !p.online) return;
  return html`<div class="note warn" data-key="leave"><div class="grow"><h3>${L("Do not close this PC yet", "Laptop ešte nezatváraj")}</h3><p class="small">${
    !p.online ? L(`${p.name} is off. The work is handed over once it is on.`, `${p.name} je vypnutý. Práca sa odovzdá, keď sa zapne.`)
    : !handed ? L("The work is just being handed over.", "Práca sa práve odovzdáva.") : L("Waiting for the first answer of Claude.", "Čakám, kým sa Claude prvýkrát ozve.")}</p></div></div>`;
}

function night() {
  const p = other(), list = S.tasks.filter((t) => t.shift);
  if (p.online && p.stats && !p.stats.helper && !list.length) return;
  const start = (main) => html`<button class="btn${main ? " main" : ""}" ${act("shift_new")}>${L("Hand work over", "Odovzdať prácu")}</button>`;
  return html`<section><div class="head"><h2>${L("Night shift", "Nočná zmena")}</h2>${list.length > 0 && start()}</div>${departure()}
    <div class="card rows">${list.length ? list.map(shift) : html`<div class="row"><p class="grow">${L(`Claude goes on with your work on ${p.name}, also when this PC is closed. The result comes back as a new branch, so nothing of yours is overwritten.`, `Claude bude pokračovať v tvojej práci na ${p.name}, aj keď laptop zavrieš. Výsledok príde ako nová vetva, takže sa nič tvoje neprepíše.`)}</p>${start(true)}</div>`}</div></section>`;
}

function shiftState(t) {
  const s = t.shift, r = s.back?.report;
  if (open(t)) {
    if (t.stopping) return ["work", L("Stopping", "Zastavujem")];
    if (!t.handed) return ["work", t.state === "waiting" ? L("Waits for the other PC", "Čaká na druhý PC") : L("Handing over", "Odovzdávam")];
    if (t.state === "waiting") return ["", L("No connection", "Bez spojenia")];
    return ["work", s.ending ? L("Finishing", "Končí") : s.answers ? L("Claude is working", "Claude pracuje") : t.last ? L("Preparing", "Pripravuje sa") : L("In the queue", "Čaká v rade")];
  }
  if (s.adopted) return ["ok", L("Taken over", "Prevzaté")];
  if (t.state === "stopped") return ["", L("Cancelled", "Zrušené")];
  if (!r) return ["bad", L("Failed", "Nepodarilo sa")];
  return { done: ["ok", L("Finished", "Hotovo")], stopped: ["", L("Ended early", "Ukončené skôr")], failed: ["bad", L("Not finished", "Nedokončené")] }[r.ended];
}

function shift(t) {
  const s = t.shift, b = s.back, changed = b?.branches.length > 0, until = s.request.until;
  const b1 = (name, text, kind = "") => html`<button class="btn ${kind}" ${act(name, { id: t.id })}>${text}</button>`;
  return html`<div class="stack" data-key="k${t.id}"><div class="row"><div class="grow"><h3 class="cut" title="${t.line}">${t.line}</h3>
    <p class="soft small cut">${base(t.dir)}${open(t) ? until && L(`, until ${time(until)}`, `, do ${time(until)}`) : `, ${ago(t.ended)}`}${open(t) && t.last && html` · <span class="mono">${t.last}</span>`}</p></div>${state(...shiftState(t))}
    ${open(t) && html`${b1("task_open", L("Output", "Výpis"))}${!t.stopping && (s.answers && t.state === "running" ? b1("task_finish", L("End now", "Ukončiť teraz")) : b1("task_stop", L("Cancel", "Zrušiť")))}`}</div>
    ${t.error && html`<p class="small state bad wide">${explain(t.error)}</p>`}
    ${held(t)}
    ${b?.report.said && html`<div class="said" tabindex="0" role="region" aria-label="${L("Last message of Claude", "Posledná správa od Clauda")}">${marked(b.report.said)}</div>`}
    ${b && html`<p class="small soft">${changed ? html`${L("Changed:", "Zmenené:")} ${files(b.report.outcome.files)}, ${L("branch", "vetva")} <span class="mono">${b.branches[0]}</span>` : explain("NO_CHANGES")}</p>`}
    ${!open(t) && html`<div class="wrap">${b?.session && b1("shift_continue", L("Continue with Claude", "Pokračovať s Claudom"), "main")}
      ${changed && b1("shift_changes", L("Show changes", "Ukázať zmeny"))}${changed && !s.adopted && b1("shift_adopt", L("Take over", "Prevziať"))}
      ${!changed && (!b || b.report.ended === "failed") && b1("task_again", L("Again", "Znova"))}
      ${changed && !s.adopted ? b1("shift_discard_ask", L("Throw away", "Zahodiť"), "bad") : b1(changed ? "shift_discard" : "task_forget", L("Done", "Vybavené"), "plain")}</div>`}</div>`;
}

function taskState(t) {
  if (t.state === "waiting") return ["work", t.stopping ? L("Stops once that PC is on", "Zastaví sa, keď sa PC zapne") : L("Waits for the other PC", "Čaká na druhý PC")];
  if (t.stopping && t.state === "running") return ["work", L("Stopping", "Zastavujem")];
  if (t.state === "failed") return ["bad", t.code != null ? L(`Failed, code ${t.code}`, `Zlyhalo, kód ${t.code}`) : L("Failed", "Nepodarilo sa")];
  return { running: ["work", L("Running", "Beží")], done: ["ok", L("Finished", "Hotovo")], stopped: ["", L("Stopped", "Zastavené")] }[t.state];
}
function task(t) {
  return html`<div class="stack" data-key="k${t.id}"><div class="row"><div class="grow"><h3 class="cut mono" title="${t.line}">${t.line}</h3>
    <p class="soft small cut">${base(t.dir)}, ${t.ended ? ago(t.ended) : span((S.now - t.created) / 1000)}${t.last && html` · <span class="mono">${t.last}</span>`}</p></div>${state(...taskState(t))}
    <button class="btn" ${act("task_open", { id: t.id })}>${L("Output", "Výpis")}</button>
    ${open(t) ? !t.stopping && html`<button class="btn" ${act("task_stop", { id: t.id })}>${L("Stop", "Zastaviť")}</button>` : html`<button class="btn" ${act("task_again", { id: t.id })}>${L("Again", "Znova")}</button><button class="btn plain" ${act("task_forget", { id: t.id })}>${L("Remove", "Odstrániť")}</button>`}</div>
    ${t.error && html`<p class="small state bad wide">${explain(t.error)}</p>`}${held(t)}</div>`;
}
/** Files that stayed here. Whether they may go is decided once per project. */
const held = (t) => t.left_out.length > 0 && html`<div class="row"><p class="small state warn wide">${L("Not sent, because it looks like a password:", "Neposlalo sa, lebo to vyzerá ako heslo:")} ${t.left_out.join(", ")}</p>${!open(t) && html`<button class="btn plain small" ${act("secrets_ask", { dir: t.dir, names: t.left_out })}>${L("Allow", "Povoliť")}</button>`}</div>`;

/* ---------- projects that the other PC looks after ---------- */

const INSTALL = "npm ci";
const stepName = (line) => (line === INSTALL ? L("Installing packages", "Inštalácia balíkov") : line.replace(/^npm run /, ""));
const failedSteps = (r) => (r.checked?.steps ?? []).filter((s) => s.code);

function reviewState(r) {
  const p = other(), c = r.checked;
  if (r.running) {
    if (!r.running.handed) return ["work", p.online ? L("Handing over", "Odovzdávam") : L(`Waits for ${p.name}`, `Čaká na ${p.name}`)];
    return ["work", p.online ? L("Being checked", "Kontroluje sa") : L("No connection", "Bez spojenia")];
  }
  if (!r.steps.some((s) => s.on)) return ["", L("Only the backup", "Iba záloha")];
  if (!c) return ["", r.auto ? L("Waits until you finish", "Čaká, kým dorobíš") : L("Not checked yet", "Ešte neskontrolované")];
  if (failedSteps(r).length) return ["bad", L("Something failed", "Niečo zlyhalo")];
  return c.old ? ["", L("It was fine, changed since", "Bolo v poriadku, odvtedy zmenené")] : ["ok", L("All fine", "Všetko v poriadku")];
}

function backupLine(r) {
  const p = other(), b = r.backed;
  if (!r.backup) return;
  const names = r.backup_error?.split("SECRET_IN_GIT: ")[1];
  if (r.backup_error) return html`<div class="row"><p class="small state bad wide">${L("Backup:", "Záloha:")} ${explain(r.backup_error)}</p>${names && html`<button class="btn plain small" ${act("secrets_ask", { dir: r.dir, names: names.split(", ") })}>${L("Allow", "Povoliť")}</button>`}</div>`;
  if (!b) return html`<p class="small soft">${L("The backup is just being made.", "Záloha sa práve robí.")}</p>`;
  return html`<p class="small ${b.there ? "soft" : "state warn wide"}">${b.there ? L(`The backup with git is on ${p.name}, last change ${ago(b.at)}.`, `Záloha s gitom je na ${p.name}, posledná zmena ${ago(b.at)}.`) : L(`The backup has not reached ${p.name} yet.`, `Záloha ešte nie je na ${p.name}.`)}${b.left_out.length > 0 && L(` Left out: ${b.left_out.join(", ")}.`, ` Vynechané: ${b.left_out.join(", ")}.`)}</p>`;
}

function reviewed(r) {
  const p = other(), c = r.checked, bad = failedSteps(r).length > 0, claude = p.stats?.claude || !silent(p);
  const chip = (s, i) => html`<button class="chip" ${act("review_open", { dir: r.dir, step: i })}><span class="state ${s.code == null ? "" : s.code ? "bad" : "ok"}">${stepName(s.line)}</span></button>`;
  return html`<div class="stack" data-key="r${r.dir}"><div class="row"><div class="grow"><h3 class="cut" title="${r.dir}">${base(r.dir)}</h3>
      <p class="soft small cut">${r.running?.handed ? L("You can close this PC.", "Laptop môžeš zavrieť.") : c ? L(`Checked ${ago(c.at)}`, `Skontrolované ${ago(c.at)}`) : r.auto ? L("The check starts after 10 minutes without a change.", "Kontrola začne po 10 minútach bez zmeny.") : r.dir}</p></div>${state(...reviewState(r))}
      ${!r.running && r.steps.some((s) => s.on) && html`<button class="btn" ${act("review_check", { dir: r.dir })}>${L("Check now", "Skontrolovať teraz")}</button>`}
      <button class="btn plain" ${act("review_options", { dir: r.dir })}>${L("Options", "Možnosti")}</button></div>
    ${c && html`<div class="wrap">${c.steps.map(chip)}${bad && !r.running && (claude ? html`<button class="btn main" ${act("review_fix_ask", { dir: r.dir })}>${L("Repair with Claude", "Opraviť cez Clauda")}</button>` : html`<button class="btn" ${act("page", { page: "settings" })}>${L("Log Claude in for repairs", "Prihlásiť Clauda na opravy")}</button>`)}</div>`}
    ${bad && c.left_out.length > 0 && html`<p class="small state warn wide">${L("These files were missing there, so a build can fail only because of them:", "Tieto súbory tam chýbali, build preto mohol zlyhať iba kvôli nim:")} ${c.left_out.join(", ")}</p>`}
    ${c?.steps.some((s) => s.slow) && html`<p class="small state warn wide">${L(`Some test ran out of time. ${p.name} is slower, so it may not be a mistake.`, `Niektorému testu vypršal čas. ${p.name} je pomalší, takže to nemusí byť chyba.`)}</p>`}
    ${r.error && html`<p class="small state warn wide">${explain(r.error)}</p>`}${backupLine(r)}</div>`;
}

function review() {
  const p = other(), list = S.review;
  if (p.stats && !p.stats.helper && !list.length) return;
  const add = (main) => html`<button class="btn${main ? " main" : ""}" ${act("review_pick")}>${L("Add a project", "Pridať projekt")}</button>`;
  return html`<section><div class="head"><h2>${L("Big check", "Veľká kontrola")}</h2>${list.length > 0 && add()}</div>
    <div class="card rows">${list.length ? list.map(reviewed) : html`<div class="row"><p class="grow">${L(`When you finish working on a project, ${p.name} runs its tests and build, and keeps a backup with its git history.`, `Keď dorobíš na projekte, ${p.name} spustí jeho testy a build a drží jeho zálohu aj s históriou gitu.`)}</p>${add(true)}</div>`}</div></section>`;
}

/* ---------- pages ---------- */

const pages = {
  home: () => (S.peers.length ? html`${attention()}${S.peers.map(link)}${night()}${review()}${sending()}${folders()}${running()}` : welcome()),

  settings() {
    const m = S.me, u = ui.update, c = ui.checks;
    return html`<h1>${L("Settings", "Nastavenia")}</h1>
      <section><h2>${L("This PC", "Tento PC")}</h2><div class="card rows">
        <label class="row"><b class="grow">${L("Name", "Názov")}</b><input type="text" class="short" data-f="name" value="${ui.form.name ?? m.name}" data-enter="name_save">${ui.form.name != null && ui.form.name !== m.name && html`<button class="btn main" ${act("name_save")}>${L("Save", "Uložiť")}</button>`}</label>
        ${toggle(L("This PC helps", "Tento PC pomáha"), L("The other PC may run commands here, and turn this one off or restart it. It does not fall asleep and starts UltraSync with Windows.", "Druhý PC tu môže spúšťať príkazy a tento PC vypnúť alebo reštartovať. Sám sa neuspí a UltraSync spustí s Windowsom."), m.helper, "helper")}
        ${toggle(L("Start with Windows", "Spúšťať s Windowsom"), L("Quietly, only as an icon next to the clock.", "Potichu, iba ako ikona pri hodinách."), m.autostart, "set_autostart")}
        ${toggle(L("Shared clipboard", "Spoločná schránka"), L("Copy text or a picture on one PC, paste it on the other. Turn it on on both. Passwords are left out if the password manager marks them.", "Text alebo obrázok skopíruješ na jednom PC a vložíš na druhom. Zapni ju na oboch. Heslá sa neposielajú, ak ich správca hesiel označí."), m.clipboard, "set_clipboard")}
        ${toggle(L("Give way to games", "Dať prednosť hrám"), L("While you play, the other PC does all the checks it can, and programming tools here run only when the game leaves room, and give memory back when it runs out. Claude Code hears that you play. Browsers and voice chat stay as they are.", "Kým hráš, druhý PC robí všetky kontroly, ktoré vie, a programátorské nástroje tu bežia, iba keď hra nechá miesto, a keď dochádza pamäť, uvoľnia ju. Claude sa dozvie, že hráš. Prehliadač a hlasový čet ostanú, ako sú."), m.games, "set_games")}
        ${toggle(L("Send with the right mouse button", "Posielať pravým tlačidlom"), L("In Explorer, right click a file, then Send to, Other PC. In Windows 11 it is under Show more options.", "V Prieskumníkovi klikni pravým na súbor, potom Odoslať a Druhý PC. Vo Windows 11 je to pod Zobraziť ďalšie možnosti."), m.send_to, "set_send_to")}
        <div class="row"><div class="grow"><h3>${L("Folder for received files", "Priečinok pre prijaté súbory")}</h3><p class="soft small cut" title="${m.inbox}">${m.inbox}</p></div><button class="btn" ${act("inbox_change")}>${L("Change", "Zmeniť")}</button></div>
        ${S.peers.some(silent) && toggle(L("Wake the silent PC up together with this one", "Budiť tichý PC spolu s týmto"), L("When this PC starts or wakes up. It falls asleep again by itself.", "Keď sa tento PC zapne alebo zobudí. Zaspí potom sám."), m.wake, "set_wake")}
        ${m.secrets_from.map((dir) => html`<div class="row"><div class="grow"><h3>${L("Passwords may leave the project", "Heslá smú odísť z projektu")} ${base(dir)}</h3><p class="soft small cut" title="${dir}">${dir}</p></div><button class="btn bad" ${act("secrets", { dir, allow: false })}>${L("Forbid", "Zakázať")}</button></div>`)}
      </div></section>
      <section><div class="head"><h2>${L("Connection", "Spojenie")}</h2><button class="btn" ${act("pair_more")}>${L("Pair a PC", "Spárovať PC")}</button></div><div class="card rows">
        ${S.peers.map((p) => html`<div class="row"><div class="grow"><h3 class="cut">${p.name}</h3><p class="soft small mono cut">${p.addr}</p></div>${p.online ? state("ok", L("Connected", "Pripojený")) : state("", L("Off", "Vypnutý"))}<button class="btn bad" ${act("unpair_ask", { peer: p.id })}>${L("Remove", "Odstrániť")}</button></div>`)}
        <div class="row"><div class="grow"><h3>${L("Windows Firewall", "Windows Firewall")}</h3><p class="soft small">${m.firewall ? L("Only PCs on your network can connect, and only paired ones are let in.", "Pripojiť sa môžu len PC v tvojej sieti a dnu sa dostanú iba spárované.") : L("It is enough to allow it on one of the two PCs, best on the one that is always on.", "Stačí to povoliť na jednom z dvoch PC, najlepšie na tom, ktorý býva zapnutý.")}</p></div>${m.firewall ? state("ok", L("Allowed", "Povolené")) : html`<button class="btn main" ${act("firewall")}>${L("Allow", "Povoliť")}</button>`}</div>
        <div class="stack"><div class="row"><div class="grow"><h3>${L("Check the connection", "Skontrolovať spojenie")}</h3><p class="soft small">${L("Measures the speed and finds a slow cable or a public network.", "Zmeria rýchlosť a nájde pomalý kábel alebo verejnú sieť.")}</p></div><button class="btn" ${act("check")}${ui.checking ? new Raw(" disabled") : ""}>${ui.checking ? L("Checking…", "Kontrolujem…") : L("Check", "Skontrolovať")}</button></div>
          ${c && html`<div class="stack small">${c.speed && html`<p><b class="num">${num(c.speed.mbps)} Mbit/s</b> ${L("between the PCs, answer in", "medzi PC, odozva")} <span class="num">${c.speed.ms} ms</span></p>`}${c.lines.map((l) => html`<span class="soft">${l}</span>`)}${c.problems.length ? c.problems.map((l) => html`<span class="state warn wide">${l}</span>`) : state("ok", L("No problems found", "Žiadny problém sa nenašiel"))}</div>`}</div>
      </div></section>
      ${S.peers.filter((p) => p.stats?.helper).map(login)}
      ${S.peers.length > 0 && !S.peers.some(silent) && html`<section><h2>${L("Silent PC", "Tichý pomocník")}</h2><div class="card rows"><div class="row"><p class="grow">${L("If nobody uses this PC any more, it can work only for the other one: without a keyboard and without logging in.", "Ak už pri tomto PC nikto nesedí, môže pracovať iba pre ten druhý: bez klávesnice a bez prihlasovania.")}</p><button class="btn" ${act("silent_ask")}>${L("Turn this PC into a silent one", "Urobiť z tohto PC tichého pomocníka")}</button></div></div></section>`}
      <section><h2>UltraSync ${S.version}</h2><div class="card rows">
        <div class="row"><p class="grow">${u ? (u.tag ? L(`${u.tag} is installed. Restart UltraSync, and update the other PC too.`, `${u.tag} je nainštalovaná. Reštartuj UltraSync a aktualizuj aj druhý PC.`) : L("This is the newest version.", "Toto je najnovšia verzia.")) : L("Both PCs need the same version.", "Oba PC potrebujú rovnakú verziu.")}</p>
          ${u?.tag ? html`<button class="btn main" ${act("restart")}>${L("Restart UltraSync", "Reštartovať UltraSync")}</button>` : html`<button class="btn" ${act("update")}>${L("Look for updates", "Hľadať aktualizáciu")}</button>`}</div>
        <div class="row"><p class="grow">${L("When you close this window, UltraSync goes on next to the clock.", "Keď okno zavrieš, UltraSync beží ďalej pri hodinách.")}</p><button class="btn bad" ${act("quit_ask")}>${L("Quit", "Ukončiť")}</button></div>
      </div></section>`;
  },
};

/** The login for Claude Code on another PC, which nobody has to open there. */
function login(p) {
  const f = "token:" + p.id, on = p.stats.claude;
  return html`<section data-key="login-${p.id}"><h2>${L(`Claude on ${p.name}`, `Claude na ${p.name}`)}</h2><div class="card rows">
    <div class="stack"><div class="row"><p class="grow">${on ? L("Claude Code is logged in there and uses your usual limit.", "Claude Code je tam prihlásený a čerpá z tvojho bežného limitu.") : html`${L("Run", "Spusti na tomto PC")} <span class="mono">claude setup-token</span> ${L("on this PC and paste what it prints. Nobody has to log in there.", "a vlož sem, čo vypíše. Na druhom PC sa netreba prihlasovať.")}`}</p>${on ? state("ok", L("Logged in", "Prihlásený")) : ""}
      ${on && html`<button class="btn bad" ${act("login_remove", { peer: p.id })}>${L("Take it away", "Odobrať")}</button>`}</div>
      ${!on && html`<label class="row tight"><input type="password" class="grow" data-f="${f}" value="${ui.form[f] ?? ""}" placeholder="sk-ant-…" aria-label="${L("Token for Claude Code", "Token pre Claude Code")}" autocomplete="off" spellcheck="false"><button class="btn main" ${act("login_save", { peer: p.id })}${ui.form[f] && p.online ? "" : new Raw(" disabled")}>${L("Save", "Uložiť")}</button></label>`}</div></div></section>`;
}

/** The only page on a PC that works for another one. */
function silentPage() {
  const s = S.silent;
  if (s.busy) return html`<div class="stack"><h1>${s.on ? L("Making this a usual PC again", "Robím z neho zasa bežný PC") : L("Making this PC a silent one", "Robím z tohto PC tichého pomocníka")}</h1><p>${state("work", L("Windows asks for administrator rights, answer Yes. Then it takes about a minute.", "Windows si vypýta práva správcu, potvrď Áno. Potom to trvá asi minútu."))}</p></div>`;
  const failed = s.error && html`<div class="note bad"><div class="grow"><h3>${L("It did not work", "Nepodarilo sa to")}</h3><p class="small">${explain(s.error)}</p></div><button class="btn main" ${act("set_silent", { on: !s.on })}>${L("Try again", "Skúsiť znova")}</button></div>`;
  if (!s.on) return html`<h1>${S.me.name}</h1>${failed}<div><button class="btn" ${act("restart")}>${L("Leave this PC as it was", "Nechať tento PC tak, ako bol")}</button></div>`;
  return html`<div class="stack"><h1>${L("This PC is a silent helper", "Tento PC je tichý pomocník")}</h1><p class="soft">${L("It works for your other PC, also when nobody is logged in here. You control it from there, and this window may stay closed.", "Pracuje pre tvoj druhý PC, aj keď tu nikto nie je prihlásený. Ovládaš ho odtiaľ a toto okno môže ostať zavreté.")}</p></div>${failed}
    <div class="card rows"><div class="row"><div class="grow"><h3>${L("Received files", "Prijaté súbory")}</h3><p class="soft small cut" title="${S.files}">${S.files}</p></div><button class="btn" ${act("open", { path: S.files })}>${L("Open", "Otvoriť")}</button></div>
    <div class="row"><p class="grow">${L("If you want to use this PC yourself again:", "Ak chceš tento PC zasa používať sám:")}</p><button class="btn bad" ${act("usual_ask")}>${L("Make it a usual PC", "Urobiť z neho bežný PC")}</button></div></div>`;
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
    <details><summary class="soft">${L("It is not found? Enter its address", "Nenašiel sa? Zadaj jeho adresu")}</summary><div class="row under"><input type="text" class="short" data-f="ip" value="${ui.form.ip ?? ""}" placeholder="192.168.0.20" data-enter="pair_ip"><button class="btn" ${act("pair_ip")}>${L("Connect", "Spojiť")}</button></div></details></div>`;
}

function welcome() {
  const m = S.me;
  return html`<div class="stack"><h1>${L("Connect your two PCs", "Spoj svoje dva počítače")}</h1><p class="soft">${L("Shared folders, files and work, straight between them, without the cloud.", "Spoločné priečinky, súbory aj práca, priamo medzi nimi a bez cloudu.")}</p></div>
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
      <p class="soft small">${silent(who) ? L(`On ${who.name} it is kept among received files.`, `Na ${who.name} sa uloží medzi prijaté súbory.`) : L(`${who.name} must confirm and choose where to put it. If there are files in it already, they are joined and nothing is lost.`, `${who.name} to potvrdí a vyberie, kam ho dať. Ak v ňom už sú súbory, spoja sa a nič sa nestratí.`)}</p>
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
      <details><summary class="soft">${L("Left out", "Vynechané")}</summary><div class="stack under"><p class="soft small">${L("Names that are not synchronized, one per line. * stands for anything.", "Názvy, ktoré sa nesynchronizujú, jeden na riadok. * znamená čokoľvek.")}</p>
        <textarea rows="5" class="mono" data-d="skip" spellcheck="false">${d.skip ?? f.skip.join("\n")}</textarea>
        ${d.skip != null && d.skip !== f.skip.join("\n") && html`<div><button class="btn main" ${act("skip_save", { id: f.id })}>${L("Save", "Uložiť")}</button></div>`}</div></details>`;
  },
  task(d) {
    const t = S.tasks.find((t) => t.id === d.id);
    if (!t) return null;
    return html`<div class="head"><h2 class="cut mono">${t.line}</h2>${open(t) && !t.stopping && html`<button class="btn" ${act("task_stop", { id: t.id })}>${L("Stop", "Zastaviť")}</button>`}<button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div>
      <div class="row small">${state(...(t.shift ? shiftState(t) : taskState(t)))}<span class="grow"></span><span class="soft">${t.dir}</span></div>
      ${t.error && html`<p class="state bad wide">${explain(t.error)}</p>`}
      <pre class="out">${(d.lines ?? []).join("\n")}</pre>
      ${open(t) && html`<p class="soft small">${t.shift ? L("You can close this window, Claude goes on.", "Okno môžeš zavrieť, Claude pokračuje.") : L("You can close this window. The changed files come back by themselves.", "Okno môžeš zavrieť. Zmenené súbory sa vrátia samy.")}</p>`}`;
  },
  shift(d) {
    const p = other(), on = (name) => (d[name] ? new Raw(" checked") : "");
    const chosen = (d.list ?? []).some((s) => d["s:" + s.id]) || (d.fresh && d.prompt?.trim());
    return html`<h2>${L(`Hand work over to ${p.name}`, `Odovzdať prácu na ${p.name}`)}</h2>
      <div class="choice picks" role="group" aria-label="${L("Work", "Práca")}">
        ${!d.list ? html`<p class="soft">${L("Looking for your sessions…", "Hľadám tvoje relácie…")}</p>` : d.list.map((s) => html`<label data-key="${s.id}"><input type="checkbox" data-d="s:${s.id}"${on("s:" + s.id)}><span class="grow"><b class="cut line">${s.title}</b><span class="soft small">${base(s.dir)}, ${ago(s.changed)}</span></span></label>`)}
        <label data-key="fresh"><input type="checkbox" data-d="fresh"${on("fresh")}><span class="grow"><b>${L("New task", "Nová úloha")}</b><br><span class="soft small">${L("Without an earlier conversation", "Bez doterajšej konverzácie")}</span></span></label></div>
      ${d.fresh && html`<label class="field" data-key="dir">${L("Project folder", "Priečinok projektu")}<span class="row tight"><input type="text" data-d="dir" value="${d.dir ?? ""}" placeholder="D:\\projekt" spellcheck="false"><button class="btn" ${act("shift_pick")}>${L("Choose", "Vybrať")}</button></span></label>`}
      <label class="field" data-key="prompt">${d.fresh ? L("What to do", "Čo má urobiť") : L("What to do (may stay empty)", "Čo má urobiť (nemusíš vyplniť)")}<textarea rows="3" data-d="prompt" placeholder="${L("For example: finish the tests and make sure they pass.", "Napríklad: dokonči testy a skontroluj, že prechádzajú.")}">${d.prompt ?? ""}</textarea></label>
      <label class="field" data-key="until">${L("Bring back by (may stay empty)", "Vrátiť najneskôr o (nemusíš vyplniť)")}<input type="time" class="short" data-d="until" value="${d.until ?? ""}"></label>
      <details><summary class="soft">${L("Other options", "Ďalšie možnosti")}</summary><div class="stack under">
        <label class="field">${L("Model", "Model")}<select class="short" data-d="model">${[["", L("As before", "Ako doteraz")], ["opus", "Opus"], ["sonnet", "Sonnet"], ["haiku", "Haiku"]].map(([v, text]) => html`<option value="${v}"${(d.model ?? "") === v ? new Raw(" selected") : ""}>${text}</option>`)}</select></label>
</div></details>
      ${d.secret && html`<div class="note warn"><div class="grow"><h3>${base(d.secret.dir)}</h3><p class="small">${explain(d.secret.why)}</p></div><button class="btn" ${act("secret_allow")}>${L("Allow for this project", "Povoliť pre tento projekt")}</button></div>`}
      <p class="soft small">${L("Claude works alone there. What you would have to approve is refused. It uses your usual limit.", "Claude tam pracuje sám. Čo by si musel schváliť, to sa zamietne. Čerpá z tvojho bežného limitu.")}</p>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn main" ${act("shift_start")}${chosen && !d.working ? "" : new Raw(" disabled")}>${d.working ? L("Packing…", "Balím…") : L("Hand over", "Odovzdať")}</button></div>`;
  },
  step(d) {
    const r = S.review.find((r) => r.dir === d.dir), s = r?.checked?.steps[d.step];
    if (!s) return null;
    return html`<div class="head"><h2 class="cut mono">${stepName(s.line)}</h2><button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div>
      <div class="row small">${state(...(s.code == null ? ["", L("Did not run", "Nespustilo sa")] : s.code ? ["bad", L(`Failed, code ${s.code}`, `Zlyhalo, kód ${s.code}`)] : ["ok", L("Fine", "V poriadku")]))}<span class="grow"></span><span class="soft">${r.dir}</span></div>
      <pre class="out" tabindex="0">${d.lines == null ? "" : d.lines.join("\n") || L("It said nothing.", "Nič nevypísalo.")}</pre>`;
  },
  review(d) {
    const on = (name) => (d[name] ? new Raw(" checked") : "");
    const box = (name, title, text) => html`<label data-key="${name}"><input type="checkbox" data-d="${name}"${on(name)}><span class="grow"><b class="cut line">${title}</b>${text && html`<span class="soft small">${text}</span>`}</span></label>`;
    return html`<h2>${base(d.dir)}</h2>
      <div class="choice">${box("auto", L("Check by itself", "Kontrolovať samo"), L("After 10 minutes without a change", "Po 10 minútach bez zmeny"))}
        ${box("backup", L("Back up with git", "Zálohovať aj s gitom"), L("All branches and unfinished work, at most once an hour", "Všetky vetvy aj rozrobená práca, najviac raz za hodinu"))}</div>
      <h3>${L("What to run", "Čo spustiť")}</h3>
      <div class="choice picks">${d.steps.map((s, i) => box("s:" + i, html`<span class="mono">${s.line}</span>`))}
        <span class="row tight" data-key="new"><input type="text" class="mono" data-d="more" value="${d.more ?? ""}" placeholder="npm run e2e" aria-label="${L("Another command", "Ďalší príkaz")}" spellcheck="false" data-enter="review_more"><button class="btn" ${act("review_more")}>${L("Add", "Pridať")}</button></span></div>
      <div class="end"><button class="btn bad" ${act("review_remove_ask", { dir: d.dir })}>${L("Remove", "Odstrániť")}</button><span class="grow"></span><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn main" ${act("review_save")}>${L("Save", "Uložiť")}</button></div>`;
  },
  changes(d) {
    const t = S.tasks.find((t) => t.id === d.id);
    if (!t) return null;
    const kind = (l) => (/^(diff|index|---|\+\+\+|###) /.test(l) ? "file" : l[0] === "+" ? "add" : l[0] === "-" ? "del" : l.startsWith("@@") ? "at" : "");
    return html`<div class="head"><h2 class="cut">${t.line}</h2><button class="btn" ${act("close")}>${L("Close", "Zavrieť")}</button></div>
      ${d.text == null ? html`<p class="soft">${L("Reading…", "Čítam…")}</p>` : html`<pre class="out diff" tabindex="0">${d.text.split("\n").map((l) => html`<span class="${kind(l)}">${l}\n</span>`)}</pre>`}`;
  },
  confirm(d) {
    return html`<h2>${d.title}</h2><p>${d.text}</p><div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn ${d.bad ? "bad" : "main"}" ${act("confirmed")}>${d.yes}</button></div>`;
  },
  dropped(d) {
    return html`<h2>${base(d.paths[0])}</h2><p class="soft">${L("What to do with this folder?", "Čo s týmto priečinkom?")}</p>
      <div class="stack"><button class="btn main large" ${act("dropped_send")}>${L("Send a copy", "Poslať kópiu")}</button><button class="btn large" ${act("dropped_share")}>${L("Keep it the same on both PCs", "Držať ho rovnaký na oboch PC")}</button></div>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button></div>`;
  },
  power(d) {
    const p = S.peers.find((p) => p.id === d.peer);
    if (!p) return null;
    if (!p.online) return html`<h2>${L(`Wake up ${p.name}`, `Zobudiť ${p.name}`)}</h2><p>${L("Sends a signal over the network cable. It works from sleep, if “Wake on LAN” is turned on in the BIOS of that PC. A PC that was shut down usually needs its button.", "Pošle signál cez sieťový kábel. Funguje zo spánku, ak má ten PC v BIOS-e zapnuté „Wake on LAN“. Vypnutý PC treba väčšinou zapnúť tlačidlom.")}</p>
      <div class="end"><button class="btn" ${act("close")}>${L("Cancel", "Zrušiť")}</button><button class="btn main" ${act("wake", { peer: p.id })}>${L("Wake up", "Zobudiť")}</button></div>`;
    const b = (action, text) => html`<button class="btn large" ${act("power_act", { peer: p.id, action })}${p.stats?.helper ? "" : new Raw(" disabled")}>${text}</button>`;
    return html`<h2>${p.name}</h2>${!p.stats?.helper && html`<p class="state warn wide">${explain("HELPER_OFF")}</p>`}<p class="soft">${L("Restart and shutdown start after 30 seconds. Unsaved work on that PC is lost. After Shut down you may have to turn it on by hand; after Sleep it can be woken up from here.", "Reštart a vypnutie začnú po 30 sekundách. Neuložená práca na tom PC sa stratí. Po vypnutí ho možno budeš musieť zapnúť ručne, po uspaní sa dá zobudiť odtiaľto.")}</p>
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
const send = (paths) => paths?.length && go("send", { paths });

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
  dialog_folder() { ui.dialog = { type: "folder", mode: silent(other()) ? "send" : "both" }; },
  async folder_pick() {
    const p = await go("pick_folder");
    if (typeof p === "string" && ui.dialog) ui.dialog.path = p;
  },
  async folder_create() {
    const d = ui.dialog;
    if (await go("folder_add", { path: d.path.trim().replace(/^"|"$/g, ""), peer: d.peer ?? S.peers[0].id, mode: d.mode })) {
      ui.dialog = null;
    }
  },
  offer({ id }) { ui.dialog = { type: "offer", id }; },
  async offer_accept({ id }) {
    if (await go("offer_accept", { id })) ui.dialog = null;
  },
  async offer_pick({ id }) {
    const path = await go("pick_folder");
    if (typeof path === "string" && (await go("offer_accept", { id, path }))) ui.dialog = null;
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
  async send_pick() { await send(await go("pick_files")); },
  async send_pick_folder() {
    const p = await go("pick_folder");
    if (typeof p === "string") await send([p]);
  },
  async dropped_send() {
    const { paths } = ui.dialog;
    ui.dialog = null;
    await send(paths);
  },
  dropped_share() { ui.dialog = { type: "folder", mode: "both", path: ui.dialog.paths[0] }; },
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
    const dir = (ui.form.dir ?? S.recent[0]?.[0] ?? "").trim().replace(/^"|"$/g, "");
    if (!dir) return toast(L("Choose the project folder.", "Vyber priečinok projektu."), true);
    if (await actions.run({ dir, command: ui.form.command ?? "" })) ui.form.command = "";
  },
  async run(a) {
    const id = await go("run", a);
    if (id) ui.dialog = { type: "task", id, wide: true };
    return id;
  },
  async task_again({ id }) {
    const now = await go("task_again", { id });
    if (now) ui.dialog = { type: "task", id: now, wide: true };
  },
  async review_pick() {
    const dir = await go("pick_folder");
    if (typeof dir === "string" && (await go("review_add", { dir }))) actions.review_options({ dir });
  },
  review_options({ dir }) {
    const r = S.review.find((r) => r.dir === dir);
    if (!r) return;
    ui.dialog = { type: "review", dir, auto: r.auto, backup: r.backup, steps: r.steps };
    r.steps.forEach((s, i) => (ui.dialog["s:" + i] = s.on));
  },
  review_more() {
    const d = ui.dialog, line = (d.more ?? "").trim();
    if (!line) return;
    d["s:" + d.steps.length] = true;
    d.steps = [...d.steps, { line, on: true }];
    d.more = "";
  },
  async review_save() {
    const d = ui.dialog;
    actions.review_more();
    if (await go("review_set", { dir: d.dir, auto: !!d.auto, backup: !!d.backup, steps: d.steps.map((s, i) => ({ line: s.line, on: !!d["s:" + i] })) })) ui.dialog = null;
  },
  review_remove_ask({ dir }) {
    ask(L(`Remove ${base(dir)}?`, `Odstrániť ${base(dir)}?`), L("It is no longer checked and backed up. The project and the last backup stay.", "Prestane sa kontrolovať a zálohovať. Projekt aj posledná záloha ostanú."), L("Remove", "Odstrániť"), () => go("review_remove", { dir }));
  },
  async review_open({ dir, step }) {
    const d = (ui.dialog = { type: "step", dir, step, wide: true });
    d.lines = await go("review_output", { dir, step });
  },
  review_fix_ask({ dir }) {
    const names = failedSteps(S.review.find((r) => r.dir === dir)).map((s) => stepName(s.line)).join(", ");
    ask(L("Let Claude repair it?", "Má to Claude opraviť?"), L(`Claude gets the project and the output of: ${names}. The repair comes as a new branch. It uses your usual limit.`, `Claude dostane projekt a výpis z: ${names}. Oprava príde ako nová vetva. Čerpá z tvojho bežného limitu.`), L("Repair", "Opraviť"), () => go("review_fix", { dir }, L("Handed over. The result appears under Night shift.", "Odovzdané. Výsledok sa ukáže v časti Nočná zmena.")), false);
  },
  task_open({ id }) { ui.dialog = { type: "task", id, wide: true }; },
  async shift_new() {
    const d = (ui.dialog = { type: "shift", dir: S.recent[0]?.[0] });
    draw();
    d.list = (await go("sessions")) ?? [];
  },
  async shift_pick() {
    const p = await go("pick_folder");
    if (typeof p === "string" && ui.dialog) ui.dialog.dir = p;
  },
  async shift_start() {
    const d = ui.dialog, [h, m] = (d.until || "").split(":").map(Number);
    const at = new Date();
    if (d.until) at.setHours(h, m, 0, 0);
    if (d.until && at <= new Date()) at.setDate(at.getDate() + 1);
    const common = { prompt: d.prompt ?? "", model: d.model || null, until: d.until ? at.getTime() : null };
    const secret = (dir) => { if (ui.failed?.includes("SECRET_IN_GIT")) d.secret = { dir, why: ui.failed }; };
    d.working = true;
    d.secret = null;
    let refused = 0;
    // What was handed over is no longer ticked, so the rest can be tried again.
    for (const s of d.list.filter((s) => d["s:" + s.id])) {
      if (await go("handoff", { ...common, session: s.id, title: s.title })) d["s:" + s.id] = false;
      else refused++, secret(s.dir);
    }
    if (d.fresh) {
      const dir = (d.dir ?? "").trim().replace(/^"|"$/g, "");
      if (await go("handoff", { ...common, dir })) d.fresh = false;
      else refused++, secret(dir);
    }
    d.working = false;
    if (!refused && ui.dialog === d) ui.dialog = null;
  },
  async secret_allow() {
    if (await go("secrets", { dir: ui.dialog.secret.dir, allow: true })) ui.dialog.secret = null;
  },
  secrets_ask({ dir, names }) {
    ask(L(`Send passwords from “${base(dir)}”?`, `Posielať heslá z projektu „${base(dir)}“?`), L(`Files like ${names[0]} will go to the other PC from now on, and commands and Claude there can read them. You can take it back in Settings.`, `Súbory ako ${names[0]} budú odteraz odchádzať na druhý PC a príkazy aj Claude ich tam vedia prečítať. Zrušíš to v Nastaveniach.`), L("Allow", "Povoliť"), () => go("secrets", { dir, allow: true }, L("It applies from the next start.", "Platí od ďalšieho spustenia.")), false);
  },
  task_finish: ({ id }) => go("task_finish", { id }, L("It ends in a moment and sends what is done.", "O chvíľu skončí a pošle, čo je hotové.")),
  shift_continue: ({ id }) => go("shift_continue", { id }, L("Claude opens in a new window.", "Claude sa otvorí v novom okne.")),
  shift_adopt: ({ id }) => go("shift_adopt", { id }, L("The changes are in your project.", "Zmeny sú v tvojom projekte.")),
  async shift_changes({ id }) {
    const d = (ui.dialog = { type: "changes", id, wide: true });
    d.text = await go("shift_changes", { id });
    if (d.text === undefined && ui.dialog === d) ui.dialog = null;
  },
  shift_discard_ask({ id }) {
    ask(L("Throw the work away?", "Zahodiť túto prácu?"), L("The branch with the changes is deleted. The conversation with Claude stays.", "Vetva so zmenami sa zmaže. Rozhovor s Claudom ostane."), L("Throw away", "Zahodiť"), () => go("shift_discard", { id }));
  },
  async check() {
    if (ui.checking) return;
    ui.checking = true;
    draw();
    const c = await go("doctor");
    const p = S.peers.find((p) => p.online), b = c && p && (await go("bench", { peer: p.id }));
    if (c) ui.checks = { ...c, speed: b && { mbps: Math.round(Math.min(b.up_mbps, b.down_mbps)), ms: b.rtt_p50_ms.toLocaleString(S.lang, { maximumFractionDigits: 1 }) } };
    ui.checking = false;
  },
  async update() {
    const tag = await go("update");
    if (tag) ui.update = { tag: typeof tag === "string" ? tag : null };
  },
  async name_save() {
    if (await go("set_name", { name: ui.form.name ?? "" }, L("Saved.", "Uložené."))) delete ui.form.name;
  },
  helper({ on }) {
    if (!on) return go("set_helper", { on });
    ask(L("Let this PC help?", "Má tento PC pomáhať?"), L("Every paired PC will be able to run anything here under your account, for example read and delete your files. Allow it only between your own PCs.", "Každý spárovaný PC tu bude môcť pod tvojím účtom spustiť čokoľvek, napríklad čítať a mazať tvoje súbory. Povoľ to iba medzi vlastnými počítačmi."), L("Allow", "Povoliť"), () => go("set_helper", { on }), false);
  },
  silent_ask() {
    const p = other(), shared = S.folders.length > 0;
    ask(L("Turn this PC into a silent helper?", "Urobiť z tohto PC tichého pomocníka?"), html`${L(`It will only work for ${p.name}: it starts, sleeps and wakes up with it, and nobody has to log in here. Commands from there cannot get to the files on this PC. You can still use this PC and turn it back at any time.`, `Bude pracovať iba pre ${p.name}: s ním zaspí aj sa zobudí a nikto sa tu nemusí prihlasovať. Príkazy odtiaľ sa k súborom na tomto PC nedostanú. Počítač môžeš používať ďalej a kedykoľvek to vrátiť.`)}${shared && html`<br><br>${L("Shared folders and the shared clipboard end here, the files stay.", "Spoločné priečinky a schránka tu skončia, súbory ostanú.")}`}`, L("Continue", "Pokračovať"), () => go("set_silent", { on: true }), false);
  },
  usual_ask() {
    ask(L("Make this a usual PC again?", "Urobiť z neho zasa bežný PC?"), L("Work that is running here now ends. Received files stay.", "Práca, ktorá tu práve beží, sa skončí. Prijaté súbory ostanú."), L("Continue", "Pokračovať"), () => go("set_silent", { on: false }));
  },
  async login_save({ peer }) {
    const f = "token:" + peer;
    if (await go("login", { peer, token: ui.form[f] }, L("Claude can work there now.", "Claude tam už môže pracovať."))) delete ui.form[f];
  },
  login_remove: ({ peer }) => go("login", { peer, token: "" }, L("Taken away.", "Odobraté.")),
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
  if (S.pairing?.step.state === "done" && ui.dialog?.type === "pair") {
    toast(L(`Connected with ${S.pairing.step.name}.`, `Spojené s ${S.pairing.step.name}.`));
    close();
  }
  const settings = ui.page === "settings";
  const body = html`<header><b class="brand">UltraSync</b><span class="grow"></span>
    ${S.silent ? "" : settings ? html`<button class="btn" ${act("page", { page: "home" })}>${L("Back", "Späť")}</button>` : html`<button class="btn plain icon" ${act("page", { page: "settings" })}>${icon(GEAR)}${L("Settings", "Nastavenia")}</button>`}</header>
    <main><div class="page" data-key="${ui.page}">${offline ? html`<div class="note bad">${explain("OFFLINE")}</div>` : S.silent ? silentPage() : pages[ui.page]()}</div></main>`;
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

/** New output of the task whose window is open. */
async function output() {
  const d = ui.dialog;
  if (d?.type !== "task") return;
  const t = S?.tasks.find((t) => t.id === d.id);
  if (!t || (d.done && d.lines)) return;
  try {
    d.lines = await call("task_output", { id: d.id });
    d.done = !open(t);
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
  // A pasted token saves itself, because people thought that pasting was all. A shorter one may be only its first line.
  if (f?.startsWith("token:") && e.inputType === "insertFromPaste" && /^sk-ant-.{93,}$/.test(v.replace(/\s/g, ""))) run("login_save", { peer: f.slice(6) });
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
