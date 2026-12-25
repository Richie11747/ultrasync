//! Converts one video on all PCs: cut at key frames without re-encoding,
//! convert the pieces, join them, and add the original sound.
use crate::{map, program};
use anyhow::{ensure, Context, Result};
use std::{ffi::OsStr, path::Path};
use tokio::process::Command;
use usync_core::{Home, Peer};

pub struct Options {
    pub codec: String,
    pub crf: u32,
    pub preset: String,
    /// Length of one piece in seconds.
    pub piece: u32,
}

async fn tool(name: &str, args: &[&OsStr]) -> Result<String> {
    let out = Command::from(usync_core::job::command(program::find(name)?)).args(args).kill_on_drop(true).output().await?;
    let err = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.success(), "{name} failed: {}", err.trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Converts whole videos, each on the graphics chip of the PC that takes it.
/// Returns `None` if a single video is better converted in pieces.
pub async fn fast(home: &Home, peers: &[Peer], tasks: &[map::Task]) -> Result<Option<map::Summary>> {
    let hardware = program::hardware_encoder(&program::find("ffmpeg")?).await;
    println!("Encoder here: {}", hardware.unwrap_or("none in the graphics chip, using the processor"));
    let peers = match (tasks.len(), hardware) {
        (1, None) => return Ok(None),
        // Sending it to the other PC as well would only cost time.
        (1, Some(_)) => &[],
        _ => peers,
    };
    map::run(home, peers, "ffmpeg", &[program::FAST_H264.into()], tasks).await.map(Some)
}

async fn frames(video: &Path) -> Result<u64> {
    let s = "-v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of csv=p=0";
    let mut args: Vec<&OsStr> = s.split(' ').map(OsStr::new).collect();
    args.push(video.as_os_str());
    let out = tool("ffprobe", &args).await?;
    out.lines().next().unwrap_or_default().trim_matches(',').parse().context("no video in this file")
}

pub async fn convert(home: &Home, peers: &[Peer], input: &Path, output: &Path, o: &Options) -> Result<map::Summary> {
    ensure!(input.is_file(), "{} is not a file", input.display());
    ensure!(!output.exists(), "{} already exists", output.display());
    let (input, output) = (std::path::absolute(input)?, std::path::absolute(output)?);
    let expected = frames(&input).await?;
    let dir = tempfile::Builder::new().prefix(".usync-video-").tempdir_in(output.parent().context("no output folder")?)?;
    let d = dir.path();

    println!("Cutting...");
    let mut args: Vec<&OsStr> = ["-v", "error", "-i"].map(OsStr::new).to_vec();
    args.push(input.as_os_str());
    let length = o.piece.to_string();
    args.extend(
        ["-map", "0:v:0", "-c", "copy", "-f", "segment", "-segment_time", &length, "-reset_timestamps", "1"].map(OsStr::new),
    );
    let pattern = d.join("in%05d.mkv");
    args.push(pattern.as_os_str());
    tool("ffmpeg", &args).await?;
    let mut pieces: Vec<_> = std::fs::read_dir(d)?.map(|e| e.map(|e| e.path())).collect::<Result<_, _>>()?;
    pieces.sort();

    let converted = d.join("out");
    let tasks = map::tasks(&pieces, &converted, "", "mkv")?;
    println!("Converting {} pieces...", tasks.len());
    let encode = format!(
        "-v error -i {{in}} -map 0:v:0 -fps_mode passthrough -c:v {} -crf {} -preset {} {{out}}",
        o.codec, o.crf, o.preset
    );
    let encode: Vec<String> = encode.split(' ').map(Into::into).collect();
    let summary = map::run(home, peers, "ffmpeg", &encode, &tasks).await?;

    println!("Joining...");
    let list = d.join("list.txt");
    // Names only: they are our own, while the folder could contain quotes.
    let lines: String = tasks.iter().map(|t| format!("file 'out/{}'\n", t.output.file_name().unwrap().to_string_lossy())).collect();
    std::fs::write(&list, lines)?;
    let joined = d.join(format!("joined.{}", output.extension().unwrap_or(OsStr::new("mp4")).to_string_lossy()));
    let mut args: Vec<&OsStr> = ["-v", "error", "-f", "concat", "-i"].map(OsStr::new).to_vec();
    args.extend([list.as_os_str(), OsStr::new("-i"), input.as_os_str()]);
    args.extend(["-map", "0:v", "-map", "1:a?", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k"].map(OsStr::new));
    args.push(joined.as_os_str());
    tool("ffmpeg", &args).await?;
    let got = frames(&joined).await?;
    ensure!(got == expected, "the result has {got} frames instead of {expected}, so it was not saved; this video cannot be cut cleanly");
    std::fs::rename(&joined, &output)?;
    Ok(summary)
}
