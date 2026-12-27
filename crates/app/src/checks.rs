//! Commands that only look at a project and say what is wrong with it, such as
//! `tsc --noEmit`. Nothing depends on where they ran, so the other PC can do them
//! too, even before anyone asks.
use serde_json::Value;
use std::path::Path;

/// Programs with a word they need to only look, and words with which they do more.
const PROGRAMS: [(&str, &[&str], &[&str]); 9] = [
    ("tsc", &["--noemit"], &["-w", "--watch", "-b", "--build", "--init"]),
    ("vue-tsc", &["--noemit"], &["-w", "--watch", "-b", "--build", "--init"]),
    ("tsgo", &["--noemit"], &["-w", "--watch", "-b", "--build", "--init"]),
    ("eslint", &[], &["--fix", "--fix-dry-run", "--fix-type", "-o", "--output-file", "--init", "--stdin"]),
    ("oxlint", &[], &["--fix", "--fix-suggestions", "--fix-dangerously", "--init"]),
    ("stylelint", &[], &["--fix", "-o", "--output-file", "--stdin"]),
    ("prettier", &["--check", "-c", "--list-different", "-l"], &["--write", "-w"]),
    ("biome", &["check", "lint", "ci"], &["--write", "--fix", "--apply", "--apply-unsafe", "--unsafe"]),
    ("svelte-check", &[], &["--watch"]),
];

/// Whether one command, without anything of a shell in it, is a check.
fn only_looks(words: &[&str]) -> bool {
    let Some((program, rest)) = words.split_first() else { return false };
    let Some((_, needs, more)) = PROGRAMS.iter().find(|(name, ..)| name == program) else { return false };
    // `--fix=true` is the same as `--fix`.
    let has = |list: &[&str]| rest.iter().any(|w| list.contains(&w.split('=').next().unwrap_or_default().to_lowercase().as_str()));
    (needs.is_empty() || has(needs)) && !has(more)
}

/// Whether the text of a script consists only of checks.
fn script_only_looks(text: &str, extra: &[&str]) -> bool {
    let parts: Vec<&str> = text.split(" && ").collect();
    parts.iter().enumerate().all(|(i, part)| {
        // Anything else that a shell would understand.
        if part.contains(['|', '<', '>', '^', '%', '&', ';', '$', '`', '\n']) {
            return false;
        }
        let words = part.split_whitespace().map(|w| w.trim_matches(['"', '\'']));
        // npm puts words from its own command line behind the last part.
        only_looks(&words.chain(extra.iter().copied().filter(|_| i + 1 == parts.len())).collect::<Vec<_>>())
    })
}

/// Whether `npm` or `npx` with these words runs only checks. `dir` is where it
/// was called, and has to be the project itself.
pub fn is_check(dir: &Path, program: &str, words: &[String]) -> bool {
    // The other PC installs the same packages according to this file.
    if !dir.join("package-lock.json").is_file() {
        return false;
    }
    let words: Vec<&str> = words.iter().map(|w| w.as_str()).collect();
    match program {
        "npx" => {
            let own = words.iter().take_while(|w| ["-y", "--yes", "--no", "--no-install", "--"].contains(w)).count();
            // Without its package, npx would download some version of it.
            words.get(own).is_some_and(|p| dir.join("node_modules/.bin").join(format!("{p}.cmd")).is_file()) && only_looks(&words[own..])
        }
        "npm" => {
            let Some(("run" | "run-script", rest)) = words.split_first().map(|(w, r)| (*w, r)) else { return false };
            let end = rest.iter().position(|w| *w == "--").unwrap_or(rest.len());
            let (own, extra) = (&rest[..end], rest.get(end + 1..).unwrap_or_default());
            let named: Vec<_> = own.iter().filter(|w| !["-s", "--silent"].contains(w)).collect();
            let ([name], Some(scripts)) = (named.as_slice(), scripts(dir)) else { return false };
            let text = |name: &str| scripts.get(name).and_then(|s| s.as_str().map(String::from));
            // npm runs these around the script by itself.
            text(&format!("pre{name}")).is_none() && text(&format!("post{name}")).is_none() && text(name).is_some_and(|t| script_only_looks(&t, extra))
        }
        _ => false,
    }
}

/// Commands of a project that are worth running when nobody waits, the quick ones
/// first.
pub fn offered(dir: &Path) -> Vec<String> {
    const NAMES: [&str; 9] = ["typecheck", "type-check", "check-types", "lint", "format:check", "check", "test", "test:unit", "build"];
    let Some(scripts) = scripts(dir) else { return vec![] };
    // One that watches files would never end.
    let ends = |name: &&str| scripts.get(name).and_then(|s| s.as_str()).is_some_and(|s| !s.contains("watch") && !s.contains("no test specified"));
    NAMES.into_iter().filter(ends).map(|n| format!("npm run {n}")).collect()
}

fn scripts(dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()?.get("scripts").cloned()
}

/// What matters in an output: its lines without colors, times and order. Two runs
/// of the same check on the same files have the same.
pub fn essence(output: &str) -> Vec<String> {
    const UNITS: [&str; 7] = ["ms", "s", "sec", "seconds", "m", "min", "h"];
    let is_time = |w: &str, next: Option<&&str>| {
        let w = w.trim_matches(['(', ')', '[', ']', ',', '.', ':']);
        let unit = w.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        let next = next.map(|n| n.trim_matches(['(', ')', '[', ']', ',', '.', ':'])).unwrap_or_default();
        unit.len() < w.len() && (UNITS.contains(&unit) || unit.is_empty() && UNITS.contains(&next))
    };
    let clean = |line: &str| {
        let line = crate::tasks::plain(line);
        let words: Vec<&str> = line.split_whitespace().collect();
        let word = |(i, w): (usize, &&str)| if is_time(w, words.get(i + 1)) { "#".to_string() } else { w.to_string() };
        words.iter().enumerate().map(word).collect::<Vec<_>>().join(" ")
    };
    // npm mentions its new versions whenever it likes.
    let mut lines: Vec<_> = output.lines().map(clean).filter(|l| !l.is_empty() && !l.starts_with("npm notice")).collect();
    lines.sort();
    lines
}

/// Replaces the folder `there` by `here` in an output, however it is written.
pub fn moved(output: &str, there: &str, here: &str) -> String {
    let there = there.trim_end_matches('\\');
    if there.len() < 4 {
        return output.into();
    }
    let forms = |p: &str| [p.to_string(), p.replace('\\', "/"), p.replace('\\', "\\\\")];
    let mut out = output.to_string();
    for (from, to) in forms(there).iter().zip(forms(here.trim_end_matches('\\'))) {
        out = out.replace(from, &to);
        // Some programs write the letter of the disk small.
        let small = |s: &str| s[..1].to_lowercase() + &s[1..];
        out = out.replace(&small(from), &small(&to));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_checks_are_recognized() {
        let d = tempfile::tempdir().unwrap();
        let check = |program: &str, line: &str| is_check(d.path(), program, &line.split(' ').map(String::from).collect::<Vec<_>>());
        let scripts = r#"{ "scripts": {
            "typecheck": "tsc --noEmit", "lint": "eslint", "format:check": "prettier --check \"src/**/*.ts\"", "both": "tsc --noEmit -p . && eslint src",
            "build": "next build", "test": "vitest run", "emit": "tsc", "watch": "tsc --noEmit --watch", "fix": "eslint --fix=true", "write": "prettier --write .",
            "piped": "eslint . | more", "after": "tsc --noEmit && node deploy.js", "wrapped": "cross-env A=1 tsc --noEmit", "env": "eslint %HOME%",
            "around": "eslint .", "prearound": "node generate.js", "nested": "npm run lint", "seq": "tsc --noEmit & del x" } }"#;
        fs::write(d.path().join("package.json"), format!("\u{feff}{scripts}")).unwrap();
        assert!(!check("npm", "run lint"), "without a list of packages");
        fs::write(d.path().join("package-lock.json"), "{}").unwrap();
        for yes in ["run typecheck", "run lint", "run-script lint", "run -s lint", "run lint --silent", "run format:check", "run both", "run lint -- --max-warnings=0"] {
            assert!(check("npm", yes), "{yes}");
        }
        for no in [
            "run build", "run test", "run emit", "run watch", "run fix", "run write", "run piped", "run after", "run wrapped", "run env", "run around",
            "run nested", "run seq", "run missing", "run", "test", "install", "ci", "run lint -- --fix", "run lint -w x", "run lint typecheck",
        ] {
            assert!(!check("npm", no), "{no}");
        }
        assert!(!check("npx", "tsc --noEmit"), "it would be downloaded");
        fs::create_dir_all(d.path().join("node_modules/.bin")).unwrap();
        fs::write(d.path().join("node_modules/.bin/tsc.cmd"), "").unwrap();
        for (line, yes) in [("tsc --noEmit", true), ("--no-install tsc -p . --noEmit", true), ("tsc", false), ("-p typescript tsc --noEmit", false), ("eslint .", false), ("create-next-app", false)] {
            assert_eq!(check("npx", line), yes, "{line}");
        }
        assert!(!check("node", "x.js") && !check("npx", ""));
    }

    #[test]
    fn outputs_are_compared_without_times_and_places() {
        let here = "\u{1b}[31msrc/a.ts(3,5): error TS2322\u{1b}[0m\r\n\r\nDone in 1.25s (2 files)\nnpm notice new version\n";
        let there = "Done in 3.5 s (2 files)\nsrc/a.ts(3,5): error TS2322\n";
        assert_eq!(essence(here)[1], essence(there)[1]);
        assert_eq!(essence("took 12 ms"), essence("took 7 ms"));
        assert_ne!(essence("2 problems"), essence("3 problems"));
        assert_ne!(essence("a.ts(3,5): error"), essence("a.ts(4,5): error"));
        assert!(essence("\n \r\n").is_empty());
    }

    #[test]
    fn places_of_the_other_pc_become_ours() {
        let there = r"C:\ProgramData\UltraSync\work\ab\files";
        let out = "C:\\ProgramData\\UltraSync\\work\\ab\\files\\src\\a.ts\nc:/ProgramData/UltraSync/work/ab/files/b.ts \"C:\\\\ProgramData\\\\UltraSync\\\\work\\\\ab\\\\files\\\\c.ts\"";
        assert_eq!(moved(out, there, r"D:\Work\App"), "D:\\Work\\App\\src\\a.ts\nd:/Work/App/b.ts \"D:\\\\Work\\\\App\\\\c.ts\"");
        assert_eq!(moved("a\\b", "", "D:\\x"), "a\\b");
    }
}
