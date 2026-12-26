//! The window, and the icon next to the clock. Closing the window removes it
//! from memory completely; UltraSync goes on behind the icon.
use crate::{server::browser, App};
use anyhow::{Context, Result};
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle, DisplayHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use std::{
    num::NonZeroIsize,
    path::PathBuf,
    sync::{
        atomic::{AtomicIsize, Ordering},
        Arc, Mutex,
    },
};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::windows::{IconExtWindows, WindowExtWindows},
    window::{Window, WindowBuilder},
};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};
use usync_core::lang::t;
use wry::{DragDropEvent, WebContext, WebView, WebViewBuilder};

#[derive(Clone, Debug)]
pub enum Message {
    Show,
    Quit,
    /// Perhaps in order to turn this PC into a silent one, or back.
    Restart(Option<bool>),
}

/// Requests from the server to the window.
#[derive(Clone, Default)]
pub struct Ask {
    /// `None` when the program runs without its own window.
    proxy: Option<Arc<Mutex<EventLoopProxy<Message>>>>,
    /// Owner of file dialogs, so that they open above the window.
    owner: Arc<AtomicIsize>,
    dropped: Arc<Mutex<(u64, Vec<PathBuf>)>>,
}

struct Owner(NonZeroIsize);

impl HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: Windows itself checks handles of windows that are gone.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(self.0))) })
    }
}

impl HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

impl Ask {
    fn tell(&self, m: Message) {
        if let Some(p) = &self.proxy {
            let _ = p.lock().unwrap().send_event(m);
        }
    }

    pub fn show(&self) {
        self.tell(Message::Show);
    }

    pub fn quit(&self) {
        if self.proxy.is_none() {
            std::process::exit(0);
        }
        self.tell(Message::Quit);
    }

    pub fn restart(&self, silent: Option<bool>) {
        self.tell(Message::Restart(silent));
    }

    /// Files dropped on the window, with a number that grows each time.
    pub fn dropped(&self) -> (u64, Vec<PathBuf>) {
        self.dropped.lock().unwrap().clone()
    }

    fn dialog(&self) -> rfd::FileDialog {
        let d = rfd::FileDialog::new();
        match NonZeroIsize::new(self.owner.load(Ordering::Relaxed)) {
            Some(h) => d.set_parent(&Owner(h)),
            None => d,
        }
    }

    pub async fn folder(&self) -> Option<PathBuf> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.dialog().pick_folder()).await.ok().flatten()
    }

    pub async fn files(&self) -> Vec<PathBuf> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.dialog().pick_files()).await.ok().flatten().unwrap_or_default()
    }
}

/// Must stay on the first thread of the program.
pub fn event_loop() -> (EventLoop<Message>, Ask) {
    let l = EventLoopBuilder::<Message>::with_user_event().build();
    let ask = Ask { proxy: Some(Arc::new(Mutex::new(l.create_proxy()))), ..Default::default() };
    (l, ask)
}

struct Shown {
    // Fields are dropped in this order; the page must go before its window.
    _page: WebView,
    window: Window,
}

fn show(target: &EventLoopWindowTarget<Message>, context: &mut WebContext, url: &str, ask: &Ask) -> Result<Shown> {
    let icon = tao::window::Icon::from_resource(1, None).ok();
    let window = WindowBuilder::new()
        .with_title("UltraSync")
        .with_inner_size(LogicalSize::new(940.0, 800.0))
        .with_min_inner_size(LogicalSize::new(560.0, 480.0))
        .with_window_icon(icon)
        .with_visible(false)
        .build(target)?;
    let home = url.split('#').next().unwrap_or(url).to_string();
    let dropped = ask.dropped.clone();
    let page = WebViewBuilder::new_with_web_context(context)
        .with_url(url)
        .with_navigation_handler(move |u| u.starts_with(&home))
        .with_drag_drop_handler(move |e| {
            if let DragDropEvent::Drop { paths, .. } = e {
                let mut d = dropped.lock().unwrap();
                *d = (d.0 + 1, paths);
            }
            true
        })
        .with_devtools(false)
        .build(&window)
        .context("the web view does not start")?;
    window.set_visible(true);
    window.set_focus();
    ask.owner.store(window.hwnd(), Ordering::Relaxed);
    Ok(Shown { _page: page, window })
}

fn tray(open: &MenuItem, quit: &MenuItem) -> Result<TrayIcon> {
    let menu = Menu::new();
    menu.append_items(&[open, quit])?;
    let mut b = TrayIconBuilder::new().with_tooltip("UltraSync").with_menu(Box::new(menu)).with_menu_on_left_click(false);
    if let Ok(i) = tray_icon::Icon::from_resource(1, None) {
        b = b.with_icon(i);
    }
    Ok(b.build()?)
}

/// Runs until the user quits. Does not return.
pub fn run(events: EventLoop<Message>, app: Arc<App>, ask: Ask, url: String, hidden: bool) -> ! {
    let mut context = WebContext::new(Some(app.hub.home.path().join("webview")));
    let open = MenuItem::new(t("Open UltraSync", "Otvoriť UltraSync"), true, None);
    let quit = MenuItem::new(t("Quit", "Ukončiť"), true, None);
    let tell = ask.clone();
    let (id_open, id_quit) = (open.id().clone(), quit.id().clone());
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        if e.id == id_open {
            tell.show();
        } else if e.id == id_quit {
            tell.quit();
        }
    })));
    let tell = ask.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            tell.show();
        }
    }));
    let mut icon: Option<TrayIcon> = None;
    let mut shown: Option<Shown> = None;
    if !hidden {
        ask.show();
    }
    events.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(tao::event::StartCause::Init) => {
                icon = tray(&open, &quit).inspect_err(|e| eprintln!("no icon next to the clock: {e:#}")).ok();
            }
            Event::UserEvent(Message::Show) => match &shown {
                Some(s) => {
                    s.window.set_minimized(false);
                    s.window.set_focus();
                }
                None => match show(target, &mut context, &url, &ask) {
                    Ok(s) => shown = Some(s),
                    Err(e) => {
                        // Old Windows 10 without WebView2: any browser will do.
                        eprintln!("{e:#}, using the browser");
                        if let Err(e) = browser(&url) {
                            eprintln!("{e:#}");
                        }
                    }
                },
            },
            Event::UserEvent(m @ (Message::Quit | Message::Restart(_))) => {
                shown = None;
                drop(icon.take());
                app.closing();
                if let Message::Restart(silent) = m {
                    if let Err(e) = crate::start_again(&app.hub.home, silent) {
                        eprintln!("{e:#}");
                    }
                }
                *flow = ControlFlow::Exit;
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                ask.owner.store(0, Ordering::Relaxed);
                shown = None;
            }
            _ => {}
        }
    })
}
