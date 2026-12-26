// Stands in for Claude Code in tests. A file N.js next to it says what the
// N-th start does.
const fs = require("fs"), path = require("path"), here = __dirname, args = process.argv.slice(2);
const n = fs.readdirSync(here).filter(f => f.startsWith("call-")).length + 1;
const value = k => args.includes(k) ? args[args.indexOf(k) + 1] : null;
const say = o => console.log(JSON.stringify(o));
const text = t => say({ type: "assistant", parent_tool_use_id: null, message: { content: [{ type: "text", text: t }] } });
const done = (t, error = false) => say({ type: "result", subtype: "success", is_error: error, result: t });
const keep = () => {
  const id = value("--session-id") || value("--resume"), dir = path.join(process.env.CLAUDE_CONFIG_DIR, "projects", "there");
  fs.mkdirSync(dir, { recursive: true }); fs.appendFileSync(path.join(dir, id + ".jsonl"), JSON.stringify({ n }) + "\n");
};
const input = fs.readFileSync(0, "utf8");
fs.writeFileSync(path.join(here, "call-" + n), JSON.stringify({ args, input, cwd: process.cwd(), leaked: Object.keys(process.env).filter(k => /^CLAUDE_CODE_SESSION/.test(k)) }));
eval(fs.readFileSync(path.join(here, n + ".js"), "utf8"));
