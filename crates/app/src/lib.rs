//! UltraSync with a window: what people normally use.
pub mod doctor;
mod jobs;
mod server;
pub mod tools;
pub mod update;
mod window;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use usync_agent::Hub;
use usync_core::{
    config::{read_json, write_json},
    Home,
};

pub use server::App;

pub struct Options {
    /// Start only the icon next to the clock.
    pub hidden: bool,
    /// Print the address instead of opening a window.
    pub no_window: bool,
}

/// How to reach the running program. Only this user can read the file.
#[derive(Serialize, Deserialize)]
struct Running {
    port: u16,
    key: String,
}

fn running_file(home: &Home) -> PathBuf {
    home.path().join("app.json")
}

/// Asks an already running UltraSync to show its window.
fn show_running(home: &Home) -> bool {
    let Ok(Some(r)) = read_json::<Running>(&running_file(home)) else { return false };
    let ask = || -> std::io::Result<bool> {
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], r.port).into(), Duration::from_secs(1))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        let body = r#"{"do":"show"}"#;
        write!(
            s,
            "POST /api HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-UltraSync: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            r.port,
            r.key,
            body.len()
        )?;
        let mut head = [0; 12];
        s.read_exact(&mut head)?;
        Ok(&head[9..] == b"200")
    };
    ask().unwrap_or(false)
}

/// A window program has no console, so messages go to a file.
pub fn log_to_file(home: &Home) -> Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    let dir = home.path().join("logs");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("app.log");
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&file, dir.join("app.old.log"));
    }
    let f = std::fs::File::options().create(true).append(true).open(file)?;
    let h = f.into_raw_handle();
    // SAFETY: the handle stays open until the program ends.
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, h);
        SetStdHandle(STD_ERROR_HANDLE, h);
    }
    Ok(())
}

impl App {
    /// The next start must not find us any more.
    fn closing(&self) {
        let _ = std::fs::remove_file(running_file(&self.hub.home));
    }
}

/// After an update, or when the program was moved.
fn start_again() -> Result<()> {
    usync_core::job::detached(std::env::current_exe()?).args(std::env::args_os().skip(1).filter(|a| a != "--hidden")).spawn()?;
    Ok(())
}

/// Runs until the user quits. Must be called on the first thread, outside of
/// any tokio runtime.
pub fn run(home: Home, options: Options) -> Result<()> {
    if show_running(&home) {
        println!("UltraSync is already running.");
        return Ok(());
    }
    // An old computer may have only two cores.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    let (events, ask) = if options.no_window {
        (None, Default::default())
    } else {
        let (events, ask) = window::event_loop();
        (Some(events), ask)
    };
    let (app, url) = runtime.block_on(async {
        let app = App::new(Hub::new(home.clone())?, ask.clone())?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        write_json(&running_file(&home), &Running { port, key: app.key().into() })?;
        tokio::spawn(server::serve(app.clone(), listener));
        tokio::spawn(app.clone().listen());
        tokio::spawn(watch(app.clone(), ask.clone()));
        anyhow::Ok((app.clone(), format!("http://127.0.0.1:{port}/#{}", app.key())))
    })?;
    usync_core::job::stay_awake_while({
        let app = app.clone();
        move || app.wants_awake()
    });
    match events {
        Some(events) => window::run(events, app, ask, url, options.hidden),
        None => {
            println!("{url}");
            runtime.block_on(tokio::signal::ctrl_c()).context("waiting")?;
            app.closing();
            Ok(())
        }
    }
}

/// Opens the window when the other PC asks for something.
async fn watch(app: Arc<App>, ask: window::Ask) {
    let mut before = app.waiting();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = app.waiting();
        if now > before {
            ask.show();
        }
        before = now;
    }
}
