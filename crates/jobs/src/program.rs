//! Finding and running the programs that do the work.
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;
use usync_core::Home;

const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Finds a program by path, or by name in `PATH`. Never looks in the current
/// directory, where a downloaded file could pose as the program.
pub fn find(program: &str) -> Result<PathBuf> {
    let given = Path::new(program);
    if given.is_absolute() {
        ensure!(is_exe(given), "{program} is not an .exe file");
        return Ok(given.into());
    }
    ensure!(given.file_name() == Some(given.as_os_str()), "give a program name or a full path, not {program}");
    let file = if program.to_lowercase().ends_with(".exe") { program.to_string() } else { format!("{program}.exe") };
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&file))
        .find(|p| is_exe(p))
        .with_context(|| match program {
            "ffmpeg" | "ffprobe" => {
                "ffmpeg is not installed on this PC. Run `winget install Gyan.FFmpeg`, then start usync again".to_string()
            }
            _ => format!("{program} was not found on this PC"),
        })
}

fn is_exe(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        // Links made by winget and the Store cannot always be followed.
        && fs::symlink_metadata(p).is_ok_and(|m| m.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Lets paired PCs run this program here. Returns its name and path.
pub fn allow(home: &Home, program: &str) -> Result<(String, PathBuf)> {
    let path = find(program)?;
    let name = path.file_stem().context("no file name")?.to_string_lossy().to_lowercase();
    let mut config = home.config()?;
    config.programs.insert(name.clone(), path.clone());
    home.save_config(&config)?;
    Ok((name, path))
}

/// Runs a program with `{in}` and `{out}` in its arguments replaced. Dropping
/// the future ends the program. The error text is the end of its output.
pub async fn run(program: &Path, args: &[String], input: &Path, output: &Path, log: &Path) -> Result<()> {
    let out = File::create(log)?;
    let args = args.iter().map(|a| {
        a.replace("{in}", &input.to_string_lossy()).replace("{out}", &output.to_string_lossy())
    });
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        // The PC stays usable while it works.
        .creation_flags(BELOW_NORMAL_PRIORITY_CLASS)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?
        .wait()
        .await?;
    ensure!(status.success(), "{status}\n{}", tail(log));
    ensure!(output.is_file(), "the program did not create its output file\n{}", tail(log));
    Ok(())
}

fn tail(log: &Path) -> String {
    let bytes = fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(1500)..]).into_owned();
    let lines: Vec<_> = text.lines().rev().take(8).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
}
