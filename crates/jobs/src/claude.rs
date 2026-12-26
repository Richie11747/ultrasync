//! Claude Code at work without anyone watching. What it does becomes plain
//! lines, which are the output of the task.
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};
use usync_core::{
    clock,
    job::{self, Group},
    lang::t,
    paths,
};

/// With this, Claude Code needs no login on this PC.
pub const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// Run by Claude Code before its first command. The file it writes to is read
/// before every command, so none of them sees the token.
pub const HIDE_TOKEN: &str = "echo 'unset CLAUDE_CODE_OAUTH_TOKEN' >> \"$CLAUDE_ENV_FILE\"";
/// Lines longer than this are cut in the output.
const WIDTH: usize = 180;

#[derive(Debug, PartialEq)]
pub enum End {
    /// Its last message.
    Done(String),
    /// `lasting` when trying again cannot help, for example without a login.
    Failed { why: String, lasting: bool },
    Stopped,
}

/// Where Claude Code keeps sessions and settings of this user.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| Some(paths::profile()?.join(".claude")))
}

/// The file of a session, whatever project it belongs to.
pub fn session_file(home: &Path, id: &str) -> Option<PathBuf> {
    let projects = fs::read_dir(home.join("projects")).ok()?;
    projects.flatten().map(|p| p.path().join(format!("{id}.jsonl"))).find(|f| f.exists())
}

/// The folder in which Claude Code keeps sessions and notes of a project.
pub fn project_folder(home: &Path, dir: &Path) -> PathBuf {
    let name: String = dir.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    home.join("projects").join(name)
}

/// Runs one prompt to its end. `stop` ends it early.
pub async fn run(dir: &Path, config: Option<&Path>, args: &[String], prompt: &str, stop: impl Future<Output = ()>, mut say: impl FnMut(&str)) -> Result<End> {
    let program = std::env::var_os("USYNC_CLAUDE").unwrap_or_else(|| "claude".into());
    let mut c = Command::from(job::command(&program));
    // Otherwise a Claude Code that started us would seem to be its parent.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CLAUDE") && name != TOKEN && name != "CLAUDE_CONFIG_DIR" && name != "CLAUDE_CODE_GIT_BASH_PATH" {
            c.env_remove(name);
        }
    }
    c.envs(config.map(|d| ("CLAUDE_CONFIG_DIR", d)))
        // Waits for the usage limit to reset instead of giving up.
        .env("CLAUDE_CODE_RETRY_WATCHDOG", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        // It keeps secrets from commands, but silently turns off the mode below.
        // `HIDE_TOKEN` does the same without that.
        .env_remove("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB")
        .args(["-p", "--output-format", "stream-json", "--verbose", "--permission-mode", "auto", "--permission-prompts", "none", "--strict-mcp-config"])
        // Only commands of Bash get the environment without the token.
        .args(["--disallowedTools", "PowerShell"])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match c.spawn() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(End::Failed { why: "CLAUDE_MISSING".into(), lasting: true }),
        r => r.context("starting Claude Code")?,
    };
    let group = Group::new()?;
    if let Some(h) = child.raw_handle() {
        let _ = group.add(h);
        // Its commands run under the same account and could find the login in its memory.
        if config.is_some() {
            job::protect(h, true)?;
        }
    }
    let mut stdin = child.stdin.take().context("no input")?;
    let mut out = BufReader::new(child.stdout.take().context("no output")?).lines();
    let mut err = child.stderr.take().context("no output")?;
    let errors = tokio::spawn(async move {
        let mut text = vec![];
        let _ = err.read_to_end(&mut text).await;
        String::from_utf8_lossy(&text).trim().to_string()
    });
    let prompt = prompt.to_string();
    tokio::spawn(async move {
        let _ = stdin.write_all(prompt.as_bytes()).await;
    });

    let root = dir.to_string_lossy().into_owned();
    let mut end = None;
    let mut last = String::new();
    let read = async {
        while let Some(line) = out.next_line().await? {
            // Anything else would be a message for people.
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            // Without this mode everything useful would be refused, and the night
            // would be lost. Claude Code falls back to another one silently.
            if event["subtype"] == "init" && event["permissionMode"].as_str().is_some_and(|m| m != "auto") {
                end = Some(End::Failed { why: "CLAUDE_NO_AUTO".into(), lasting: true });
                break;
            }
            for text in describe(&event, &root) {
                if text != last {
                    say(&text);
                    last = text;
                }
            }
            if event["type"] == "result" {
                end = Some(result(&event));
                break;
            }
        }
        anyhow::Ok(())
    };
    tokio::select! {
        r = read => r?,
        _ = stop => return Ok(End::Stopped),
    }
    // It normally ends by itself now; what it left running must not go on.
    let patience = if matches!(end, Some(End::Done(_))) { 20 } else { 0 };
    let _ = timeout(Duration::from_secs(patience), child.wait()).await;
    drop(group);
    if let Some(end) = end {
        return Ok(end);
    }
    let why = timeout(Duration::from_secs(5), errors).await.ok().and_then(Result::ok).unwrap_or_default();
    Ok(failed(if why.is_empty() { t("Claude Code ended without a result", "Claude Code skončil bez výsledku").into() } else { why }))
}

fn failed(why: String) -> End {
    if ["/login", "Invalid API key", "authenticat", "OAuth"].iter().any(|s| why.contains(s)) {
        return End::Failed { why: format!("CLAUDE_LOGIN: {why}"), lasting: true };
    }
    End::Failed { lasting: why.contains("Credit balance"), why }
}

fn result(e: &Value) -> End {
    let text = e["result"].as_str().unwrap_or_default().trim().to_string();
    if e["is_error"] != true {
        return End::Done(text);
    }
    let errors = e["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
    failed([text, errors, e["subtype"].as_str().unwrap_or("error").into()].into_iter().find(|s| !s.is_empty()).unwrap_or_default())
}

fn cut(s: &str) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= WIDTH { line } else { line.chars().take(WIDTH).chain(['…']).collect() }
}

/// Seconds or milliseconds since 1970, or text, as a time of day.
fn time_of(v: &Value) -> Option<String> {
    let n = match v.as_f64() {
        Some(n) => n,
        None => return v.as_str().map(String::from),
    };
    let at = UNIX_EPOCH + Duration::from_secs_f64(if n > 1e11 { n / 1000.0 } else { n });
    Some(clock::local_of(at)[11..16].replace('-', ":"))
}

/// What people should know about one event.
fn describe(e: &Value, root: &str) -> Vec<String> {
    match e["type"].as_str() {
        // What helpers of Claude do would only be noise.
        Some("assistant") if e["parent_tool_use_id"].is_null() => {
            let mut lines = vec![];
            for c in e["message"]["content"].as_array().into_iter().flatten() {
                match c["type"].as_str() {
                    Some("text") => lines.extend(c["text"].as_str().unwrap_or_default().trim().lines().map(String::from)),
                    Some("tool_use") => {
                        let input = &c["input"];
                        let what = ["command", "file_path", "notebook_path", "pattern", "url", "query", "description", "path", "skill"]
                            .iter()
                            .find_map(|k| input[*k].as_str())
                            .unwrap_or_default();
                        let short = what.replace(&format!("{root}\\"), "").replace(&format!("{}/", root.replace('\\', "/")), "");
                        lines.push(format!("» {} {}", c["name"].as_str().unwrap_or_default(), cut(&short)).trim_end().into());
                    }
                    _ => {}
                }
            }
            lines
        }
        Some("system") if e["subtype"] == "api_retry" => match time_of(&e["usage_limit"]["resets_at"]) {
            Some(at) => vec![format!("» {} {at}", t("The usage limit is reached, going on at", "Limit predplatného je vyčerpaný, pokračuje o"))],
            None => vec![format!("» {}", t("Claude does not answer, trying again", "Claude neodpovedá, skúša to znova"))],
        },
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_become_readable_lines() {
        let e = json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": [
            { "type": "text", "text": "First.\nSecond." },
            { "type": "tool_use", "name": "Edit", "input": { "file_path": "C:\\w\\src\\a.ts", "old_string": "x" } },
            { "type": "tool_use", "name": "Bash", "input": { "command": "cd C:/w/src &&\n  npm test", "description": "Run" } },
        ] } });
        assert_eq!(describe(&e, "C:\\w"), ["First.", "Second.", "» Edit src\\a.ts", "» Bash cd src && npm test"]);
        let mut helper = e.clone();
        helper["parent_tool_use_id"] = json!("toolu_1");
        assert!(describe(&helper, "C:\\w").is_empty());
        let limit = json!({ "type": "system", "subtype": "api_retry", "usage_limit": { "resets_at": 1766700000 } });
        assert!(describe(&limit, "")[0].contains(':'));
        assert!(describe(&json!({ "type": "user" }), "").is_empty());
    }

    #[test]
    fn a_result_tells_whether_to_try_again() {
        assert_eq!(result(&json!({ "is_error": false, "result": " ok " })), End::Done("ok".into()));
        // The subtype says success here too.
        let login = json!({ "is_error": true, "subtype": "success", "result": "Invalid API key · Please run /login" });
        let expired = json!({ "is_error": true, "subtype": "success", "result": "Failed to authenticate. API Error: 401 OAuth access token is invalid." });
        for e in [login, expired] {
            assert!(matches!(result(&e), End::Failed { lasting: true, why } if why.starts_with("CLAUDE_LOGIN")));
        }
        let net = json!({ "is_error": true, "subtype": "error_during_execution", "errors": ["connection reset"] });
        assert_eq!(result(&net), End::Failed { why: "connection reset".into(), lasting: false });
    }

    #[test]
    fn project_folders_are_named_like_in_claude_code() {
        let p = project_folder(Path::new("C:\\h"), Path::new("C:\\Users\\A b\\x.y"));
        assert_eq!(p, Path::new("C:\\h\\projects\\C--Users-A-b-x-y"));
    }
}
