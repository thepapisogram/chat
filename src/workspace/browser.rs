//! A web page beside the chat, in a tab of its own: a dev server, a prototype
//! in the project, or any site. It's a native WKWebView laid over the window,
//! so it's shown only while its tab is and nothing of the app's own is drawn
//! over it. A script loaded into every page reports back to the app over
//! wry's IPC: console output now, and what's picked to annotate.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{
    Icon, IconName, IconNamed, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent},
    webview::WebView,
};
use super::dev_servers::{self, DevServer};
use super::served::{self, Allowed};
use std::collections::VecDeque;

/// Console lines kept per page, for the agent to read.
const CONSOLE_LINES: usize = 500;
/// The script every page gets, before its own.
const BRIDGE: &str = include_str!("browser.js");

/// What a page's script reports.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PageMessage {
    Console { level: String, text: String },
    Annotation(Annotation),
    /// Escape in the page ended annotating.
    AnnotateOff,
    /// A canvas's own annotate button started it.
    AnnotateOn,
    /// What an agent's script returned (`ok`) or threw.
    Result { id: u64, ok: bool, value: String },
    /// A change made on a canvas's board: platform or frames.
    CanvasEdit { change: crate::canvas::Edit },
    /// The address changed with no page load: a router's push, a hash.
    Moved,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize)]
pub(super) struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize)]
pub(super) struct Size {
    pub width: f64,
    pub height: f64,
}

/// An element picked in the page and what was said about it.
#[derive(Debug, Clone, PartialEq, Default, serde::Deserialize)]
pub(super) struct Annotation {
    /// The page's own number for it, to find its pin again.
    pub id: u64,
    pub comment: String,
    pub selector: String,
    pub html: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub styles: std::collections::BTreeMap<String, String>,
    /// Where a dev build says it was written.
    pub source: Option<String>,
    /// Where it is in the viewport, in CSS pixels: on a canvas, in its screen.
    pub rect: Rect,
    pub viewport: Size,
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// On a canvas: what to picture, in the board's own viewport, and how far
    /// the board is zoomed, so the picture can be taken at the screen's scale.
    #[serde(default)]
    pub crop: Option<Rect>,
    #[serde(default)]
    pub zoom: Option<f64>,
    /// On a canvas: the screen the element is in.
    #[serde(default)]
    pub screen: Option<Screen>,
}

/// A canvas screen an annotation is in.
#[derive(Debug, Clone, PartialEq, Default, serde::Deserialize)]
pub(super) struct Screen {
    /// The canvas's name.
    pub canvas: String,
    pub artboard: String,
    pub name: String,
    /// Its file, relative to the canvas folder.
    pub file: String,
}

/// An annotation the app has taken, with its picture: the `n`th in the message.
#[derive(Debug, Clone)]
pub(super) struct Note {
    pub annotation: Annotation,
    pub image: Option<PathBuf>,
    pub n: usize,
}

/// What a page asks of the workspace.
pub(super) enum BrowserEvent {
    Annotated(Note),
    OpenChat,
    /// Open the screen-size menu, its top-right corner here.
    Viewports(Point<Pixels>),
}

/// What the webview tells the app, from wry's handlers.
enum Event {
    Title(String),
    Started(String),
    Finished(String),
    Page(PageMessage),
}

/// A console line from the page.
#[derive(Clone, Debug)]
pub(super) struct ConsoleLine {
    pub level: String,
    pub text: String,
}

pub(super) struct BrowserView {
    pub webview: Entity<WebView>,
    address: Entity<InputState>,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub console: VecDeque<ConsoleLine>,
    /// The project folder paths are read against, and all its folders.
    root: Option<PathBuf>,
    roots: Vec<PathBuf>,
    /// Dev servers running in the project, offered while nothing is open.
    servers: Vec<DevServer>,
    /// The project's canvases, offered too: name, folder, and what's on them.
    canvases: Vec<CanvasEntry>,
    _scan: Task<()>,
    /// Watching the files a local page is made of, to reload it when they change.
    watcher: Option<notify::RecommendedWatcher>,
    watched: std::collections::HashSet<PathBuf>,
    _reloads: Option<Task<()>>,
    /// The size the page is laid out at.
    pub viewport: Viewport,
    /// How far WebKit scales the page down so a preset's screen fits the pane.
    zoom: f64,
    /// The room the page has in its pane, as last laid out.
    room: Rc<std::cell::Cell<(f32, f32)>>,
    /// Where the screen-size button was last drawn, for its menu to open under.
    viewport_trigger: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The platform of the canvas it shows, if it shows one: its tab's icon.
    pub canvas_platform: Option<crate::canvas::Platform>,
    /// The folders its local pages may read.
    allowed: Allowed,
    /// Picking elements to comment on.
    pub annotating: bool,
    /// Annotations added to the message being written.
    pub notes: usize,
    /// Calls waiting for the page to finish loading.
    waiting: Vec<futures::channel::oneshot::Sender<()>>,
    /// Agents' scripts running in the page, by their number.
    results: HashMap<u64, futures::channel::oneshot::Sender<(bool, String)>>,
    next_run: u64,
    /// The size it's laid out at out of sight, when it's never had a tab's.
    parked: Option<(f64, f64)>,
    /// Whether the native view is showing: it's laid over the window, so it
    /// is hidden by hand whenever its tab isn't.
    shown: bool,
    _events: Task<()>,
}

/// A screen to check a page on: laid out at its size in CSS pixels, scaled
/// down to fit the pane when the pane is smaller.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Preset {
    pub name: &'static str,
    pub width: f32,
    pub height: f32,
    pub device: Device,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Device {
    Desktop,
    Tablet,
    Phone,
}

impl Device {
    fn heading(self) -> &'static str {
        match self {
            Device::Desktop => "Desktop",
            Device::Tablet => "Tablet",
            Device::Phone => "Phone",
        }
    }
    fn glyph(self) -> Glyph {
        match self {
            Device::Desktop => Glyph::Laptop,
            Device::Tablet | Device::Phone => Glyph::Smartphone,
        }
    }
}

const fn preset(name: &'static str, width: f32, height: f32, device: Device) -> Preset {
    Preset { name, width, height, device }
}

/// The screens the toolbar offers, upright as they're usually held.
pub(super) const PRESETS: &[Preset] = &[
    preset("Full HD", 1920., 1080., Device::Desktop),
    preset("Laptop", 1440., 900., Device::Desktop),
    preset("Small laptop", 1280., 800., Device::Desktop),
    preset("iPad Pro 11″", 834., 1194., Device::Tablet),
    preset("iPad mini", 744., 1133., Device::Tablet),
    preset("iPhone 16 Pro Max", 440., 956., Device::Phone),
    preset("iPhone 16 Pro", 402., 874., Device::Phone),
    preset("iPhone SE", 375., 667., Device::Phone),
    preset("Pixel 8", 412., 915., Device::Phone),
];

/// How a page is laid out: filling the pane, or at a preset's size.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(super) struct Viewport {
    /// Into `PRESETS`; none fills the pane.
    pub preset: Option<usize>,
    /// Turned on its side: width and height swapped.
    pub rotated: bool,
}

impl Viewport {
    pub(super) fn preset(self) -> Option<&'static Preset> {
        self.preset.and_then(|i| PRESETS.get(i))
    }
    /// The size the page is laid out at, in CSS pixels.
    pub(super) fn size(self) -> Option<(f32, f32)> {
        self.preset().map(|p| if self.rotated { (p.height, p.width) } else { (p.width, p.height) })
    }
    /// How far the page is scaled to fit `room`: never up.
    pub(super) fn zoom(self, room: (f32, f32)) -> f64 {
        match self.size() {
            Some((w, h)) if room.0 > 1. && room.1 > 1. => (room.0 / w).min(room.1 / h).min(1.) as f64,
            _ => 1.,
        }
    }
    fn label(self, zoom: f64) -> String {
        match self.size() {
            None => "Fit".into(),
            Some((w, h)) if zoom < 0.995 => format!("{w:.0}×{h:.0} · {:.0}%", zoom * 100.),
            Some((w, h)) => format!("{w:.0}×{h:.0}"),
        }
    }
}

/// Room left around a preset's screen in the pane.
const SCREEN_MARGIN: f32 = 12.;

/// A canvas in a project, as a blank tab and the Context panel offer it.
#[derive(Clone, PartialEq)]
pub(super) struct CanvasEntry {
    pub name: String,
    pub dir: PathBuf,
    pub detail: String,
    /// Its platform, for its icon; `None` if it can't be read.
    pub platform: Option<crate::canvas::Platform>,
}

pub(super) fn canvases_in(roots: &[PathBuf]) -> Vec<CanvasEntry> {
    roots
        .iter()
        .flat_map(|root| {
            crate::canvas::list(root).into_iter().map(move |(folder, canvas)| {
                let dir = crate::canvas::canvases_dir(root).join(&folder);
                match canvas {
                    Ok(c) => {
                        let kind = match c.platform {
                            crate::canvas::Platform::Mobile => "Mobile app",
                            crate::canvas::Platform::Web => "Web app",
                        };
                        let n = c.artboards.len();
                        CanvasEntry { name: c.name, dir, detail: format!("{kind} · {n} screen{}", if n == 1 { "" } else { "s" }), platform: Some(c.platform) }
                    }
                    Err(_) => CanvasEntry { name: folder, dir, detail: "Can't be read".into(), platform: None },
                }
            })
        })
        .collect()
}

/// How often the Context panel's list of prototypes is read again.
const PROTOTYPES_EVERY: Duration = Duration::from_secs(3);
/// How often a blank tab looks again for dev servers.
const SCAN_EVERY: Duration = Duration::from_secs(2);
/// Saves come in bursts: how long to let one settle before reloading.
const SETTLE: Duration = Duration::from_millis(150);
/// When to look again for files a page loaded after it finished loading.
const LATE_LOADS: Duration = Duration::from_secs(2);
/// Turn what was typed in the address bar into a URL: a scheme is kept, a
/// local address gets http, a path becomes a file URL, something with a dot
/// gets https, and anything else is searched for.
pub(super) fn normalize(input: &str, root: Option<&Path>) -> String {
    let text = input.trim();
    if text.is_empty() {
        return "about:blank".into();
    }
    // A file URL is served by the app instead.
    if let Some(path) = text.starts_with("file://").then(|| served::local_path(text)).flatten() {
        return served::local_url(&path);
    }
    if text.contains("://") || text.starts_with("about:") || text.starts_with("data:") {
        return text.to_string();
    }
    let local = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"];
    if local.iter().any(|h| text == *h || text.starts_with(&format!("{h}:")) || text.starts_with(&format!("{h}/"))) {
        return format!("http://{text}");
    }
    if let Some(port) = text.strip_prefix(':')
        && port.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return format!("http://localhost:{port}");
    }
    let path = if let Some(rest) = text.strip_prefix("~/") {
        std::env::var("HOME").ok().map(|home| PathBuf::from(home).join(rest))
    } else if text.starts_with('/') {
        Some(PathBuf::from(text))
    } else {
        root.map(|r| r.join(text)).filter(|p| p.exists())
    };
    if let Some(path) = path.filter(|p| p.exists()) {
        return served::local_url(&path);
    }
    if !text.contains(char::is_whitespace) && text.contains('.') {
        return format!("https://{text}");
    }
    let query: String = text
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("https://duckduckgo.com/?q={query}")
}

/// The native view, and what its handlers report.
type Built = (wry::WebView, futures::channel::mpsc::UnboundedReceiver<Event>);

/// Make the native view, laid into `window`.
fn build(url: &str, allowed: Allowed, window: &Window) -> anyhow::Result<Built> {
        let (send, events) = futures::channel::mpsc::unbounded::<Event>();
        let (title, started, finished, page) = (send.clone(), send.clone(), send.clone(), send);
        let raw = wry::WebViewBuilder::new()
            .with_url(url)
            .with_initialization_script(BRIDGE)
            .with_custom_protocol(served::SCHEME.into(), move |_, request| served::serve(&allowed, request))
            .with_document_title_changed_handler(move |t| {
                let _ = title.unbounded_send(Event::Title(t));
            })
            .with_on_page_load_handler(move |event, url| {
                let _ = match event {
                    wry::PageLoadEvent::Started => started.unbounded_send(Event::Started(url)),
                    wry::PageLoadEvent::Finished => finished.unbounded_send(Event::Finished(url)),
                };
            })
            .with_ipc_handler(move |request| {
                if let Ok(message) = serde_json::from_str::<PageMessage>(request.body()) {
                    let _ = page.unbounded_send(Event::Page(message));
                }
            })
            .build_as_child(window)?;
        Ok((raw, events))
}

impl BrowserView {
    fn new((raw, mut events): Built, url: &str, root: Option<PathBuf>, roots: Vec<PathBuf>, allowed: Allowed, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let webview = cx.new(|cx| WebView::new(raw, window, cx));
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter an address, a port (:3000) or a path"));
        address.update(cx, |a, cx| a.set_value(url.to_string(), window, cx));
        cx.subscribe_in(&address, window, |s, input, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let typed = input.read(cx).value().to_string();
                let url = normalize(&typed, s.root.as_deref());
                s.navigate(&url, window, cx);
            }
        })
        .detach();
        let events = cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(event) = events.next().await {
                let alive = this.update_in(cx, |s, window, cx| {
                    s.handle(event, window, cx);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        // Dev servers, looked for while the tab has nothing open.
        let scan = cx.spawn(async move |this, cx| {
            loop {
                let Ok(look) = this.read_with(cx, |s, _| s.blank().then(|| s.roots.clone())) else { break };
                if let Some(roots) = look {
                    let (found, canvases) = cx.background_executor().spawn(async move { (dev_servers::dev_servers(&roots), canvases_in(&roots)) }).await;
                    let alive = this.update(cx, |s, cx| {
                        if s.servers != found || s.canvases != canvases {
                            s.servers = found;
                            s.canvases = canvases;
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(SCAN_EVERY).await;
            }
        });
        Self {
            webview,
            address,
            url: url.to_string(),
            title: String::new(),
            loading: true,
            console: VecDeque::new(),
            root,
            roots,
            servers: Vec::new(),
            canvases: Vec::new(),
            _scan: scan,
            watcher: None,
            watched: Default::default(),
            _reloads: None,
            viewport: Viewport::default(),
            zoom: 1.,
            room: Rc::default(),
            viewport_trigger: Rc::default(),
            canvas_platform: served::local_path(url)
                .and_then(|p| p.canonicalize().ok())
                .and_then(|dir| crate::canvas::load(&dir).ok())
                .map(|c| c.platform),
            allowed,
            annotating: false,
            notes: 0,
            waiting: Vec::new(),
            parked: None,
            results: HashMap::new(),
            next_run: 1,
            shown: true,
            _events: events,
        }
    }

    fn handle(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Title(title) => self.title = title,
            Event::Started(url) => {
                self.loading = true;
                self.allowed.forget_served();
                self.console.clear();
                self.set_url(url, window, cx);
            }
            Event::Finished(url) => {
                self.loading = false;
                self.set_url(url, window, cx);
                for waiting in self.waiting.drain(..) {
                    let _ = waiting.send(());
                }
                self.read_canvas();
                self.watch_page(cx);
                // A new page has a new script: pick up where the last one was.
                if self.annotating {
                    self.eval("window.__chat && __chat.annotate(true)", cx);
                }
            }
            Event::Page(PageMessage::Annotation(annotation)) => self.take_annotation(annotation, cx),
            Event::Page(PageMessage::AnnotateOff) => self.annotating = false,
            Event::Page(PageMessage::AnnotateOn) => self.annotating = true,
            // The view is asked where it is: a page's word for it isn't taken.
            Event::Page(PageMessage::Moved) => {
                if let Ok(url) = self.webview.read(cx).raw().url()
                    && url != self.url
                {
                    self.set_url(url, window, cx);
                }
            }
            // Saved to canvas.json; the board reads it again when the watcher sees it.
            Event::Page(PageMessage::CanvasEdit { change }) => {
                if let Some(dir) = self.canvas_dir()
                    && let Err(why) = crate::canvas::edit(&dir, &change)
                {
                    let why = serde_json::to_string(&why).unwrap_or_default();
                    self.eval(&format!("console.error({why})"), cx);
                }
            }
            Event::Page(PageMessage::Result { id, ok, value }) => {
                if let Some(result) = self.results.remove(&id) {
                    let _ = result.send((ok, value));
                }
            }
            Event::Page(PageMessage::Console { level, text }) => {
                if self.console.len() == CONSOLE_LINES {
                    self.console.pop_front();
                }
                self.console.push_back(ConsoleLine { level, text });
            }
        }
    }

    fn set_url(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        // Not while it's being typed in.
        if !self.address.read(cx).focus_handle(cx).is_focused(window) {
            self.address.update(cx, |a, cx| a.set_value(url.clone(), window, cx));
        }
        self.url = url;
    }

    /// Nothing open: the tab offers dev servers instead of a blank page.
    pub(super) fn blank(&self) -> bool {
        self.url == "about:blank"
    }

    /// Reload a local page when a file it's made of changes: the files the
    /// app served it. Dev servers reload their own pages, so they're left alone.
    ///
    /// A canvas is told what changed instead of reloading, so the board keeps
    /// its place; anything in its folder counts, as screens are added to it.
    fn watch_page(&mut self, cx: &mut Context<Self>) {
        use notify::Watcher as _;
        self.watcher = None;
        self._reloads = None;
        self.watched.clear();
        if served::local_path(&self.url).is_none() {
            return;
        }
        let canvas = self.canvas_dir();
        let (changed, mut changes) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
        let served = self.allowed.clone();
        let within = canvas.clone();
        let Ok(mut watcher) = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let paths: Vec<PathBuf> = event
                .paths
                .into_iter()
                .filter(|p| served.was_served(p) || within.as_ref().is_some_and(|dir| p.starts_with(dir)))
                .collect();
            if !paths.is_empty() {
                let _ = changed.unbounded_send(paths);
            }
        }) else {
            return;
        };
        if let Some(dir) = &canvas {
            let _ = watcher.watch(dir, notify::RecursiveMode::Recursive);
        }
        self.watcher = Some(watcher);
        self.watch_served();
        self._reloads = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(mut paths) = changes.next().await {
                cx.background_executor().timer(SETTLE).await;
                while let Ok(more) = changes.try_recv() {
                    paths.extend(more);
                }
                paths.sort();
                paths.dedup();
                let alive = this.update(cx, |s, cx| {
                    if s.canvas_dir().is_some() {
                        let urls: Vec<String> = paths.iter().map(|p| served::local_url(p)).collect();
                        let urls = serde_json::to_string(&urls).unwrap_or_default();
                        s.eval(&format!("window.__canvas && __canvas.changed({urls})"), cx);
                        s.watch_served();
                        // Mobile or web may have changed with the board.
                        s.read_canvas();
                        cx.notify();
                    } else {
                        s.reload_page(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        // What a page loads after it has loaded (lazy images, imports): look again in a moment.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LATE_LOADS).await;
            let _ = this.update(cx, |s, _| s.watch_served());
        })
        .detach();
    }

    /// What the canvas the page shows is for, kept for the tab's icon.
    fn read_canvas(&mut self) {
        self.canvas_platform = self.canvas_dir().and_then(|dir| crate::canvas::load(&dir).ok()).map(|c| c.platform);
    }

    /// The canvas the page shows, if it's a canvas: its folder, resolved.
    pub(super) fn canvas_dir(&self) -> Option<PathBuf> {
        let dir = served::local_path(&self.url)?.canonicalize().ok()?;
        dir.join(crate::canvas::MANIFEST).is_file().then_some(dir)
    }

    /// Watch the folders of what the page has been served that aren't yet.
    fn watch_served(&mut self) {
        use notify::Watcher as _;
        let Some(watcher) = self.watcher.as_mut() else { return };
        for dir in self.allowed.served_dirs() {
            if !self.watched.contains(&dir) && watcher.watch(&dir, notify::RecursiveMode::NonRecursive).is_ok() {
                self.watched.insert(dir);
            }
        }
    }

    /// The start panel of a blank tab: what to type, and dev servers to open.
    fn start_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mut panel = col()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(icon(Glyph::Globe).size(px(28.)).text_color(rgb(colors.quiet)))
            .child(div().text_color(rgb(colors.text)).child("Open a page"))
            .child(label(colors, "Type an address above, a port like :3000, or a path in the project."));
        let item = |id: (&'static str, usize), title: String, detail: String, mono: bool| {
            row()
                .id(id)
                .px_3()
                .py(px(7.))
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .child(div().when(mono, |d| d.mono_font()).text_color(rgb(colors.blue)).child(title))
                .child(div().flex_1())
                .child(label(colors, detail))
        };
        if !self.canvases.is_empty() {
            let mut list = col().mt_4().gap_1().w(px(360.)).child(label(colors, "Canvases"));
            for (n, canvas) in self.canvases.iter().enumerate() {
                let url = served::local_url(&canvas.dir) + "/";
                list = list.child(
                    item(("canvas", n), canvas.name.clone(), canvas.detail.clone(), false)
                        .on_click(cx.listener(move |s, _, window, cx| s.navigate(&url, window, cx))),
                );
            }
            panel = panel.child(list);
        }
        if !self.servers.is_empty() {
            let mut list = col().mt_4().gap_1().w(px(360.)).child(label(colors, "Running in this project"));
            for server in &self.servers {
                let port = server.port;
                list = list.child(
                    item(("dev-server", port as usize), format!("localhost:{port}"), format!("{} · {}", server.command, dev_servers::place(server, &self.roots)), true)
                        .on_click(cx.listener(move |s, _, window, cx| s.navigate(&format!("http://localhost:{port}"), window, cx))),
                );
            }
            panel = panel.child(list);
        }
        panel.into_any_element()
    }

    /// Go to `url` and take the keys, as from the address bar.
    pub(super) fn navigate(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.load(url, window, cx);
        self.webview.read(cx).focus_handle(cx).focus(window);
    }

    /// Go to `url`, leaving the keys where they are.
    pub(super) fn load(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Loading from now, so a wait for the load doesn't end on the page before.
        self.loading = true;
        self.allowed.allow_url(url);
        self.webview.update(cx, |w, _| w.load_url(url));
        self.set_url(url.to_string(), window, cx);
        // Known from the address, so a canvas never shows the browser bar.
        self.read_canvas();
    }

    /// Resolves once the page has loaded: at once if it has.
    pub(super) fn loaded(&mut self) -> futures::channel::oneshot::Receiver<()> {
        let (send, loaded) = futures::channel::oneshot::channel();
        if self.loading {
            self.waiting.push(send);
        } else {
            let _ = send.send(());
        }
        loaded
    }

    /// Run the body of an async function in the page: what it returns (`true`)
    /// or throws, as JSON. Never resolves if the script doesn't parse.
    pub(super) fn run(&mut self, script: &str, cx: &App) -> futures::channel::oneshot::Receiver<(bool, String)> {
        let (send, result) = futures::channel::oneshot::channel();
        let id = self.next_run;
        self.next_run += 1;
        self.results.insert(id, send);
        let source = serde_json::to_string(script).unwrap_or_default();
        self.eval(&format!("window.__chat && __chat.check({id}, {source})"), cx);
        self.eval(
            &format!(
                "if (window.__chat) __chat.run({id}, async () => {{\n{script}\n}}); \
                 else window.ipc.postMessage(JSON.stringify({{kind: 'result', id: {id}, ok: false, value: 'The page has no bridge yet.'}}))"
            ),
            cx,
        );
        result
    }

    /// A picture of the page, or of `rect` in it, `width` points wide if given: TIFF bytes.
    /// WebKit won't picture a hidden view: one that's hidden is shown out of
    /// sight for the picture, and hidden again after.
    pub(super) fn picture(&mut self, rect: Option<Rect>, width: Option<f64>, cx: &mut Context<Self>) -> futures::channel::oneshot::Receiver<Option<Vec<u8>>> {
        let (send, taken) = futures::channel::oneshot::channel();
        let hidden = !self.shown;
        if hidden {
            self.park(cx);
            self.webview.read(cx).set_native_visible(true);
        }
        let (done, pictured) = futures::channel::oneshot::channel();
        snapshot(self.webview.read(cx).raw(), rect, width, move |tiff| {
            let _ = done.send(tiff);
        });
        cx.spawn(async move |this, cx| {
            let tiff = pictured.await.ok().flatten();
            let _ = this.update(cx, |s, cx| {
                // Shown meanwhile: leave it be.
                if hidden && !s.shown {
                    s.webview.read(cx).set_native_visible(false);
                }
            });
            let _ = send.send(tiff);
        })
        .detach();
        taken
    }

    /// Lay the view out of sight, at the size it last had in its tab, or a
    /// desktop's if it's never had one, so a page opened in the background
    /// has a viewport to lay out in.
    pub(super) fn park(&self, cx: &App) {
        let size = self.webview.read(cx).bounds().size;
        let (width, height) = match self.parked {
            Some(size) => size,
            None if size.width > px(1.) && size.height > px(1.) => (size.width.to_f64(), size.height.to_f64()),
            None => (1280., 800.),
        };
        self.webview.read(cx).place(-(width + 100.), 0., width, height);
    }

    pub(super) fn eval(&self, js: &str, cx: &App) {
        let _ = self.webview.read(cx).raw().evaluate_script(js);
    }

    pub(super) fn set_annotating(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.annotating = on;
        self.eval(&format!("window.__chat && __chat.annotate({on})"), cx);
        if on {
            // So Escape reaches the page.
            self.webview.read(cx).focus_handle(cx).focus(window);
            let _ = self.webview.read(cx).raw().focus();
        }
        cx.notify();
    }

    /// The message was sent or cleared: its annotations went with it.
    pub(super) fn clear_notes(&mut self, cx: &mut Context<Self>) {
        if self.notes > 0 {
            self.notes = 0;
            self.eval("window.__chat && __chat.clearPins()", cx);
            cx.notify();
        }
    }

    /// Picture the annotated element, keep the picture, and hand both to the workspace.
    fn take_annotation(&mut self, annotation: Annotation, cx: &mut Context<Self>) {
        // On a canvas: the board's own crop, pictured at the screen's scale
        // however far the board is zoomed out, so it's sharp.
        let (rect, width) = match annotation.crop {
            Some(rect) => (rect, annotation.zoom.filter(|z| *z > 0.).map(|z| rect.width / z)),
            None => (crop(&annotation), None),
        };
        let taken = self.picture(Some(rect), width, cx);
        cx.spawn(async move |this, cx| {
            let tiff = taken.await.ok().flatten();
            let image = match tiff {
                Some(tiff) => cx.background_executor().spawn(async move { png_from_tiff(&tiff).and_then(|png| crate::agent::store_image(&png, "png")) }).await,
                None => None,
            };
            let _ = this.update(cx, |s, cx| {
                s.notes += 1;
                let n = s.notes;
                s.eval(&format!("window.__chat && __chat.pinned({}, {n})", annotation.id), cx);
                cx.emit(BrowserEvent::Annotated(Note { annotation, image, n }));
                cx.notify();
            });
        })
        .detach();
    }

    /// Reload, so a wait for the load waits for this one.
    pub(super) fn reload_page(&mut self, cx: &App) {
        self.loading = true;
        self.reload(cx);
    }

    pub(super) fn reload(&self, cx: &App) {
        let _ = self.webview.read(cx).raw().reload();
    }

    /// Show the native view or hide it, when that changes. A hidden one is
    /// also laid out of sight: AppKit still hands file drags to a hidden
    /// WKWebView under the pointer, which takes them from the chat. Shown
    /// again, its tab lays it back in place on the next frame.
    pub(super) fn set_shown(&mut self, shown: bool, cx: &mut App) {
        if self.shown != shown {
            self.shown = shown;
            self.webview.update(cx, |w, _| if shown { w.show() } else { w.hide() });
            if !shown {
                self.park(cx);
            }
        }
    }

    /// The tab's name: the page's title, or where it is.
    pub(super) fn label(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.trim().to_string();
        }
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        rest.trim_end_matches('/').to_string()
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        row()
            .flex_shrink_0()
            .h(px(36.))
            .px_2()
            .gap(px(2.))
            .border_b_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.chrome))
            .child(bare_button("browser-back", IconName::ArrowLeft).on_click(cx.listener(|s, _, _, cx| {
                let _ = s.webview.read(cx).raw().evaluate_script("history.back()");
            })))
            .child(bare_button("browser-forward", IconName::ArrowRight).on_click(cx.listener(|s, _, _, cx| {
                let _ = s.webview.read(cx).raw().evaluate_script("history.forward()");
            })))
            .child(
                bare_button("browser-reload", if self.loading { Icon::from(IconName::Close) } else { Icon::from(Glyph::RotateCcw) })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if s.loading {
                            let _ = s.webview.read(cx).raw().evaluate_script("window.stop()");
                        } else {
                            s.reload(cx);
                        }
                    })),
            )
            // A canvas has its own bar: no address to type.
            .child(div().flex_1().min_w_0().px_1().when(self.canvas_platform.is_none(), |d| d.child(Input::new(&self.address).with_size(gpui_component::Size::Small))))
            .when(self.notes > 0, |bar| {
                bar.child(
                    Button::new("browser-notes")
                        .ghost()
                        .small()
                        .label(format!("{} in chat", self.notes))
                        .icon(Glyph::Message)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::OpenChat))),
                )
            })
            // A canvas has its own zoom; screen sizes are for pages.
            .when(self.canvas_platform.is_none(), |bar| {
                let trigger = self.viewport_trigger.clone();
                bar.child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            Button::new("browser-viewport")
                                .ghost()
                                .small()
                                .label(self.viewport.label(self.zoom))
                                .icon(self.viewport.preset().map_or(Glyph::Columns, |p| p.device.glyph()))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    let b = s.viewport_trigger.get();
                                    cx.emit(BrowserEvent::Viewports(b.bottom_right() + point(px(0.), px(4.))));
                                })),
                        )
                        .child(canvas(move |bounds, _, _| trigger.set(bounds), |_, _, _, _| {}).absolute().inset_0()),
                )
            })
            .child(
                Button::new("browser-annotate")
                    .icon(icon(Glyph::Crosshair).text_color(rgb(if self.annotating { colors.blue } else { colors.muted })))
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(|s, _, window, cx| s.set_annotating(!s.annotating, window, cx))),
            )
    }
}

impl EventEmitter<BrowserEvent> for BrowserView {}

/// A toolbar button without a tooltip: tooltips open below, where the page,
/// drawn over the window, would hide them.
fn bare_button(id: &'static str, name: impl Into<Icon>) -> Button {
    Button::new(id).icon(name).ghost().small()
}

impl Render for BrowserView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        // Pages the app makes look like the app, light or dark as it is.
        let theme = super::canvas_view::theme_css(&colors, &crate::theme::ui_font(), &crate::theme::mono(), crate::theme::ui_size());
        if self.allowed.set_theme(&theme) && self.canvas_dir().is_some() {
            let css = serde_json::to_string(&theme).unwrap_or_default();
            self.eval(&format!("window.__canvas && __canvas.theme({css})"), cx);
        }
        let page: AnyElement = if self.blank() {
            self.start_view(cx)
        } else {
            // The room the page has, measured as it's laid out: a preset's
            // screen is scaled to fit it.
            let room = self.room.clone();
            let entity = cx.entity().downgrade();
            let measure = canvas(
                move |bounds, _, cx| {
                    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    if room.replace(size) != size {
                        let _ = entity.update(cx, |_, cx| cx.notify());
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();
            let size = self.viewport.size().filter(|_| self.canvas_platform.is_none());
            let (w, h) = self.room.get();
            let zoom = match size {
                Some(_) => self.viewport.zoom((w - 2. * SCREEN_MARGIN - 2., h - 2. * SCREEN_MARGIN - 2.)),
                None => 1.,
            };
            if (zoom - self.zoom).abs() > 1e-4 {
                self.zoom = zoom;
                self.webview.read(cx).set_scale(zoom);
            }
            let page = match size {
                // The panel dividers either side sit on this pane's edges: room for them,
                // or the page, drawn over the window, covers them.
                None => div().size_full().px(px(1.)).child(self.webview.clone()).into_any_element(),
                // Laid out at the screen's size, scaled to fit, centred, edged, as a device would show it.
                // Placed absolutely: a screen wider than the pane mustn't widen the
                // pane (it'd then measure as having room, and never be scaled).
                Some((width, height)) => {
                    let z = zoom as f32;
                    let (bw, bh) = ((width * z).floor() + 2., (height * z).floor() + 2.);
                    div()
                        .size_full()
                        .bg(rgb(colors.chrome))
                        .child(
                            div()
                                .absolute()
                                .top(px(SCREEN_MARGIN))
                                .left(px(((w - bw) / 2.).max(SCREEN_MARGIN)))
                                .w(px(bw))
                                .h(px(bh))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .child(self.webview.clone()),
                        )
                        .into_any_element()
                }
            };
            div().relative().size_full().min_w_0().overflow_hidden().child(measure).child(page).into_any_element()
        };
        // A canvas has a bar of its own, with annotating in it: no browser bar.
        col().size_full().when(self.canvas_platform.is_none(), |c| c.child(self.toolbar(cx))).child(div().flex_1().min_h_0().child(page))
    }
}

/// Where to picture an annotated element: around it, a little wider, within the viewport.
pub(super) fn crop(a: &Annotation) -> Rect {
    const PAD: f64 = 12.;
    let (vw, vh) = (a.viewport.width.max(1.), a.viewport.height.max(1.));
    let x = (a.rect.x - PAD).clamp(0., vw);
    let y = (a.rect.y - PAD).clamp(0., vh);
    let right = (a.rect.x + a.rect.width + PAD).clamp(x, vw);
    let bottom = (a.rect.y + a.rect.height + PAD).clamp(y, vh);
    // Something to look at even when the element is off screen or empty.
    if right - x < 4. || bottom - y < 4. {
        return Rect { x: 0., y: 0., width: vw, height: vh };
    }
    Rect { x, y, width: right - x, height: bottom - y }
}

/// Picture the page as WebKit draws it, or part of it, `width` points wide if
/// given (the screen's resolution otherwise); `done` gets TIFF bytes, or
/// nothing if WebKit couldn't.
/// Give the keys back to GPUI's view when AppKit has left them nowhere useful.
/// A WKWebView that's hidden, parked or closed while it has the keys hands
/// them to the bare window (GPUI's view doesn't accept first responder, so
/// AppKit won't pick it), and every keystroke is dropped: the composer shows
/// its caret but takes nothing. A page that's showing keeps its keys.
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
pub(super) fn reclaim_keys(window: &Window) {
    // A test's window has no AppKit view behind it, and panics when asked for one.
    if cfg!(test) {
        return;
    }
    use objc::runtime::{BOOL, NO, Object};
    use objc::{msg_send, sel, sel_impl};
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    let view = handle.ns_view.as_ptr() as *mut Object;
    // SAFETY: GPUI's own view and its window, used on the main thread, where
    // GPUI draws; `isKindOfClass:` guards the NSView-only messages.
    unsafe {
        let ns_window: *mut Object = msg_send![view, window];
        if ns_window.is_null() {
            return;
        }
        let responder: *mut Object = msg_send![ns_window, firstResponder];
        if responder == view {
            return;
        }
        let stranded = responder.is_null() || responder == ns_window || {
            let is_view: BOOL = msg_send![responder, isKindOfClass: objc::class!(NSView)];
            is_view != NO && {
                let hidden: BOOL = msg_send![responder, isHiddenOrHasHiddenAncestor];
                let home: *mut Object = msg_send![responder, window];
                hidden != NO || home != ns_window
            }
        };
        if stranded {
            let _: BOOL = msg_send![ns_window, makeFirstResponder: view];
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn reclaim_keys(_: &Window) {}

/// Elsewhere WebKitGTK offers no snapshot through wry: report none taken.
#[cfg(not(target_os = "macos"))]
fn snapshot(_: &wry::WebView, _: Option<Rect>, _: Option<f64>, done: impl FnOnce(Option<Vec<u8>>) + 'static) {
    done(None)
}

#[cfg(target_os = "macos")]
fn snapshot(webview: &wry::WebView, rect: Option<Rect>, width: Option<f64>, done: impl FnOnce(Option<Vec<u8>>) + 'static) {
    use objc2_app_kit::NSImage;
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSError, NSNumber};
    use objc2_web_kit::WKSnapshotConfiguration;
    use wry::WebViewExtMacOS;
    let Some(mtm) = objc2::MainThreadMarker::new() else { return done(None) };
    let view = webview.webview();
    let config = unsafe { WKSnapshotConfiguration::new(mtm) };
    unsafe {
        if let Some(rect) = rect {
            config.setRect(CGRect::new(CGPoint::new(rect.x, rect.y), CGSize::new(rect.width, rect.height)));
        }
        if let Some(width) = width {
            config.setSnapshotWidth(Some(&NSNumber::new_f64(width)));
        }
        config.setAfterScreenUpdates(true);
    }
    let done = std::cell::Cell::new(Some(done));
    let block = block2::RcBlock::new(move |image: *mut NSImage, _: *mut NSError| {
        let tiff = unsafe { image.as_ref() }.and_then(|i| i.TIFFRepresentation()).map(|d| d.to_vec());
        if let Some(done) = done.take() {
            done(tiff);
        }
    });
    unsafe { view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &block) };
}

pub(super) fn png_from_tiff(tiff: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(tiff, image::ImageFormat::Tiff).ok()?;
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// The end of a selector, for a chip: `button.cta` rather than the path to it.
fn short_selector(selector: &str) -> String {
    let last = selector.rsplit(" > ").next().unwrap_or(selector);
    let last = last.split(":nth-of-type").next().unwrap_or(last);
    let mut short: String = last.chars().take(28).collect();
    if last.chars().count() > 28 {
        short.push('…');
    }
    short
}

/// How an annotation goes into the message: a chip labelled with its number
/// and element, sending what the agent needs to find and change it.
/// On a canvas, the screen is named and its file sent as a path in the
/// project (`root`), so the agent edits the right one.
pub(super) fn annotation_mention(note: &Note, root: Option<&Path>) -> FileMention {
    let a = &note.annotation;
    let element = short_selector(&a.selector);
    let label = format!("{} {element}", note.n);
    let comment_line = a.comment.lines().next().unwrap_or_default();
    let mut said: String = comment_line.chars().take(60).collect();
    if comment_line.chars().count() > 60 || a.comment.lines().count() > 1 {
        said.push('…');
    }
    let reference = match &a.screen {
        Some(screen) => format!("Annotation {} on {} › {element} — {said}", note.n, screen.name),
        None => format!("Annotation {} on {element} — {said}", note.n),
    };
    let mut body = match &a.screen {
        Some(screen) => {
            let file = served::local_path(&a.url).map_or_else(|| screen.file.clone(), |path| super::mentions::sent_path(&path, root));
            format!("\n\nAnnotation {} on the “{}” screen ({file}) of the canvas “{}”", note.n, screen.name, screen.canvas)
        }
        None => {
            let mut body = format!("\n\nAnnotation {} on {}", note.n, a.url);
            if !a.title.trim().is_empty() {
                body.push_str(&format!(" (“{}”)", a.title.trim()));
            }
            body
        }
    };
    let quoted = a.comment.trim().lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n");
    body.push_str(&format!("\n{quoted}\n\nElement: `{}`", a.selector));
    if let Some(source) = a.source.as_deref().filter(|s| !s.is_empty()) {
        body.push_str(&format!("\nSource: {source}"));
    }
    body.push_str(&format!(
        "\nBox: {:.0}×{:.0} at ({:.0}, {:.0}) in a {:.0}×{:.0} {}",
        a.rect.width,
        a.rect.height,
        a.rect.x,
        a.rect.y,
        a.viewport.width,
        a.viewport.height,
        if a.screen.is_some() { "screen" } else { "viewport" }
    ));
    let styles: Vec<String> = a
        .styles
        .iter()
        .filter(|(_, v)| !v.is_empty() && !matches!(v.as_str(), "none" | "normal" | "auto" | "0px" | "static" | "1"))
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    if !styles.is_empty() {
        body.push_str(&format!("\nStyles: {}", styles.join("; ")));
    }
    body.push_str(&format!("\n{}", super::mentions::code_block("html", &a.html)));
    if let Some(image) = &note.image {
        body.push_str(&format!("\nHow it looks: {}", super::mentions::sent_path(image, None)));
    }
    body.push_str("\n\n");
    FileMention { image: note.image.clone(), ..super::mentions::snippet(&label, reference, body, Glyph::Crosshair.path()) }
}

/// Open pages, by their tab's id, or why one couldn't open.
pub(super) type Browsers = HashMap<usize, Result<Entity<BrowserView>, SharedString>>;

impl Workspace {
    /// Open a page in a new tab: `url`, or a blank one to type an address into.
    pub(super) fn open_browser(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let url = url.unwrap_or_else(|| "about:blank".into());
        let project = self.current_project();
        let (roots, root) = (project.roots(), project.path.clone());
        let id = self.new_browser(&url, roots, root, window, cx);
        self.tabs.push(Tab { id, kind: TabKind::Browser(id), pinned: false });
        self.active = self.tabs.len() - 1;
        if url == "about:blank"
            && let Some(Ok(b)) = self.browsers.get(&id)
        {
            b.read(cx).address.read(cx).focus_handle(cx).focus(window);
        }
        cx.notify();
        id
    }

    /// A page that's never shown, laid out at `width`×`height` out of sight:
    /// for picturing a canvas's screen at exactly its frame's size.
    pub(super) fn offscreen_page(&mut self, url: &str, roots: Vec<PathBuf>, (width, height): (f64, f64), window: &mut Window, cx: &mut Context<Self>) -> Result<Entity<BrowserView>, String> {
        let allowed = Allowed::new(roots.clone());
        allowed.allow_url(url);
        let built = build(url, allowed.clone(), window).map_err(|e| e.to_string())?;
        let view = cx.new(|cx| BrowserView::new(built, url, None, roots, allowed, window, cx));
        view.update(cx, |b, cx| {
            b.parked = Some((width, height));
            b.set_shown(false, cx);
            b.park(cx);
        });
        Ok(view)
    }

    /// Make a page for a tab, which the caller puts somewhere: its tab's id.
    /// Its local pages may read the project's folders (`roots`) and the folder
    /// `url` is in; paths typed are read against `root`.
    pub(super) fn new_browser(&mut self, url: &str, roots: Vec<PathBuf>, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let id = self.next_tab;
        self.next_tab += 1;
        // One that failed to build is kept as the reason, shown in its tab.
        let allowed = Allowed::new(roots.clone());
        allowed.allow_url(url);
        let view = build(url, allowed.clone(), window)
            .map(|built| cx.new(|cx| BrowserView::new(built, url, root, roots, allowed, window, cx)))
            .map_err(|e| SharedString::from(e.to_string()));
        if let Ok(view) = &view {
            cx.subscribe_in(view, window, |s, browser, event: &BrowserEvent, window, cx| match event {
                BrowserEvent::Annotated(note) => {
                    let root = s.current_project().path.clone();
                    s.place_mention(annotation_mention(note, root.as_deref()), window, cx)
                }
                BrowserEvent::OpenChat => {
                    s.active = 0;
                    s.composer.update(cx, |c, cx| c.focus(window, cx));
                    cx.notify();
                }
                BrowserEvent::Viewports(at) => s.viewport_menu(browser, *at, window, cx),
            })
            .detach();
        }
        self.browsers.insert(id, view);
        id
    }

    /// The screens a page can be laid out at, and turning it on its side.
    fn viewport_menu(&mut self, browser: &Entity<BrowserView>, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::menu::{Entry, Item};
        let weak = browser.downgrade();
        let build: crate::menu::Builder = Rc::new(move |cx| {
            let Some(viewport) = weak.upgrade().map(|b| b.read(cx).viewport) else { return Vec::new() };
            let set = |viewport: Viewport| {
                let weak = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |b, cx| {
                        b.viewport = viewport;
                        cx.notify();
                    });
                }
            };
            let mut entries = vec![Entry::Item(
                Item::new("Fit to pane").icon(Glyph::Columns).checked(viewport.preset.is_none()).on_click(set(Viewport::default())),
            )];
            let mut heading = None;
            for (i, p) in PRESETS.iter().enumerate() {
                if heading != Some(p.device) {
                    heading = Some(p.device);
                    entries.push(Entry::Separator);
                    entries.push(Entry::Label(p.device.heading().into()));
                }
                // A new screen is held as it usually is.
                let rotated = viewport.preset == Some(i) && viewport.rotated;
                let (w, h) = if rotated { (p.height, p.width) } else { (p.width, p.height) };
                entries.push(Entry::Item(
                    Item::new(p.name)
                        .icon(p.device.glyph())
                        .detail(format!("{w:.0}×{h:.0}"))
                        .checked(viewport.preset == Some(i))
                        .on_click(set(Viewport { preset: Some(i), rotated: false })),
                ));
            }
            if viewport.preset.is_some() {
                entries.push(Entry::Separator);
                entries.push(Entry::Item(
                    Item::new("Rotate").icon(Glyph::RotateCcw).checked(viewport.rotated).on_click(set(Viewport { rotated: !viewport.rotated, ..viewport })),
                ));
            }
            entries
        });
        self.open_popover("browser-viewport", at, Corner::TopRight, 240., None, build, window, cx);
    }

    /// Show the page whose tab is active and hide the rest; all of them while
    /// a menu or card of the app's own is open, as those would be drawn under it.
    pub(super) fn sync_browsers(&self, cx: &mut Context<Self>) {
        let covered = self.popup.is_some() || self.renaming.is_some() || self.creating.is_some() || self.dashboard.is_some();
        let active = match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::Browser(id)) if !covered => Some(*id),
            _ => None,
        };
        for (id, browser) in &self.browsers {
            if let Ok(browser) = browser {
                browser.update(cx, |b, cx| {
                    let shown = active == Some(*id) && !b.blank();
                    b.set_shown(shown, cx)
                });
            }
        }
    }

    /// The message went: its annotations' pins go too.
    pub(super) fn clear_browser_notes(&self, cx: &mut Context<Self>) {
        for browser in self.browsers.values().flatten() {
            browser.update(cx, |b, cx| b.clear_notes(cx));
        }
    }

    /// Keep the showing project's prototypes current: agents make them, and
    /// their folder is out of Git's sight, so it's read again every few seconds.
    pub(super) fn watch_prototypes(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((key, roots)) = this.read_with(cx, |s, _| (s.current_project().path.clone(), s.current_project().roots())) else { break };
                let found = cx.background_executor().spawn(async move { canvases_in(&roots) }).await;
                let alive = this.update(cx, |s, cx| {
                    if s.prototypes.get(&key) != Some(&found) {
                        s.prototypes.insert(key, found);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(PROTOTYPES_EVERY).await;
            }
        })
        .detach();
    }

    /// Show a canvas: the tab already showing it, or a new one.
    pub(super) fn open_canvas(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let showing = self.tabs.iter().position(|t| match &t.kind {
            TabKind::Browser(id) => self.browsers.get(id).and_then(|b| b.as_ref().ok()).is_some_and(|b| b.read(cx).canvas_dir().as_deref() == Some(dir.as_path())),
            _ => false,
        });
        match showing {
            Some(at) => {
                self.active = at;
                cx.notify();
            }
            None => {
                self.open_browser(Some(served::local_url(&dir) + "/"), window, cx);
            }
        }
    }

    pub(super) fn browser_view(&self, id: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        match self.browsers.get(&id) {
            Some(Ok(browser)) => browser.clone().into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::Globe, "Could not open the page", error.clone()).into_any_element(),
            None => empty(colors, Glyph::Globe, "Browser", "This page has closed.").into_any_element(),
        }
    }

    /// A tab's icon: a canvas's platform, or the globe for any other page.
    pub(super) fn browser_glyph(&self, id: usize, cx: &App) -> Glyph {
        match self.browsers.get(&id).and_then(|b| b.as_ref().ok()).and_then(|b| b.read(cx).canvas_platform) {
            Some(crate::canvas::Platform::Mobile) => Glyph::Smartphone,
            Some(crate::canvas::Platform::Web) => Glyph::Laptop,
            None => Glyph::Globe,
        }
    }

    pub(super) fn browser_label(&self, id: usize, cx: &App) -> (String, String) {
        match self.browsers.get(&id) {
            Some(Ok(b)) => (b.read(cx).label(), String::new()),
            _ => ("Browser".into(), String::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Annotation, Note, PRESETS, Rect, Size, Viewport, annotation_mention, crop, normalize, short_selector};
    use super::served::local_url;
    use std::path::Path;

    #[test]
    fn reads_addresses_as_people_type_them() {
        assert_eq!(normalize("", None), "about:blank");
        assert_eq!(normalize("https://example.com/a", None), "https://example.com/a");
        assert_eq!(normalize("localhost:3000", None), "http://localhost:3000");
        assert_eq!(normalize("127.0.0.1:8080/x", None), "http://127.0.0.1:8080/x");
        assert_eq!(normalize(":5173", None), "http://localhost:5173");
        assert_eq!(normalize("example.com", None), "https://example.com");
        assert_eq!(normalize("how do flexbox", None), "https://duckduckgo.com/?q=how+do+flexbox");
    }

    #[test]
    fn opens_paths_as_files() {
        let dir = std::env::temp_dir().join("chat browser test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<p>hi</p>").unwrap();
        assert_eq!(normalize("index.html", Some(&dir)), local_url(&dir.join("index.html")));
        assert_eq!(normalize("file:///a%20b/c.html", None), "chat://files/a%20b/c.html");
        assert!(local_url(Path::new("/a b/c.html")).ends_with("/a%20b/c.html"));
    }

    fn annotation() -> Annotation {
        Annotation {
            id: 3,
            comment: "Make this bigger\nand bluer".into(),
            selector: "main > section.hero > button.cta:nth-of-type(2)".into(),
            html: "<button class=\"cta\">Sign up</button>".into(),
            text: "Sign up".into(),
            styles: [("font-size", "20px"), ("margin", "0px"), ("color", "rgb(255, 255, 255)")].into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            source: Some("src/Hero.tsx:42".into()),
            rect: Rect { x: 40., y: 300., width: 120., height: 48. },
            viewport: Size { width: 800., height: 600. },
            url: "http://localhost:3000/".into(),
            title: "Home".into(),
            crop: None,
            zoom: None,
            screen: None,
        }
    }

    #[test]
    fn reads_what_the_page_sends() {
        let json = r#"{"kind":"annotation","id":1,"comment":"hi","selector":"p","html":"<p>x</p>","text":"x",
            "styles":{"color":"red"},"source":null,"rect":{"x":1,"y":2,"width":3,"height":4},
            "viewport":{"width":10,"height":20},"url":"file:///a.html","title":""}"#;
        let super::PageMessage::Annotation(a) = serde_json::from_str(json).unwrap() else { panic!("not an annotation") };
        assert_eq!((a.id, a.comment.as_str(), a.rect.height, a.viewport.width), (1, "hi", 4., 10.));
        assert_eq!(serde_json::from_str::<super::PageMessage>(r#"{"kind":"annotate_off"}"#).unwrap(), super::PageMessage::AnnotateOff);
        assert_eq!(serde_json::from_str::<super::PageMessage>(r#"{"kind":"annotate_on"}"#).unwrap(), super::PageMessage::AnnotateOn);
    }

    #[test]
    fn crops_around_the_element_within_the_viewport() {
        let a = annotation();
        assert_eq!(crop(&a), Rect { x: 28., y: 288., width: 144., height: 72. });
        let edge = Annotation { rect: Rect { x: -50., y: 580., width: 100., height: 100. }, ..a.clone() };
        assert_eq!(crop(&edge), Rect { x: 0., y: 568., width: 62., height: 32. });
        let gone = Annotation { rect: Rect { x: 0., y: 2000., width: 10., height: 10. }, ..a };
        assert_eq!(crop(&gone), Rect { x: 0., y: 0., width: 800., height: 600. });
    }

    #[test]
    fn annotations_send_what_the_agent_needs() {
        assert_eq!(short_selector("main > section.hero > button.cta:nth-of-type(2)"), "button.cta");
        let image = std::path::PathBuf::from("/Users/a/Library/Application Support/Chat/images/ab.png");
        let m = annotation_mention(&Note { annotation: annotation(), image: Some(image), n: 2 }, None);
        assert_eq!(m.label, "2 button.cta");
        assert_eq!(m.reference, "Annotation 2 on button.cta — Make this bigger…");
        for part in [
            "Annotation 2 on http://localhost:3000/ (“Home”)",
            "> Make this bigger\n> and bluer",
            "Element: `main > section.hero > button.cta:nth-of-type(2)`",
            "Source: src/Hero.tsx:42",
            "Box: 120×48 at (40, 300) in a 800×600 viewport",
            "Styles: color: rgb(255, 255, 255); font-size: 20px",
            "```html\n<button class=\"cta\">Sign up</button>\n```",
            "How it looks: @/Users/a/Library/Application Support/Chat/images/ab.png",
        ] {
            assert!(m.sent.contains(part), "missing {part:?} in:\n{}", m.sent);
        }
    }

    #[test]
    fn names_the_canvas_screen_an_annotation_is_in() {
        let root = std::path::Path::new("/work/app");
        let page = local_url(&root.join(".chat/canvases/recipes/screens/recipe.html"));
        let a = Annotation {
            url: page,
            title: "Recipe".into(),
            viewport: Size { width: 393., height: 852. },
            crop: Some(Rect { x: 300., y: 200., width: 40., height: 12. }),
            zoom: Some(0.25),
            screen: Some(super::Screen { canvas: "Recipe app".into(), artboard: "recipe".into(), name: "Recipe".into(), file: "screens/recipe.html".into() }),
            ..annotation()
        };
        let m = annotation_mention(&Note { annotation: a, image: None, n: 1 }, Some(root));
        assert_eq!(m.reference, "Annotation 1 on Recipe › button.cta — Make this bigger…");
        for part in [
            "Annotation 1 on the “Recipe” screen (@.chat/canvases/recipes/screens/recipe.html) of the canvas “Recipe app”",
            "Box: 120×48 at (40, 300) in a 393×852 screen",
        ] {
            assert!(m.sent.contains(part), "missing {part:?} in:\n{}", m.sent);
        }
        assert!(!m.sent.contains("chat://"), "{}", m.sent);
    }

    #[test]
    fn lays_presets_out_at_their_size_scaled_to_fit() {
        let phone = PRESETS.iter().position(|p| p.name == "iPhone 16 Pro").unwrap();
        let mut v = Viewport { preset: Some(phone), rotated: false };
        assert_eq!(v.size(), Some((402., 874.)));
        // Room enough: never scaled up.
        assert_eq!(v.zoom((1000., 1000.)), 1.);
        // Too short: scaled by height.
        assert!((v.zoom((1000., 437.)) - 0.5).abs() < 1e-6);
        assert_eq!(v.label(0.5), "402×874 · 50%");
        v.rotated = true;
        assert_eq!(v.size(), Some((874., 402.)));
        assert_eq!(v.label(1.), "874×402");
        let fit = Viewport::default();
        assert_eq!((fit.size(), fit.zoom((10., 10.)), fit.label(1.)), (None, 1., "Fit".to_string()));
    }
}
