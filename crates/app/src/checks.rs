//! Commands that only look at a project and say what is wrong with it, such as
//! `tsc --noEmit`. Nothing depends on where they ran, so the other PC can do them
//! too, even before anyone asks.
use serde::{Deserialize, Serialize};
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

/// What another PC can do instead of this one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// It only looks at the project, and says the same everywhere.
    #[default]
    Looks,
    /// All tests of the project. Only a success of another PC counts: a slower one may
    /// just run out of time.
    Tests,
    /// Anything else, for example a build. Nobody runs it without being asked.
    Other,
}

/// Whether this runs tests with Vitest, all of them or those of some files, and
/// nothing that writes a report, ends early or waits for changes.
fn all_tests(words: &[&str]) -> bool {
    let file = |w: &str| !w.starts_with('-') && !w.contains("..") && !w.contains(':');
    matches!(words, ["vitest", "run", rest @ ..] if rest.iter().all(|w| ["--silent", "--no-color"].contains(w) || file(w)))
}

const SIGNS: [char; 10] = ['|', '<', '>', '^', '%', '&', ';', '$', '`', '\n'];

/// What the text of a script does, if it is only one of these.
fn script_kind(text: &str, extra: &[&str]) -> Option<Kind> {
    let parts: Vec<&str> = text.split(" && ").collect();
    let mut kinds = parts.iter().enumerate().map(|(i, part)| {
        // Anything else that a shell would understand.
        if part.contains(SIGNS) {
            return None;
        }
        let words = part.split_whitespace().map(|w| w.trim_matches(['"', '\'']));
        // npm puts words from its own command line behind the last part.
        kind_of(&words.chain(extra.iter().copied().filter(|_| i + 1 == parts.len())).collect::<Vec<_>>())
    });
    if let [_] = parts[..] {
        return kinds.next()?;
    }
    kinds.all(|k| k == Some(Kind::Looks)).then_some(Kind::Looks)
}

fn kind_of(words: &[&str]) -> Option<Kind> {
    if all_tests(words) { Some(Kind::Tests) } else { only_looks(words).then_some(Kind::Looks) }
}

/// What `npm` or `npx` with these words does, if another PC can do it too. `dir` is
/// where it was called, and has to be the project itself.
pub fn kind(dir: &Path, program: &str, words: &[String]) -> Option<Kind> {
    // The other PC installs the same packages according to this file.
    if !dir.join("package-lock.json").is_file() {
        return None;
    }
    let words: Vec<&str> = words.iter().map(|w| w.as_str()).collect();
    match program {
        "npx" => {
            let own = words.iter().take_while(|w| ["-y", "--yes", "--no", "--no-install", "--"].contains(w)).count();
            // Without its package, npx would download some version of it.
            words.get(own).filter(|p| dir.join("node_modules/.bin").join(format!("{p}.cmd")).is_file())?;
            kind_of(&words[own..])
        }
        "npm" => {
            let mut rest = words;
            match rest.first() {
                Some(&("run" | "run-script")) => drop(rest.remove(0)),
                Some(&("test" | "t")) => rest[0] = "test",
                _ => return None,
            }
            let end = rest.iter().position(|w| *w == "--").unwrap_or(rest.len());
            let (own, extra) = (&rest[..end], rest.get(end + 1..).unwrap_or_default());
            let named: Vec<_> = own.iter().filter(|w| !["-s", "--silent"].contains(w)).collect();
            let ([name], Some(scripts)) = (named.as_slice(), scripts(dir)) else { return None };
            let text = |name: &str| scripts.get(name).and_then(|s| s.as_str().map(String::from));
            // npm runs these around the script by itself.
            if text(&format!("pre{name}")).is_some() || text(&format!("post{name}")).is_some() {
                return None;
            }
            script_kind(&text(name)?, extra)
        }
        _ => None,
    }
}

/// The words that mean the same in the way that most people write them, so that
/// `npm test` and `npm run test` are one check.
pub fn usual(program: &str, mut words: Vec<String>) -> Vec<String> {
    if program == "npm" {
        match words.first().map(String::as_str) {
            Some("test" | "t") => drop(words.splice(..1, ["run".into(), "test".into()])),
            Some("run-script") => words[0] = "run".into(),
            _ => {}
        }
    }
    words
}

/// The same for a whole command line.
pub fn kind_of_line(dir: &Path, line: &str) -> Option<Kind> {
    // More than one command, or anything else that a shell would understand.
    if line.contains(SIGNS) {
        return None;
    }
    let words: Vec<String> = line.split_whitespace().map(String::from).collect();
    words.split_first().and_then(|(program, rest)| kind(dir, program, rest))
}

/// The program that does the work of a check, for example `eslint`. Other words for the
/// same program change what it looks at, but not whether it says the same everywhere.
pub fn tool(dir: &Path, line: &str) -> Option<String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let text = match words[..] {
        ["npx", ..] => words[1..].join(" "),
        ["npm", "run", name, ..] => scripts(dir)?.get(name)?.as_str()?.to_string(),
        _ => return None,
    };
    let first = text.split_whitespace().find(|w| !w.starts_with('-'))?;
    (!text.contains(" && ")).then(|| first.to_string())
}

/// What makes Vitest run only one half of its files. Both halves are all of them.
pub fn half(program: &str, words: &[String], n: u32) -> Vec<String> {
    let mut words = words.to_vec();
    // npm keeps for itself what comes before this.
    if program == "npm" && !words.iter().any(|w| w == "--") {
        words.push("--".into());
    }
    words.push(format!("--shard={n}/2"));
    words
}

/// The same for a whole command line.
pub fn half_of_line(line: &str, n: u32) -> String {
    let program = line.split(' ').next().unwrap_or_default();
    half(program, &line.split(' ').map(String::from).collect::<Vec<_>>(), n).join(" ")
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

/// How many files and tests have passed, been skipped and so on. The rest of what
/// tests say comes in another order each time.
pub fn counts(output: &str) -> Vec<String> {
    essence(output).into_iter().filter(|l| l.starts_with("Test Files ") || l.starts_with("Tests ")).collect()
}

/// How many files with tests there were.
pub fn files(output: &str) -> u32 {
    let total = |l: &String| l.strip_prefix("Test Files ")?.rsplit_once('(')?.1.trim_end_matches(')').parse().ok();
    counts(output).iter().find_map(total).unwrap_or(0)
}

/// The numbers of two halves as one, the way that Vitest writes them.
pub fn sum(halves: [&str; 2]) -> Option<String> {
    let mut lines = vec![];
    for name in ["Test Files", "Tests"] {
        let (mut parts, mut total) = (Vec::<(String, u32)>::new(), 0);
        for half in halves {
            let line = counts(half).into_iter().find_map(|l| l.strip_prefix(name).map(String::from))?;
            let (list, all) = line.rsplit_once('(')?;
            total += all.trim_end_matches(')').parse::<u32>().ok()?;
            for part in list.split('|') {
                let (n, what) = part.trim().split_once(' ')?;
                let n: u32 = n.parse().ok()?;
                match parts.iter_mut().find(|p| p.0 == what) {
                    Some(p) => p.1 += n,
                    None => parts.push((what.into(), n)),
                }
            }
        }
        let list: Vec<_> = parts.iter().map(|(what, n)| format!("{n} {what}")).collect();
        lines.push(format!("{name:>11}  {} ({total})", list.join(" | ")));
    }
    Some(lines.join("\n"))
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
        let kind = |program: &str, line: &str| kind(d.path(), program, &line.split(' ').map(String::from).collect::<Vec<_>>());
        let check = |program: &str, line: &str| kind(program, line) == Some(Kind::Looks);
        let scripts = r#"{ "scripts": {
            "typecheck": "tsc --noEmit", "lint": "eslint", "format:check": "prettier --check \"src/**/*.ts\"", "both": "tsc --noEmit -p . && eslint src",
            "build": "next build", "test": "vitest run", "cover": "vitest run --coverage", "tests": "tsc --noEmit && vitest run", "one": "vitest run src/a.test.ts --bail=1",
            "live": "vitest",  "emit": "tsc", "watch": "tsc --noEmit --watch", "fix": "eslint --fix=true", "write": "prettier --write .",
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
        for yes in ["test", "t", "run test", "test --silent", "test -- --silent", "test -- src/a.test.ts", "test -- a b"] {
            assert_eq!(kind("npm", yes), Some(Kind::Tests), "{yes}");
        }
        for no in ["run cover", "run tests", "run one", "run live", "test -- ../a.test.ts", "test -- C:/a.test.ts", "test -- -u", "test -- --shard=1/2", "test -- --bail=1"] {
            assert_eq!(kind("npm", no), None, "{no}");
        }
        assert_eq!(kind_of_line(d.path(), "npm run test"), Some(Kind::Tests));
        assert_eq!(kind_of_line(d.path(), "npm run test && npm run build"), None);
        assert!(!check("npx", "tsc --noEmit"), "it would be downloaded");
        let tool = |line: &str| tool(d.path(), line).unwrap_or_default();
        assert_eq!((tool("npm run lint"), tool("npx --no-install eslint src"), tool("npm run lint -- src")), ("eslint".into(), "eslint".into(), "eslint".into()));
        assert_eq!((tool("npm run both"), tool("npm run missing"), tool("node x.js")), Default::default());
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
    fn tests_are_compared_by_their_numbers() {
        let out = |time: &str| format!("\u{1b}[2m Test Files \u{1b}[22m 1 failed | 41 passed (42)\n      Tests  1 failed | 380 passed (381)\n   Duration  {time}s\n");
        assert_eq!(counts(&out("27.85")), ["Test Files 1 failed | 41 passed (42)", "Tests 1 failed | 380 passed (381)"]);
        assert_eq!(counts(&out("1")), counts(&out("2")));
        assert_eq!((files(&out("1")), files("nothing")), (42, 0));
        let other = "Test Files  20 passed | 1 skipped (21)\n Tests  99 passed (99)";
        assert_eq!(sum([&out("1"), other]).unwrap(), " Test Files  1 failed | 61 passed | 1 skipped (63)\n      Tests  1 failed | 479 passed (480)");
        assert_eq!(sum([&out("1"), "it broke"]), None);
        let half = |program: &str, line: &str| half(program, &line.split(' ').map(String::from).collect::<Vec<_>>(), 2).join(" ");
        assert_eq!((half("npm", "run test"), half("npm", "run test -- --silent"), half("npx", "vitest run")), ("run test -- --shard=2/2".into(), "run test -- --silent --shard=2/2".into(), "vitest run --shard=2/2".into()));
        let usual = |line: &str| usual("npm", line.split(' ').map(String::from).collect()).join(" ");
        assert_eq!((usual("test"), usual("t -- --silent"), usual("run-script lint"), usual("run lint")), ("run test".into(), "run test -- --silent".into(), "run lint".into(), "run lint".into()));
    }

    #[test]
    fn places_of_the_other_pc_become_ours() {
        let there = r"C:\ProgramData\UltraSync\work\ab\files";
        let out = "C:\\ProgramData\\UltraSync\\work\\ab\\files\\src\\a.ts\nc:/ProgramData/UltraSync/work/ab/files/b.ts \"C:\\\\ProgramData\\\\UltraSync\\\\work\\\\ab\\\\files\\\\c.ts\"";
        assert_eq!(moved(out, there, r"D:\Work\App"), "D:\\Work\\App\\src\\a.ts\nd:/Work/App/b.ts \"D:\\\\Work\\\\App\\\\c.ts\"");
        assert_eq!(moved("a\\b", "", "D:\\x"), "a\\b");
    }
}
