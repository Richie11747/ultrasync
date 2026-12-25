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
        .chain(winget_ffmpeg())
        .map(|d| d.join(&file))
        .find(|p| is_exe(p))
        .with_context(|| match program {
            "ffmpeg" | "ffprobe" => {
                "ffmpeg is not installed on this PC. Choose 1 in the menu, or run `winget install Gyan.FFmpeg`".to_string()
            }
            _ => format!("{program} was not found on this PC"),
        })
}

/// A fresh installation is not yet in the `PATH` of running programs.
fn winget_ffmpeg() -> Vec<PathBuf> {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return vec![] };
    let subdirs = |d: &Path| -> Vec<PathBuf> { fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect() };
    subdirs(&Path::new(&local).join("Microsoft/WinGet/Packages"))
        .iter()
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("Gyan.FFmpeg_")))
        .flat_map(|p| subdirs(p))
        .map(|p| p.join("bin"))
        .collect()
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

/// Asks the PC to use its fastest way to convert a video to H.264.
pub const FAST_H264: &str = "{fast-h264}";

/// The graphics chip's H.264 encoder, if ffmpeg can really use one here.
pub async fn hardware_encoder(ffmpeg: &Path) -> Option<&'static str> {
    static FOUND: tokio::sync::OnceCell<Option<&'static str>> = tokio::sync::OnceCell::const_new();
    *FOUND
        .get_or_init(|| async {
            for e in ["h264_nvenc", "h264_qsv", "h264_amf"] {
                let test = format!("-v error -f lavfi -i color=size=640x360:rate=30 -frames:v 10 -pix_fmt nv12 -c:v {e} -f null -");
                let status = Command::from(usync_core::job::command(ffmpeg))
                    .args(test.split(' '))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .status();
                let limit = std::time::Duration::from_secs(20);
                if matches!(tokio::time::timeout(limit, status).await, Ok(Ok(s)) if s.success()) {
                    return Some(e);
                }
            }
            None
        })
        .await
}

/// Ways to convert, fastest first. The later ones accept more kinds of video.
fn fast_h264(encoder: Option<&str>) -> Vec<Vec<String>> {
    let ffmpeg = |before: &str, video: &str| -> Vec<String> {
        format!("-v error -y {before} -i {{in}} -map 0:v:0 -map 0:a? {video} -c:a aac -b:a 192k {{out}}")
            .split_whitespace()
            .map(Into::into)
            .collect()
    };
    let mut ways = vec![];
    match encoder {
        Some("h264_qsv") => {
            let video = "-c:v h264_qsv -global_quality 22";
            ways.push(ffmpeg("-hwaccel qsv -hwaccel_output_format qsv", video));
            ways.push(ffmpeg("", &format!("-pix_fmt nv12 {video}")));
        }
        Some("h264_nvenc") => ways.push(ffmpeg("-hwaccel auto", "-pix_fmt nv12 -c:v h264_nvenc -rc vbr -cq 23 -b:v 0")),
        Some("h264_amf") => ways.push(ffmpeg("-hwaccel auto", "-pix_fmt nv12 -c:v h264_amf -rc cqp -qp_i 22 -qp_p 22")),
        _ => {}
    }
    ways.push(ffmpeg("", "-pix_fmt yuv420p -c:v libx264 -preset veryfast -crf 20"));
    ways
}

/// Runs a program with `{in}` and `{out}` in its arguments replaced. Dropping
/// the future ends the program. The error text is the end of its output.
pub async fn run(program: &Path, args: &[String], input: &Path, output: &Path, log: &Path) -> Result<()> {
    if args != [FAST_H264] {
        return run_once(program, args, input, output, log).await;
    }
    let mut result = Ok(());
    for way in fast_h264(hardware_encoder(program).await) {
        result = run_once(program, &way, input, output, log).await;
        if result.is_ok() {
            break;
        }
    }
    result
}

async fn run_once(program: &Path, args: &[String], input: &Path, output: &Path, log: &Path) -> Result<()> {
    let out = File::create(log)?;
    let args = args.iter().map(|a| {
        a.replace("{in}", &input.to_string_lossy()).replace("{out}", &output.to_string_lossy())
    });
    let status = Command::from(usync_core::job::command(program))
        .args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        // The PC stays usable while it works.
        .creation_flags(BELOW_NORMAL_PRIORITY_CLASS | usync_core::job::no_window())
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
