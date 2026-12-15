//! PTY I/O and VT state live off the UI thread; GPUI paints only the visible grid.
use crate::theme::{Palette, palette};
use gpui::{prelude::FluentBuilder, *};
use std::{path::PathBuf, time::{Duration, Instant}};
use alacritty_terminal::{
    event::{Event as TerminalEvent, EventListener, Notify, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Scroll},
    index::{Column, Direction, Line, Point as CellPoint},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{
        Config, Term, TermMode,
        cell::Flags,
        search::{Match, RegexIter, RegexSearch},
    },
    tty,
    vte::ansi::{Color, CursorShape, NamedColor},
};
use futures::{StreamExt, channel::mpsc::{UnboundedSender, unbounded}};
use gpui_component::{IconName, Sizable, input::{Input, InputState}};
use std::sync::Arc;
use super::ui::{icon, icon_button, row};

const HEIGHT: f32 = 20.;
/// While output streams with the find bar open, look through the scrollback
/// again at most this often; each look holds the terminal's lock.
const REFIND: Duration = Duration::from_millis(150);
/// What reads as a URL in plain output; programs can also mark links themselves (OSC 8).
const URL: &str = r#"(https?://|file://|mailto:|ftp://|ssh://|git://)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>"\s{}\^`]+"#;
actions!(
    terminal,
    [SendTab, SendBackTab, FindInTerminal, TerminalFindNext, TerminalFindPrevious, CloseTerminalFind]
);

pub fn init_terminal_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some("Terminal")),
        KeyBinding::new("shift-tab", SendBackTab, Some("Terminal")),
        // Find in the scrollback: these win over the thread's ⌘ F while a terminal has focus.
        KeyBinding::new("cmd-f", FindInTerminal, Some("Terminal")),
        KeyBinding::new("cmd-f", FindInTerminal, Some("TerminalFind > Input")),
        KeyBinding::new("cmd-g", TerminalFindNext, Some("Terminal")),
        KeyBinding::new("cmd-shift-g", TerminalFindPrevious, Some("Terminal")),
        KeyBinding::new("cmd-g", TerminalFindNext, Some("TerminalFind > Input")),
        KeyBinding::new("cmd-shift-g", TerminalFindPrevious, Some("TerminalFind > Input")),
        KeyBinding::new("enter", TerminalFindNext, Some("TerminalFind > Input")),
        KeyBinding::new("shift-enter", TerminalFindPrevious, Some("TerminalFind > Input")),
        KeyBinding::new("escape", CloseTerminalFind, Some("TerminalFind > Input")),
    ]);
}

/// The find bar over a terminal: what it holds, and where that's found in
/// the scrollback, top to bottom.
struct Find {
    input: Entity<InputState>,
    open: bool,
    /// The text `regex` was built from.
    needle: String,
    regex: Option<RegexSearch>,
    matches: Vec<Match>,
    /// Which of `matches` is lit and stepped from.
    current: Option<usize>,
    /// Output arrived since `matches` was found.
    stale: bool,
    /// When `matches` was last found: output only finds again after `REFIND`.
    found_at: Instant,
    /// A timer is out to find again once output has had `REFIND` to settle.
    refind_pending: bool,
    _changes: Subscription,
}

/// `text` as a regex that matches it literally.
fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[derive(Clone)]
struct Listener(UnboundedSender<TerminalEvent>);
impl EventListener for Listener {
    fn send_event(&self, event: TerminalEvent) {
        let _ = self.0.unbounded_send(event);
    }
}
#[derive(Clone, Copy, PartialEq)]
struct GridSize {
    rows: usize,
    cols: usize,
}
impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}
impl GridSize {
    fn window(self, width: f32) -> WindowSize {
        WindowSize {
            num_lines: self.rows as u16,
            num_cols: self.cols as u16,
            cell_width: width as u16,
            cell_height: HEIGHT as u16,
        }
    }
}

pub struct TerminalView {
    focus: FocusHandle,
    term: Arc<FairMutex<Term<Listener>>>,
    notifier: Notifier,
    bounds: Bounds<Pixels>,
    cell_width: f32,
    size: GridSize,
    exited: bool,
    selecting: bool,
    /// Where the pointer is while selecting, inside the grid or not.
    drag_at: Point<Pixels>,
    /// A selection held past the top or bottom edge is scrolling that way.
    autoscrolling: bool,
    /// The scrollbar's thumb is held, this far below its top.
    bar_drag: Option<f32>,
    /// The pointer is over the scrollbar.
    bar_hover: bool,
    marked: String,
    url_search: Option<RegexSearch>,
    /// Where the pointer last was over the grid, to look again when ⌘ goes down.
    pointer: Option<Point<Pixels>>,
    /// The link under the pointer while ⌘ is held: its cells and where it goes.
    link: Option<(Match, String)>,
    pub request_focus: bool,
    find: Option<Find>,
    _events: Task<()>,
}
impl Drop for TerminalView {
    fn drop(&mut self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
    }
}
impl TerminalView {
    pub fn new(cwd: PathBuf, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        let (tx, mut rx) = unbounded();
        let listener = Listener(tx);
        let size = GridSize { rows: 24, cols: 80 };
        let term = Arc::new(FairMutex::new(Term::new(
            Config {
                scrolling_history: 10_000,
                ..Config::default()
            },
            &size,
            listener.clone(),
        )));
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let options = tty::Options {
            shell: Some(tty::Shell::new(shell, vec!["-l".into()])),
            working_directory: Some(cwd),
            drain_on_exit: true,
            env: [
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
            ]
            .into(),
            ..Default::default()
        };
        let pty = tty::new(&options, size.window(8.), 0)?;
        let io = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let notifier = Notifier(io.channel());
        io.spawn();
        Ok(cx.new(move |cx: &mut Context<Self>| {
            let events = cx.spawn(async move |this, cx| {
                while let Some(event) = rx.next().await {
                    if this
                        .update(cx, |s, cx| {
                            match event {
                                TerminalEvent::PtyWrite(text) => {
                                    s.notifier.notify(text.into_bytes())
                                }
                                TerminalEvent::TextAreaSizeRequest(format) => s
                                    .notifier
                                    .notify(format(s.size.window(s.cell_width)).into_bytes()),
                                TerminalEvent::ColorRequest(index, format) => {
                                    let value = ansi_color(
                                        match index {
                                            256 => Color::Named(NamedColor::Foreground),
                                            257 => Color::Named(NamedColor::Background),
                                            258 => Color::Named(NamedColor::Foreground),
                                            _ => Color::Indexed(index.min(255) as u8),
                                        },
                                        palette(cx),
                                    );
                                    s.notifier.notify(
                                        format(alacritty_terminal::vte::ansi::Rgb {
                                            r: (value >> 16) as u8,
                                            g: (value >> 8) as u8,
                                            b: value as u8,
                                        })
                                        .into_bytes(),
                                    );
                                }
                                TerminalEvent::Exit | TerminalEvent::ChildExit(_) => {
                                    s.exited = true
                                }
                                _ => {}
                            }
                            s.output_for_find(cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            Self {
                focus: cx.focus_handle(),
                term,
                notifier,
                bounds: Bounds::default(),
                cell_width: 8.,
                size,
                exited: false,
                selecting: false,
                drag_at: Point::default(),
                autoscrolling: false,
                bar_drag: None,
                bar_hover: false,
                marked: String::new(),
                url_search: RegexSearch::new(URL).ok(),
                pointer: None,
                link: None,
                request_focus: true,
                find: None,
                _events: events,
            }
        }))
    }
    /// How far up from the bottom it's scrolled, and how much history there is.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scroll_state(&self) -> (usize, usize) {
        let term = self.term.lock();
        (term.grid().display_offset(), term.grid().history_size())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn has_selection(&self) -> bool {
        self.term.lock().selection.is_some()
    }

    /// With the find bar open: the lit match and how many there are.
    #[cfg(any(test, feature = "test-support"))]
    pub fn find_state(&self) -> Option<(Option<usize>, usize)> {
        self.find.as_ref().filter(|f| f.open).map(|f| (f.current, f.matches.len()))
    }

    /// Type `text` into the shell as if it had been keyed in.
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.input(text.as_bytes().to_vec(), cx);
    }

    fn input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.exited {
            return;
        }
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        drop(term);
        self.notifier.notify(bytes);
        cx.notify();
    }
    fn cell(&self, position: Point<Pixels>) -> CellPoint {
        CellPoint::new(
            Line(
                ((f32::from(position.y - self.bounds.origin.y) / HEIGHT).floor() as i32)
                    .clamp(0, self.size.rows as i32 - 1)
                    - self.term.lock().grid().display_offset() as i32,
            ),
            Column(
                ((f32::from(position.x - self.bounds.origin.x) / self.cell_width)
                    .floor()
                    .max(0.) as usize)
                    .min(self.size.cols - 1),
            ),
        )
    }
    /// The link at `point`: one the program marked (OSC 8), or else a URL in the text.
    fn link_at(&mut self, point: CellPoint) -> Option<(Match, String)> {
        let term = self.term.lock();
        let grid = term.grid();
        if let Some(link) = grid[point].hyperlink() {
            // Its extent is the run of cells, on this row, carrying the same link.
            let row = &grid[point.line];
            let same = |c: usize| row[Column(c)].hyperlink().as_ref() == Some(&link);
            let mut start = point.column.0;
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            let mut end = point.column.0;
            while end + 1 < grid.columns() && same(end + 1) {
                end += 1;
            }
            let span = CellPoint::new(point.line, Column(start))..=CellPoint::new(point.line, Column(end));
            return Some((span, link.uri().to_string()));
        }
        let regex = self.url_search.as_mut()?;
        let (start, end) = (term.line_search_left(point), term.line_search_right(point));
        let found = RegexIter::new(start, end, Direction::Right, &term, regex).find(|m| m.contains(&point))?;
        let text = term.bounds_to_string(*found.start(), *found.end());
        let url = trim_url(&text);
        // Trimmed characters are all narrow, one cell each.
        let cut = text.chars().count() - url.chars().count();
        let last = found.end().sub(&*term, alacritty_terminal::index::Boundary::Grid, cut);
        (point <= last).then(|| (*found.start()..=last, url.to_string()))
    }
    /// Track the link under the pointer while ⌘ is held, to underline it.
    fn hover_link(&mut self, held: bool, cx: &mut Context<Self>) {
        let link = match self.pointer {
            Some(position) if held && self.bounds.contains(&position) => self.link_at(self.cell(position)),
            _ => None,
        };
        if link.as_ref().map(|l| &l.0) != self.link.as_ref().map(|l| &l.0) {
            self.link = link;
            cx.notify();
        }
    }
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.platform {
            match key.key.as_str() {
                "c" => {
                    if let Some(text) = self.term.lock().selection_to_string() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
                        self.input(paste(&text, bracketed).into_bytes(), cx);
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        // Let the IME finish composition before interpreting terminal control keys.
        if !self.marked.is_empty() && !key.modifiers.control && !key.modifiers.alt {
            return;
        }
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_bytes(key, app_cursor) {
            self.input(bytes, cx);
            cx.stop_propagation();
        }
    }
}
fn paste(text: &str, bracketed: bool) -> String {
    if bracketed {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    }
}
fn key_bytes(key: &Keystroke, app: bool) -> Option<Vec<u8>> {
    let modifiers = key.modifiers;
    let suffix = match key.key.as_str() {
        "up" => Some("A"),
        "down" => Some("B"),
        "right" => Some("C"),
        "left" => Some("D"),
        "home" => Some("H"),
        "end" => Some("F"),
        _ => None,
    };
    let mut text = if let Some(suffix) = suffix {
        let modifier = 1
            + u8::from(modifiers.shift)
            + 2 * u8::from(modifiers.alt)
            + 4 * u8::from(modifiers.control);
        if modifier > 1 {
            format!("\x1b[1;{modifier}{suffix}")
        } else {
            format!("\x1b{}{suffix}", if app { "O" } else { "[" })
        }
    } else {
        match key.key.as_str() {
            "enter" => "\r".into(),
            "backspace" => "\x7f".into(),
            "escape" => "\x1b".into(),
            "tab" if modifiers.shift => "\x1b[Z".into(),
            "tab" => "\t".into(),
            "delete" => "\x1b[3~".into(),
            "pageup" => "\x1b[5~".into(),
            "pagedown" => "\x1b[6~".into(),
            "f1" => "\x1bOP".into(),
            "f2" => "\x1bOQ".into(),
            "f3" => "\x1bOR".into(),
            "f4" => "\x1bOS".into(),
            "f5" => "\x1b[15~".into(),
            "f6" => "\x1b[17~".into(),
            "f7" => "\x1b[18~".into(),
            "f8" => "\x1b[19~".into(),
            "f9" => "\x1b[20~".into(),
            "f10" => "\x1b[21~".into(),
            "f11" => "\x1b[23~".into(),
            "f12" => "\x1b[24~".into(),
            _ if modifiers.control => {
                let c = if key.key == "space" {
                    b' '
                } else if key.key.len() == 1 {
                    key.key.as_bytes()[0]
                } else {
                    return None;
                };
                if c == b' ' {
                    "\0".into()
                } else if (b'@'..=b'_').contains(&c.to_ascii_uppercase()) {
                    ((c.to_ascii_uppercase() & 0x1f) as char).to_string()
                } else {
                    return None;
                }
            }
            _ if modifiers.alt => key.key_char.clone()?,
            // Ordinary text belongs to the platform input handler. macOS also supplies
            // key_char for Enter and Tab, so match those control keys above first.
            _ => return None,
        }
    };
    if modifiers.alt && suffix.is_none() {
        text.insert(0, '\x1b');
    }
    Some(text.into_bytes())
}
const ANSI_DARK: [u32; 16] = [
    0x1d2028, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, 0x5c6370,
    0xff7a85, 0xb2df92, 0xffd68a, 0x80c7ff, 0xe29bfa, 0x76dbe8, 0xffffff,
];
const ANSI_LIGHT: [u32; 16] = [
    0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7, 0x696c77,
    0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xfafafa,
];
fn ansi_color(color: Color, colors: Palette) -> u32 {
    let ansi = if colors.dark { ANSI_DARK } else { ANSI_LIGHT };
    match color {
        Color::Spec(c) => ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32,
        Color::Named(NamedColor::Foreground | NamedColor::BrightForeground) => colors.code,
        Color::Named(NamedColor::Background) => colors.background,
        Color::Named(NamedColor::Cursor) => colors.blue,
        Color::Named(NamedColor::DimForeground) => colors.muted,
        Color::Named(c) => {
            let i = c as usize;
            ansi[if i >= NamedColor::DimBlack as usize {
                i - NamedColor::DimBlack as usize
            } else {
                i
            }
            .min(15)]
        }
        Color::Indexed(i @ 0..=15) => ansi[i as usize],
        Color::Indexed(i @ 16..=231) => {
            let n = i as u32 - 16;
            let v = |n| if n == 0 { 0 } else { 55 + n * 40 };
            (v(n / 36) << 16) | (v(n / 6 % 6) << 8) | v(n % 6)
        }
        Color::Indexed(i) => {
            let v = 8 + (i as u32 - 232) * 10;
            v * 0x010101
        }
    }
}
/// Width of the scrollbar's track, at the terminal's right edge.
const BAR: f32 = 10.;
/// The thumb never gets shorter than this, however long the history.
const MIN_THUMB: f32 = 24.;

/// Where the scrollbar's thumb sits in a track `track` pixels tall: its top and
/// height, for `history` lines above a screen of `rows`, scrolled `offset`
/// lines up from the bottom. No history, no thumb.
fn thumb(track: f32, rows: usize, history: usize, offset: usize) -> Option<(f32, f32)> {
    if history == 0 || track <= 0. {
        return None;
    }
    let total = (history + rows) as f32;
    let height = (track * rows as f32 / total).max(MIN_THUMB).min(track);
    let top = (track - height) * (history - offset.min(history)) as f32 / history as f32;
    Some((top, height))
}

/// How far up from the bottom to scroll for the thumb's top to be at `top`.
fn offset_for(top: f32, track: f32, height: f32, history: usize) -> usize {
    let room = (track - height).max(1.);
    history - ((top / room).clamp(0., 1.) * history as f32).round() as usize
}

impl TerminalView {
    // ── Find ────────────────────────────────────────────────────────────────

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in terminal"));
            let changes = cx.subscribe(&input, |s, _, e: &gpui_component::input::InputEvent, cx| {
                if let gpui_component::input::InputEvent::Change = e {
                    s.refresh_find(true, cx);
                }
            });
            self.find = Some(Find {
                input,
                open: false,
                needle: String::new(),
                regex: None,
                matches: Vec::new(),
                current: None,
                stale: false,
                found_at: Instant::now(),
                refind_pending: false,
                _changes: changes,
            });
        }
        let Some(find) = self.find.as_mut() else { return };
        find.open = true;
        find.input.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.refresh_find(true, cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = self.find.as_mut() {
            find.open = false;
            find.matches.clear();
            find.current = None;
        }
        self.focus.focus(window);
        cx.notify();
    }

    /// Find what the bar holds again. When `pick`, light the last match at or
    /// above the bottom of the view, the most recent output there is to see;
    /// otherwise keep the one that's lit.
    fn refresh_find(&mut self, pick: bool, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut().filter(|f| f.open) else { return };
        find.stale = false;
        find.found_at = Instant::now();
        let needle = find.input.read(cx).value().to_string();
        if needle != find.needle || find.regex.is_none() {
            find.regex = (!needle.is_empty()).then(|| RegexSearch::new(&literal(&needle)).ok()).flatten();
            find.needle = needle;
        }
        let Some(regex) = find.regex.as_mut() else {
            find.matches.clear();
            find.current = None;
            cx.notify();
            return;
        };
        let term = self.term.lock();
        let start = CellPoint::new(term.topmost_line(), Column(0));
        let end = CellPoint::new(term.bottommost_line(), term.last_column());
        find.matches = RegexIter::new(start, end, Direction::Right, &term, regex).collect();
        let n = find.matches.len();
        find.current = if n == 0 {
            None
        } else if pick {
            let bottom = Line(term.screen_lines() as i32 - 1 - term.grid().display_offset() as i32);
            Some(find.matches.iter().rposition(|m| m.start().line <= bottom).unwrap_or(n - 1))
        } else {
            Some(find.current.unwrap_or(n - 1).min(n - 1))
        };
        drop(term);
        if pick {
            self.reveal_match();
        }
        cx.notify();
    }

    /// Output arrived: the matches are stale. Find again once `REFIND` has
    /// passed since the last look (render does it when it's already passed),
    /// so streaming output doesn't rescan the scrollback every frame.
    fn output_for_find(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut().filter(|f| f.open) else { return };
        find.stale = true;
        if find.refind_pending {
            return;
        }
        find.refind_pending = true;
        let wait = REFIND.saturating_sub(find.found_at.elapsed());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |s, cx| {
                let Some(find) = s.find.as_mut() else { return };
                find.refind_pending = false;
                if find.open && find.stale {
                    s.refresh_find(false, cx);
                }
            });
        })
        .detach();
    }

    /// Step to the next match down (or up), wrapping at the ends.
    fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.find.as_ref().is_some_and(|f| f.stale) {
            self.refresh_find(false, cx);
        }
        let Some(find) = self.find.as_mut().filter(|f| f.open) else { return };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.current = Some(match (find.current, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        });
        self.reveal_match();
        cx.notify();
    }

    /// Scroll the lit match into view, a third of the way down, if it's out of it.
    fn reveal_match(&mut self) {
        let Some(m) = self.find.as_ref().and_then(|f| f.matches.get(f.current?)).cloned() else { return };
        let mut term = self.term.lock();
        let rows = term.screen_lines() as i32;
        let offset = term.grid().display_offset() as i32;
        let (top, bottom) = (-offset, rows - 1 - offset);
        if m.start().line.0 >= top && m.end().line.0 <= bottom {
            return;
        }
        let target = (rows / 3 - m.start().line.0).clamp(0, term.grid().history_size() as i32);
        term.scroll_display(Scroll::Delta(target - offset));
    }

    /// The bar floating over the terminal's top corner.
    fn find_bar(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let find = self.find.as_ref().filter(|f| f.open)?;
        let count = match (find.current, find.matches.len()) {
            _ if find.regex.is_none() => String::new(),
            (_, 0) => "No matches".into(),
            (Some(i), n) => format!("{} of {n}", i + 1),
            (None, n) => format!("{n} found"),
        };
        Some(
            row()
                .id("terminal-find")
                .key_context("TerminalFind")
                .absolute()
                .top_2()
                .right(px(18.))
                .w(px(340.))
                .h(px(34.))
                .pl(px(6.))
                .pr_1()
                .gap(px(2.))
                .bg(rgb(colors.popover))
                .border_1()
                .border_color(rgb(colors.popover_border))
                .rounded(px(8.))
                .shadow_md()
                .occlude()
                .child(
                    Input::new(&find.input)
                        .flex_1()
                        .small()
                        .appearance(false)
                        .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1()
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.quiet))
                        .child(count),
                )
                .child(
                    icon_button("terminal-find-previous", IconName::ChevronUp, "Previous match · ⇧ ↵")
                        .on_click(cx.listener(|s, _, _, cx| s.find_step(false, cx))),
                )
                .child(
                    icon_button("terminal-find-next", IconName::ChevronDown, "Next match · ↵")
                        .on_click(cx.listener(|s, _, _, cx| s.find_step(true, cx))),
                )
                .child(
                    icon_button("terminal-find-close", IconName::Close, "Close · esc")
                        .on_click(cx.listener(|s, _, window, cx| s.close_find(window, cx))),
                ),
        )
    }

    /// Stretch the selection to the pointer; past the top or bottom edge,
    /// keep scrolling that way until it comes back or the button is let go.
    fn drag_select(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_at = position;
        let point = self.cell(position);
        if let Some(selection) = &mut self.term.lock().selection {
            selection.update(point, Direction::Right);
        }
        cx.notify();
        if self.edge_lines().is_some() && !self.autoscrolling {
            self.autoscrolling = true;
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                if !this.update(cx, |s, cx| s.autoscroll(cx)).unwrap_or(false) {
                    break;
                }
            })
            .detach();
        }
    }

    /// Lines to scroll per tick with the pointer past an edge (up is positive):
    /// more the further out it is.
    fn edge_lines(&self) -> Option<i32> {
        let y = f32::from(self.drag_at.y);
        let (top, bottom) = (f32::from(self.bounds.top()), f32::from(self.bounds.bottom()));
        let lines = |past: f32| (past / HEIGHT).ceil().clamp(1., 10.) as i32;
        if y < top {
            Some(lines(top - y))
        } else if y > bottom {
            Some(-lines(y - bottom))
        } else {
            None
        }
    }

    /// One tick of scrolling while selecting past an edge; false once it's over.
    fn autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(lines) = self.edge_lines().filter(|_| self.selecting) else {
            self.autoscrolling = false;
            return false;
        };
        self.term.lock().scroll_display(Scroll::Delta(lines));
        let point = self.cell(self.drag_at);
        if let Some(selection) = &mut self.term.lock().selection {
            selection.update(point, Direction::Right);
        }
        cx.notify();
        true
    }

    /// Scroll to `offset` lines up from the bottom.
    fn scroll_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let delta = offset as i32 - term.grid().display_offset() as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            drop(term);
            cx.notify();
        }
    }

    /// The scrollbar: a thumb sized to how much of the history shows, dragged
    /// to scroll, or the track pressed to jump there. Full-screen programs
    /// (an editor, a pager) have no history to show, so no bar.
    fn scrollbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let theme = gpui_component::ActiveTheme::theme(&**cx);
        let (thumb_color, thumb_hover) = (theme.scrollbar_thumb, theme.scrollbar_thumb_hover);
        let bar = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let geometry = move |s: &TerminalView| {
                    let term = s.term.lock();
                    if term.mode().contains(TermMode::ALT_SCREEN) {
                        return None;
                    }
                    let grid = term.grid();
                    let history = grid.history_size();
                    let (top, height) = thumb(f32::from(bounds.size.height), grid.screen_lines(), history, grid.display_offset())?;
                    Some((top, height, history))
                };
                let (drawn, lit) = {
                    let s = entity.read(cx);
                    (geometry(s), s.bar_drag.is_some() || s.bar_hover)
                };
                if let Some((top, height, _)) = drawn {
                    let thumb = Bounds::new(
                        point(bounds.left() + px(3.), bounds.top() + px(top)),
                        size(px(BAR - 5.), px(height)),
                    );
                    window.paint_quad(fill(thumb, if lit { thumb_hover } else { thumb_color }).corner_radii(px(3.)));
                }

                let (e1, h1) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !h1.is_hovered(window) {
                        return;
                    }
                    // Over the bar, a press is the bar's, not the start of a selection.
                    cx.stop_propagation();
                    e1.update(cx, |s, cx| {
                        let Some((top, height, history)) = geometry(s) else { return };
                        let y = f32::from(e.position.y - bounds.top());
                        let grab = if (top..top + height).contains(&y) {
                            y - top
                        } else {
                            // Off the thumb: centre it there, and hold it.
                            s.scroll_to(offset_for(y - height / 2., f32::from(bounds.size.height), height, history), cx);
                            height / 2.
                        };
                        s.bar_drag = Some(grab);
                        cx.notify();
                    });
                });
                let (e2, h2) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, _, window, cx| {
                    let hovered = h2.is_hovered(window);
                    e2.update(cx, |s, cx| {
                        if s.bar_hover != hovered {
                            s.bar_hover = hovered;
                            cx.notify();
                        }
                        let Some(grab) = s.bar_drag else { return };
                        if e.pressed_button != Some(MouseButton::Left) {
                            s.bar_drag = None;
                            cx.notify();
                            return;
                        }
                        let Some((_, height, history)) = geometry(s) else { return };
                        let top = f32::from(e.position.y - bounds.top()) - grab;
                        s.scroll_to(offset_for(top, f32::from(bounds.size.height), height, history), cx);
                    });
                });
                let e3 = entity.clone();
                window.on_mouse_event(move |e: &MouseUpEvent, _, _, cx| {
                    if e.button == MouseButton::Left {
                        e3.update(cx, |s, cx| {
                            if s.bar_drag.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .size_full();
        div().absolute().top_0().bottom_0().right_0().w(px(BAR)).debug_selector(|| "terminal-bar".into()).child(bar)
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.request_focus {
            self.focus.focus(window);
            self.request_focus = false;
        }
        if self.find.as_ref().is_some_and(|f| f.open && f.stale && f.found_at.elapsed() >= REFIND) {
            self.refresh_find(false, cx);
        }
        let colors = palette(cx);
        let entity = cx.entity();
        let painter = entity.clone();
        let focus = self.focus.clone();
        let find_bar = self.find_bar(colors, cx);
        let (hit_tint, current_tint) = (
            Hsla::from(rgb(colors.amber)).opacity(0.35),
            Hsla::from(rgb(colors.amber)).opacity(0.75),
        );
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .on_action(cx.listener(|s, _: &FindInTerminal, window, cx| s.open_find(window, cx)))
            .on_action(cx.listener(|s, _: &TerminalFindNext, _, cx| s.find_step(true, cx)))
            .on_action(cx.listener(|s, _: &TerminalFindPrevious, _, cx| s.find_step(false, cx)))
            .on_action(cx.listener(|s, _: &CloseTerminalFind, window, cx| s.close_find(window, cx)))
            .bg(rgb(colors.background))
            .text_color(rgb(colors.code))
            .when(self.exited, |view| {
                view.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child("Shell exited · close this tab to start again"),
                )
            })
            .child(
                div()
                    .id("terminal-grid")
                    .key_context("Terminal")
                    .relative()
                    .p_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    // These actions take precedence over Root's focus traversal.
                    .on_action(cx.listener(|s, _: &SendTab, _, cx| s.input(vec![b'\t'], cx)))
                    .on_action(
                        cx.listener(|s, _: &SendBackTab, _, cx| s.input(b"\x1b[Z".to_vec(), cx)),
                    )
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, e: &MouseDownEvent, window, cx| {
                            s.focus.focus(window);
                            let point = s.cell(e.position);
                            // ⌘-click opens a link rather than starting a selection.
                            if e.modifiers.platform {
                                if let Some((_, url)) = s.link_at(point) {
                                    cx.open_url(&url);
                                    return;
                                }
                            }
                            let ty = if e.click_count >= 3 {
                                SelectionType::Lines
                            } else if e.click_count == 2 {
                                SelectionType::Semantic
                            } else {
                                SelectionType::Simple
                            };
                            s.term.lock().selection =
                                Some(Selection::new(ty, point, Direction::Left));
                            s.selecting = true;
                            s.drag_at = e.position;
                            cx.notify();
                        }),
                    )
                    .on_modifiers_changed(cx.listener(|s, e: &ModifiersChangedEvent, _, cx| {
                        s.hover_link(e.modifiers.platform, cx)
                    }))
                    .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                        s.pointer = Some(e.position);
                        s.hover_link(e.modifiers.platform && e.pressed_button.is_none(), cx);
                    }))
                    .on_hover(cx.listener(|s, hovered: &bool, _, cx| {
                        if !hovered {
                            s.pointer = None;
                            s.hover_link(false, cx);
                        }
                    }))
                    .when(self.link.is_some(), |s| s.cursor_pointer())
                    .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
                        let delta = match e.delta {
                            ScrollDelta::Lines(p) => p.y,
                            ScrollDelta::Pixels(p) => f32::from(p.y) / HEIGHT,
                        };
                        if s.term.lock().mode().contains(TermMode::ALT_SCREEN) {
                            let key = if delta > 0. { b"\x1bOA" } else { b"\x1bOB" };
                            s.input(key.repeat(delta.abs().ceil().min(20.) as usize), cx);
                        } else {
                            s.term
                                .lock()
                                .scroll_display(Scroll::Delta(delta.round() as i32));
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let font = crate::theme::mono_font();
                                let width = window
                                    .text_system()
                                    .advance(
                                        window.text_system().resolve_font(&font),
                                        px(crate::theme::mono_size()),
                                        'm',
                                    )
                                    .map(|s| f32::from(s.width))
                                    .unwrap_or(8.);
                                entity.update(cx, |s, _| {
                                    s.bounds = bounds;
                                    s.cell_width = width;
                                    let size = GridSize {
                                        rows: (f32::from(bounds.size.height) / HEIGHT)
                                            .floor()
                                            .max(1.)
                                            as usize,
                                        cols: (f32::from(bounds.size.width) / width).floor().max(2.)
                                            as usize,
                                    };
                                    if size != s.size {
                                        s.size = size;
                                        s.term.lock().resize(size);
                                        let _ = s.notifier.0.send(Msg::Resize(size.window(width)));
                                    }
                                });
                            },
                            move |bounds, _, window, cx| {
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(bounds, painter.clone()),
                                    cx,
                                );
                                // A selection follows the pointer anywhere in the
                                // window, so it can be dragged past the edges.
                                let mover = painter.clone();
                                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                                    if phase != DispatchPhase::Bubble {
                                        return;
                                    }
                                    mover.update(cx, |s, cx| {
                                        if s.selecting {
                                            if e.pressed_button == Some(MouseButton::Left) {
                                                s.drag_select(e.position, cx);
                                            } else {
                                                s.selecting = false;
                                            }
                                        }
                                    });
                                });
                                let releaser = painter.clone();
                                window.on_mouse_event(move |e: &MouseUpEvent, _, _, cx| {
                                    if e.button == MouseButton::Left {
                                        releaser.update(cx, |s, _| s.selecting = false);
                                    }
                                });
                                painter.update(cx, |s, cx| {
                                    let term = s.term.lock();
                                    let content = term.renderable_content();
                                    let offset = content.display_offset as i32;
                                    let rows = s.size.rows;
                                    let cell_w = s.cell_width;
                                    let at = |row: i32, col: usize| {
                                        bounds.origin + point(px(col as f32 * cell_w), px(row as f32 * HEIGHT))
                                    };
                                    // Matches on screen, by row: the columns each covers
                                    // (inclusive) and whether it's the lit one.
                                    let mut hits: Vec<Vec<(usize, usize, bool)>> = vec![Vec::new(); rows];
                                    if let Some(f) = s.find.as_ref().filter(|f| f.open) {
                                        let (top, bottom) = (-offset, rows as i32 - 1 - offset);
                                        // Matches run top to bottom without overlapping.
                                        let first = f.matches.partition_point(|m| m.end().line.0 < top);
                                        let last = f.matches.partition_point(|m| m.start().line.0 <= bottom);
                                        for (i, m) in f.matches.iter().enumerate().take(last).skip(first) {
                                            let (a, b) = (m.start(), m.end());
                                            for line in a.line.0.max(top)..=b.line.0.min(bottom) {
                                                let from = if line == a.line.0 { a.column.0 } else { 0 };
                                                let to = if line == b.line.0 { b.column.0 } else { usize::MAX };
                                                hits[(line + offset) as usize].push((from, to, Some(i) == f.current));
                                            }
                                        }
                                    }
                                    let show_cursor = content.cursor.shape != CursorShape::Hidden
                                        && content.display_offset == 0
                                        && focus.is_focused(window)
                                        && !s.exited;
                                    // Runs along a row: (row, first column, past the last, what).
                                    let mut backgrounds: Vec<(i32, usize, usize, u32)> = Vec::new();
                                    let mut tints: Vec<(i32, usize, usize, bool)> = Vec::new();
                                    let mut texts: Vec<TextSpan> = Vec::new();
                                    let mut blocks: Vec<(Point<Pixels>, char, u32)> = Vec::new();
                                    for cell in content.display_iter {
                                        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                                            continue;
                                        }
                                        let row = cell.point.line.0 + offset;
                                        if row < 0 || row >= rows as i32 {
                                            continue;
                                        }
                                        let col = cell.point.column.0;
                                        let wide = cell.flags.contains(Flags::WIDE_CHAR);
                                        let end = col + if wide { 2 } else { 1 };
                                        let selected = content
                                            .selection
                                            .is_some_and(|r| r.contains(cell.point));
                                        let cursor = show_cursor && content.cursor.point == cell.point;
                                        let mut fg = ansi_color(cell.fg, colors);
                                        let mut bg = ansi_color(cell.bg, colors);
                                        if cell.flags.contains(Flags::INVERSE) {
                                            std::mem::swap(&mut fg, &mut bg);
                                        }
                                        if selected {
                                            bg = colors.selected;
                                        }
                                        if cursor {
                                            bg = colors.code;
                                            fg = colors.background;
                                        }
                                        // The grid's own background is already there.
                                        if bg != colors.background {
                                            extend_run(&mut backgrounds, row, col, end, bg);
                                        }
                                        if let Some(&(_, _, lit)) =
                                            hits[row as usize].iter().find(|(from, to, _)| (*from..=*to).contains(&col))
                                        {
                                            extend_run(&mut tints, row, col, end, lit);
                                        }
                                        if cell.flags.contains(Flags::HIDDEN) {
                                            continue;
                                        }
                                        // Block elements are drawn, not typeset: fonts
                                        // often lack them, and glyphs leave seams between
                                        // rows that break QR codes and bar art.
                                        if block_element(cell.c).is_some() {
                                            blocks.push((at(row, col), cell.c, fg));
                                            continue;
                                        }
                                        let underline = cell.flags.intersects(Flags::ALL_UNDERLINES)
                                            || s.link.as_ref().is_some_and(|(span, _)| span.contains(&cell.point));
                                        let style = SpanStyle {
                                            fg,
                                            bold: cell.flags.contains(Flags::BOLD),
                                            italic: cell.flags.contains(Flags::ITALIC),
                                            underline,
                                        };
                                        let zerowidth = cell.zerowidth().filter(|z| !z.is_empty());
                                        // Plain ASCII keeps to the grid when shaped as one
                                        // line in the monospace font; anything else (wide,
                                        // combining, fallback fonts) is set at its own cell.
                                        let joins = !wide
                                            && zerowidth.is_none()
                                            && (cell.c.is_ascii_graphic() || cell.c == ' ');
                                        if joins {
                                            if let Some(last) = texts
                                                .last_mut()
                                                .filter(|t| t.joins && t.row == row && t.end == col && t.style == style)
                                            {
                                                last.text.push(cell.c);
                                                last.end = end;
                                                continue;
                                            }
                                            // Nothing to see in a plain blank starting a span.
                                            if cell.c == ' ' && !underline {
                                                continue;
                                            }
                                        }
                                        let mut text = cell.c.to_string();
                                        if let Some(chars) = zerowidth {
                                            text.extend(chars);
                                        }
                                        texts.push(TextSpan { row, col, end, text, style, joins });
                                    }
                                    for (row, col, end, bg) in backgrounds {
                                        window.paint_quad(fill(
                                            Bounds::new(at(row, col), size(px((end - col) as f32 * cell_w), px(HEIGHT))),
                                            rgb(bg),
                                        ));
                                    }
                                    for (row, col, end, lit) in tints {
                                        window.paint_quad(fill(
                                            Bounds::new(at(row, col), size(px((end - col) as f32 * cell_w), px(HEIGHT))),
                                            if lit { current_tint } else { hit_tint },
                                        ));
                                    }
                                    for (origin, c, fg) in blocks {
                                        let Some((rects, alpha)) = block_element(c) else { continue };
                                        let mut color = rgb(fg);
                                        color.a *= alpha;
                                        for (x0, y0, x1, y1) in rects {
                                            let left = (f32::from(origin.x) + x0 * cell_w).round();
                                            let right = (f32::from(origin.x) + x1 * cell_w).round();
                                            let top = (f32::from(origin.y) + y0 * HEIGHT).round();
                                            let bottom = (f32::from(origin.y) + y1 * HEIGHT).round();
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(px(left), px(top)),
                                                    size(px(right - left), px(bottom - top)),
                                                ),
                                                color,
                                            ));
                                        }
                                    }
                                    for TextSpan { row, col, mut text, style, .. } in texts {
                                        // Trailing blanks of a plain span draw nothing.
                                        if !style.underline {
                                            text.truncate(text.trim_end_matches(' ').len());
                                        }
                                        if text.is_empty() {
                                            continue;
                                        }
                                        let mut font = crate::theme::mono_font();
                                        if style.bold {
                                            font.weight = FontWeight::BOLD;
                                        }
                                        if style.italic {
                                            font.style = FontStyle::Italic;
                                        }
                                        let run = TextRun {
                                            len: text.len(),
                                            font,
                                            color: rgb(style.fg).into(),
                                            background_color: None,
                                            underline: style.underline.then_some(UnderlineStyle {
                                                thickness: px(1.),
                                                color: Some(rgb(style.fg).into()),
                                                wavy: false,
                                            }),
                                            strikethrough: None,
                                        };
                                        let line = window.text_system().shape_line(
                                            text.into(),
                                            px(crate::theme::mono_size()),
                                            &[run],
                                            None,
                                        );
                                        let _ = line.paint(at(row, col), px(HEIGHT), window, cx);
                                    }
                                    if !s.marked.is_empty() && focus.is_focused(window) {
                                        let cursor = content.cursor.point;
                                        let origin = bounds.origin
                                            + point(
                                                px(cursor.column.0 as f32 * s.cell_width),
                                                px(cursor.line.0 as f32 * HEIGHT),
                                            );
                                        let run = TextRun {
                                            len: s.marked.len(),
                                            font: crate::theme::mono_font(),
                                            color: rgb(colors.code).into(),
                                            background_color: Some(rgb(colors.selected).into()),
                                            underline: Some(UnderlineStyle {
                                                thickness: px(1.),
                                                color: None,
                                                wavy: false,
                                            }),
                                            strikethrough: None,
                                        };
                                        let line = window.text_system().shape_line(
                                            s.marked.clone().into(),
                                            px(crate::theme::mono_size()),
                                            &[run],
                                            None,
                                        );
                                        let _ = line.paint(origin, px(HEIGHT), window, cx);
                                    }
                                });
                            },
                        )
                        .size_full(),
                    )
                    .child(self.scrollbar(cx)),
            )
            .children(find_bar)
    }
}

/// How a span of terminal text is set: cells join a span only when it matches.
#[derive(Clone, Copy, PartialEq)]
struct SpanStyle {
    fg: u32,
    bold: bool,
    italic: bool,
    underline: bool,
}

/// Text painted as one shaped line on a row, from `col` up to (not including) `end`.
struct TextSpan {
    row: i32,
    col: usize,
    end: usize,
    text: String,
    style: SpanStyle,
    /// Plain ASCII that following cells of the same style may join.
    joins: bool,
}

/// Grow the last run along a row to `end` when `col` continues it with the
/// same `what`, or start another.
fn extend_run<T: PartialEq>(runs: &mut Vec<(i32, usize, usize, T)>, row: i32, col: usize, end: usize, what: T) {
    match runs.last_mut() {
        Some(last) if last.0 == row && last.2 == col && last.3 == what => last.2 = end,
        _ => runs.push((row, col, end, what)),
    }
}

/// The rectangles (fractions of the cell: left, top, right, bottom) and
/// opacity that make up a Unicode block element (U+2580–U+259F).
fn block_element(c: char) -> Option<(Vec<(f32, f32, f32, f32)>, f32)> {
    const UL: (f32, f32, f32, f32) = (0., 0., 0.5, 0.5);
    const UR: (f32, f32, f32, f32) = (0.5, 0., 1., 0.5);
    const LL: (f32, f32, f32, f32) = (0., 0.5, 0.5, 1.);
    const LR: (f32, f32, f32, f32) = (0.5, 0.5, 1., 1.);
    const FULL: (f32, f32, f32, f32) = (0., 0., 1., 1.);
    let code = c as u32;
    let rects = match c {
        '▀' => vec![(0., 0., 1., 0.5)],
        '\u{2581}'..='\u{2587}' => {
            let n = (code - 0x2580) as f32 / 8.;
            vec![(0., 1. - n, 1., 1.)]
        }
        '█' => vec![FULL],
        '\u{2589}'..='\u{258F}' => {
            let n = (0x2590 - code) as f32 / 8.;
            vec![(0., 0., n, 1.)]
        }
        '▐' => vec![(0.5, 0., 1., 1.)],
        '░' => return Some((vec![FULL], 0.25)),
        '▒' => return Some((vec![FULL], 0.5)),
        '▓' => return Some((vec![FULL], 0.75)),
        '▔' => vec![(0., 0., 1., 0.125)],
        '▕' => vec![(0.875, 0., 1., 1.)],
        '▖' => vec![LL],
        '▗' => vec![LR],
        '▘' => vec![UL],
        '▙' => vec![UL, LL, LR],
        '▚' => vec![UL, LR],
        '▛' => vec![UL, UR, LL],
        '▜' => vec![UL, UR, LR],
        '▝' => vec![UR],
        '▞' => vec![UR, LL],
        '▟' => vec![UR, LL, LR],
        _ => return None,
    };
    Some((rects, 1.))
}

/// A URL without the punctuation that usually ends the sentence around it,
/// nor a closing bracket it doesn't open.
fn trim_url(text: &str) -> &str {
    let mut url = text;
    loop {
        let Some(last) = url.chars().last() else { return url };
        let unopened = |open, close| last == close && url.matches(open).count() < url.matches(close).count();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"') || unopened('(', ')') || unopened('[', ']') {
            url = &url[..url.len() - 1];
        } else {
            return url;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use alacritty_terminal::{event::VoidListener, vte::ansi::Processor};

    #[::core::prelude::v1::test]
    fn block_elements_are_drawn_as_rectangles() {
        assert_eq!(block_element('▀'), Some((vec![(0., 0., 1., 0.5)], 1.)));
        assert_eq!(block_element('▄'), Some((vec![(0., 0.5, 1., 1.)], 1.)));
        assert_eq!(block_element('▌'), Some((vec![(0., 0., 0.5, 1.)], 1.)));
        assert_eq!(block_element('▏'), Some((vec![(0., 0., 0.125, 1.)], 1.)));
        assert_eq!(block_element('▁'), Some((vec![(0., 0.875, 1., 1.)], 1.)));
        assert_eq!(block_element('a'), None);
    }

    #[::core::prelude::v1::test]
    fn the_thumb_shows_how_much_history_is_on_screen() {
        // No history: no bar.
        assert_eq!(thumb(500., 50, 0, 0), None);
        // A screen of 50 over 150 lines in all: a third of the track, at the bottom.
        let (top, height) = thumb(600., 50, 100, 0).unwrap();
        assert_eq!((top, height), (400., 200.));
        // Scrolled all the way up: at the top.
        assert_eq!(thumb(600., 50, 100, 100).unwrap().0, 0.);
        // Long histories keep a thumb big enough to grab.
        assert_eq!(thumb(600., 50, 100_000, 0).unwrap().1, MIN_THUMB);
    }

    #[::core::prelude::v1::test]
    fn urls_drop_the_punctuation_around_them() {
        assert_eq!(trim_url("https://example.com."), "https://example.com");
        assert_eq!(trim_url("https://example.com/a),"), "https://example.com/a");
        assert_eq!(trim_url("https://en.wikipedia.org/wiki/Rust_(language)"), "https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(trim_url("http://localhost:3000/"), "http://localhost:3000/");
    }

    #[::core::prelude::v1::test]
    fn dragging_the_thumb_maps_back_to_lines() {
        let (track, height, history) = (600., 200., 100);
        assert_eq!(offset_for(400., track, height, history), 0);
        assert_eq!(offset_for(0., track, height, history), 100);
        assert_eq!(offset_for(200., track, height, history), 50);
        // Past either end, it stops there.
        assert_eq!(offset_for(-50., track, height, history), 100);
        assert_eq!(offset_for(900., track, height, history), 0);
        // And back: where a thumb is drawn is where it scrolls to.
        for offset in [0, 13, 50, 99, 100] {
            let (top, h) = thumb(track, 50, history, offset).unwrap();
            assert_eq!(offset_for(top, track, h, history), offset);
        }
    }

    #[::core::prelude::v1::test]
    fn terminal_keys_follow_application_cursor_mode() {
        let key = |s| Keystroke::parse(s).unwrap();
        assert_eq!(key_bytes(&key("up"), false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(&key("up"), true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(&key("ctrl-c"), false).unwrap(), b"\x03");
        assert_eq!(key_bytes(&key("ctrl-space"), false).unwrap(), b"\0");
        assert_eq!(key_bytes(&key("ctrl-left"), true).unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(&key("shift-tab"), false).unwrap(), b"\x1b[Z");
    }

    #[::core::prelude::v1::test]
    fn macos_control_keys_with_text_still_reach_the_pty() {
        let mut enter = Keystroke::parse("enter").unwrap();
        enter.key_char = Some("\n".into());
        assert_eq!(key_bytes(&enter, false).unwrap(), b"\r");
        let mut tab = Keystroke::parse("tab").unwrap();
        tab.key_char = Some("\t".into());
        assert_eq!(key_bytes(&tab, false).unwrap(), b"\t");
        let mut text = Keystroke::parse("a").unwrap();
        text.key_char = Some("a".into());
        assert_eq!(key_bytes(&text, false), None);
    }

    #[::core::prelude::v1::test]
    fn paste_preserves_bracketed_content_and_normalizes_plain_newlines() {
        assert_eq!(paste("one\r\ntwo\n", false), "one\rtwo\r");
        assert_eq!(
            paste("one\ntwo\x1b[201~", true),
            "\x1b[200~one\ntwo[201~\x1b[201~"
        );
    }

    #[::core::prelude::v1::test]
    fn vt_grid_handles_color_unicode_alternate_screen_and_resize() {
        let mut term = Term::new(
            Config::default(),
            &GridSize { rows: 4, cols: 20 },
            VoidListener,
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, "\x1b[31mred\x1b[0m 界e\u{301}".as_bytes());
        assert_eq!(
            term.grid()[Line(0)][Column(0)].fg,
            Color::Named(NamedColor::Red)
        );
        assert!(
            term.grid()[Line(0)][Column(4)]
                .flags
                .contains(Flags::WIDE_CHAR)
        );
        parser.advance(&mut term, b"\x1b[?1049hTUI");
        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        parser.advance(&mut term, b"\x1b[?1049l");
        assert_eq!(term.grid()[Line(0)][Column(0)].c, 'r');
        term.resize(GridSize { rows: 6, cols: 40 });
        assert_eq!(term.columns(), 40);
        assert_eq!(term.screen_lines(), 6);
    }

    #[::core::prelude::v1::test]
    fn find_matches_text_literally_through_the_scrollback() {
        let mut term = Term::new(
            Config { scrolling_history: 100, ..Config::default() },
            &GridSize { rows: 3, cols: 20 },
            VoidListener,
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"cost $1.50\r\nError one\r\nok\r\nerror two\r\nlast");
        let find = |term: &Term<VoidListener>, needle: &str| {
            let mut regex = RegexSearch::new(&literal(needle)).unwrap();
            let start = CellPoint::new(term.topmost_line(), Column(0));
            let end = CellPoint::new(term.bottommost_line(), term.last_column());
            RegexIter::new(start, end, Direction::Right, term, &mut regex).collect::<Vec<_>>()
        };
        // Lowercase finds either case, including lines scrolled into history.
        let errors = find(&term, "error");
        assert_eq!(errors.len(), 2);
        assert!(errors[0].start().line < Line(0));
        assert!(errors[0].start() < errors[1].start());
        // Uppercase narrows it to that case.
        assert_eq!(find(&term, "Error").len(), 1);
        // Regex characters are just text.
        assert_eq!(find(&term, "$1.50").len(), 1);
        assert_eq!(find(&term, "1.5.").len(), 0);
    }

    #[::core::prelude::v1::test]
    fn pty_runs_a_real_shell_in_the_requested_directory() {
        let (tx, _rx) = unbounded();
        let listener = Listener(tx);
        let size = GridSize {
            rows: 10,
            cols: 100,
        };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let options = tty::Options {
            shell: Some(tty::Shell::new(
                "/bin/sh".into(),
                vec![
                    "-c".into(),
                    r#"read -r command; eval "$command"; test -t 0 && test -t 1 && printf 'PTY_OK '; pwd; stty size"#.into(),
                ],
            )),
            working_directory: Some(PathBuf::from("/private/tmp")),
            drain_on_exit: true,
            ..Default::default()
        };
        let pty = tty::new(&options, size.window(8.), 0).expect("allocate PTY");
        let io = EventLoop::new(term.clone(), listener, pty, true, false).unwrap();
        let sender = io.channel();
        let thread = io.spawn();
        let mut enter = Keystroke::parse("enter").unwrap();
        enter.key_char = Some("\n".into());
        let mut command = b"printf '%s%s' ENTER _OK".to_vec();
        command.extend(key_bytes(&enter, false).unwrap());
        sender.send(Msg::Input(command.into())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut output;
        loop {
            output = term
                .lock()
                .renderable_content()
                .display_iter
                .map(|c| c.c)
                .collect::<String>();
            if output.contains("ENTER_OK")
                && output.contains("PTY_OK /private/tmp")
                && output.contains("10 100")
            {
                break;
            }
            if Instant::now() >= deadline {
                let _ = sender.send(Msg::Shutdown);
                panic!("PTY output missing: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = sender.send(Msg::Shutdown);
        thread.join().unwrap();
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        actual: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16: Vec<_> = self.marked.encode_utf16().collect();
        let range = range.start.min(utf16.len())..range.end.min(utf16.len());
        *actual = Some(range.clone());
        Some(String::from_utf16_lossy(&utf16[range]))
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }
    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        self.input(text.as_bytes().to_vec(), cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.into();
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.term.lock().grid().cursor.point;
        Some(Bounds::new(
            self.bounds.origin
                + point(
                    px(cursor.column.0 as f32 * self.cell_width),
                    px(cursor.line.0 as f32 * HEIGHT),
                ),
            size(px(self.cell_width), px(HEIGHT)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}
