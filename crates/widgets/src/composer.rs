//! The chat composer: a text input written for chat, where files, snippets and
//! quotes sit in the text as chips. A chip is one character of the text (see
//! [`doc`]) and a box of its own width in the layout (see [`layout`]), so it
//! wraps, scrolls, selects and deletes as a whole, and is never drawn over
//! text standing in for it.
//!
//! It keeps the input's key context (`Input`) and actions, so the app's
//! bindings and the menus that capture keys before it work as they did.
pub mod doc;
pub mod layout;

use crate::mention::FileMention;
use crate::theme::{mono_size, palette};
use doc::{Content, Doc, EditKind, OBJ};
use gpui::*;
use gpui_component::{
    ActiveTheme as _,
    actions::{SelectDown, SelectLeft, SelectRight, SelectUp},
    input::{
        Backspace, Copy, Cut, Delete, DeleteToBeginningOfLine, DeleteToEndOfLine, DeleteToNextWordEnd, DeleteToPreviousWordStart,
        Enter, InputEvent, MoveDown, MoveEnd, MoveHome, MoveLeft, MovePageDown, MovePageUp, MoveRight, MoveToEnd, MoveToEndOfLine,
        MoveToNextWord, MoveToPreviousWord, MoveToStart, MoveToStartOfLine, MoveUp, Paste, Redo, SelectAll, SelectToEnd,
        SelectToEndOfLine, SelectToNextWordEnd, SelectToPreviousWordStart, SelectToStart, SelectToStartOfLine, ShowCharacterPalette,
        Undo,
    },
};
use layout::Layout;
use serde::{Deserialize, Serialize};
use std::{ops::Range, rc::Rc, time::Duration};

/// What the composer holds: its text and the chips in it.
pub type Draft = Content<FileMention>;

/// A chip's box: padding, icon, gap before the name, and room around it.
const CHIP_PAD_LEFT: f32 = 8.;
const CHIP_ICON: f32 = 12.;
const CHIP_GAP: f32 = 4.;
const CHIP_PAD_RIGHT: f32 = 10.;
const CHIP_MARGIN: f32 = 3.;
const BLINK: Duration = Duration::from_millis(530);
/// The largest a hovered image's preview is drawn, and its gap above the chip.
const PREVIEW_MAX: Size<f32> = Size { width: 320., height: 220. };
const PREVIEW_GAP: f32 = 6.;

/// What the layout was made for, so it's only made again when that changes.
#[derive(Clone, PartialEq)]
struct LayoutKey {
    revision: u64,
    width: Pixels,
    font: Font,
    size: Pixels,
    line_height: Pixels,
    mono: Font,
    mono_size: f32,
}

pub struct Composer {
    focus: FocusHandle,
    doc: Doc<FileMention>,
    placeholder: SharedString,
    min_rows: usize,
    max_rows: usize,
    /// Goes up with every change to the content.
    revision: u64,
    layout: Option<(LayoutKey, Rc<Layout>)>,
    /// Where the text was last painted, in the window.
    bounds: Option<Bounds<Pixels>>,
    scroll: Pixels,
    /// Bring the caret into view at the next paint.
    autoscroll: bool,
    /// Where vertical moves aim, kept across rows of different lengths.
    goal_x: Option<Pixels>,
    /// A press is held, extending the selection from `drag_from`.
    drag: Option<Range<usize>>,
    caret_on: bool,
    blink_epoch: usize,
    /// Whether the composer has focus, so the caret blinks only then.
    focused: bool,
    /// Each chip's box as last painted, in the window, by its index.
    chip_boxes: Vec<(usize, Bounds<Pixels>)>,
    /// The chip under the pointer, and its box.
    hovered: Option<(usize, Bounds<Pixels>)>,
    /// The slash commands on offer, so one typed at the start shows as such.
    pub commands: Vec<String>,
}

impl EventEmitter<InputEvent> for Composer {}

/// A right-click in the composer, at this point in the window: the
/// workspace answers with the edit menu.
pub struct ContextMenu(pub Point<Pixels>);

impl EventEmitter<ContextMenu> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A chip as it goes on the clipboard, so a copy pasted back in is a chip again.
#[derive(Serialize, Deserialize)]
struct ClipChip {
    label: String,
    sent: String,
    reference: String,
    icon: String,
    #[serde(default)]
    image: Option<std::path::PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Clip {
    text: String,
    chips: Vec<ClipChip>,
}

impl Composer {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, |s, _, cx| {
            s.focused = true;
            s.wake_caret(cx);
            cx.emit(InputEvent::Focus);
        })
        .detach();
        cx.on_blur(&focus, window, |s, _, cx| {
            // Stop blinking: every blink redraws the whole window.
            s.focused = false;
            s.blink_epoch += 1;
            s.drag = None;
            s.doc.marked = None;
            cx.emit(InputEvent::Blur);
            cx.notify();
        })
        .detach();
        Self {
            focus,
            doc: Doc::default(),
            placeholder: SharedString::default(),
            min_rows: 1,
            max_rows: 12,
            revision: 0,
            layout: None,
            bounds: None,
            scroll: px(0.),
            autoscroll: false,
            goal_x: None,
            drag: None,
            caret_on: true,
            blink_epoch: 0,
            focused: false,
            chip_boxes: Vec::new(),
            hovered: None,
            commands: Vec::new(),
        }
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Grow with the text from `min` rows to `max`, then scroll.
    pub fn rows(mut self, min: usize, max: usize) -> Self {
        self.min_rows = min.max(1);
        self.max_rows = max.max(self.min_rows);
        self
    }

    /// The text, with each chip as an object-replacement character.
    pub fn value(&self) -> &str {
        self.doc.text()
    }

    pub fn content(&self) -> &Draft {
        self.doc.content()
    }

    pub fn chips(&self) -> &[FileMention] {
        self.doc.chips()
    }

    /// What's selected, chips and all.
    #[cfg(any(test, feature = "test-support"))]
    pub fn selected(&self) -> Draft {
        self.doc.content().slice(self.doc.selection())
    }

    /// Where chip `index` was last painted, in the window.
    #[cfg(any(test, feature = "test-support"))]
    pub fn chip_box(&self, index: usize) -> Option<Bounds<Pixels>> {
        self.chip_boxes.iter().find(|(i, _)| *i == index).map(|(_, b)| *b)
    }

    /// The picture being previewed for a hovered chip.
    #[cfg(any(test, feature = "test-support"))]
    pub fn previewing(&self) -> Option<std::path::PathBuf> {
        let (index, _) = self.hovered?;
        self.doc.chips().get(index)?.image.clone()
    }

    /// The caret, in bytes.
    pub fn cursor(&self) -> usize {
        self.doc.cursor()
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn focus(&mut self, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus);
    }

    /// Replace everything, caret at the end.
    pub fn set_content(&mut self, content: Draft, cx: &mut Context<Self>) {
        self.doc.set(content);
        self.scroll = px(0.);
        self.changed(cx);
    }

    pub fn set_value(&mut self, text: impl AsRef<str>, _: &mut Window, cx: &mut Context<Self>) {
        self.set_content(Content::plain(text.as_ref()), cx);
    }

    /// Put `with` in place of `range` (bytes), the caret after it.
    pub fn replace(&mut self, range: Range<usize>, with: Draft, cx: &mut Context<Self>) {
        self.doc.replace(range, with, EditKind::Other);
        self.changed(cx);
    }

    /// Put `with` in place of the selection.
    pub fn insert_content(&mut self, with: Draft, cx: &mut Context<Self>) {
        self.replace(self.doc.selection(), with, cx);
    }

    /// Typed text in place of the selection.
    pub fn insert(&mut self, text: impl AsRef<str>, _: &mut Window, cx: &mut Context<Self>) {
        self.insert_text(text.as_ref(), cx);
    }

    fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let kind = if text.chars().count() == 1 { EditKind::Typing } else { EditKind::Other };
        self.doc.insert(text, kind);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        // Chips may have moved or gone; the pointer finds them again when it moves.
        self.hovered = None;
        self.goal_x = None;
        self.moved(cx);
        cx.emit(InputEvent::Change);
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        self.autoscroll = true;
        self.wake_caret(cx);
        cx.notify();
    }

    /// Show the caret now, and blink it while it's left alone.
    fn wake_caret(&mut self, cx: &mut Context<Self>) {
        self.caret_on = true;
        self.blink_epoch += 1;
        if !self.focused {
            return;
        }
        let epoch = self.blink_epoch;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let going = this
                    .update(cx, |s, cx| {
                        if s.blink_epoch != epoch {
                            return false;
                        }
                        s.caret_on = !s.caret_on;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
        })
        .detach();
    }

    fn select_to(&mut self, byte: usize, cx: &mut Context<Self>) {
        self.doc.select_to(byte);
        self.goal_x = None;
        self.moved(cx);
    }

    fn move_to(&mut self, byte: usize, cx: &mut Context<Self>) {
        self.doc.move_to(byte);
        self.goal_x = None;
        self.moved(cx);
    }

    fn delete_to(&mut self, to: usize, cx: &mut Context<Self>) {
        if self.doc.delete_to(to) {
            self.changed(cx);
        }
    }

    // Rows, for moves that go by what's on screen.

    fn current_layout(&self) -> Option<Rc<Layout>> {
        self.layout.as_ref().map(|(_, l)| l.clone())
    }

    fn row_start(&self, byte: usize) -> usize {
        match self.current_layout() {
            Some(l) => l.rows[l.row_of(byte)].range.start,
            None => self.doc.line_around(byte).start,
        }
    }

    fn row_end(&self, byte: usize) -> usize {
        match self.current_layout() {
            Some(l) => l.offset_in_row(l.row_of(byte), Pixels::MAX, self.doc.text()),
            None => self.doc.line_around(byte).end,
        }
    }

    /// The caret moved a row up or down, aiming for the same x.
    fn vertical(&mut self, down: bool) -> usize {
        let cursor = self.doc.cursor();
        let Some(l) = self.current_layout() else {
            return if down { self.doc.text().len() } else { 0 };
        };
        let row = l.row_of(cursor);
        let x = *self.goal_x.get_or_insert_with(|| l.x_of(row, cursor));
        match (down, row) {
            (false, 0) => 0,
            (true, r) if r + 1 >= l.rows.len() => self.doc.text().len(),
            (false, r) => l.offset_in_row(r - 1, x, self.doc.text()),
            (true, r) => l.offset_in_row(r + 1, x, self.doc.text()),
        }
    }

    fn vertical_move(&mut self, down: bool, extend: bool, cx: &mut Context<Self>) {
        let goal = self.goal_x;
        let to = self.vertical(down);
        let kept = self.goal_x.or(goal);
        if extend { self.doc.select_to(to) } else { self.doc.move_to(to) }
        self.goal_x = kept;
        self.moved(cx);
    }

    // Actions.

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.prev_char(self.doc.cursor());
        self.delete_to(to, cx);
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.next_char(self.doc.cursor());
        self.delete_to(to, cx);
    }

    fn delete_word_back(&mut self, _: &DeleteToPreviousWordStart, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.prev_word(self.doc.cursor());
        self.delete_to(to, cx);
    }

    fn delete_word_forward(&mut self, _: &DeleteToNextWordEnd, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.next_word(self.doc.cursor());
        self.delete_to(to, cx);
    }

    fn delete_line_back(&mut self, _: &DeleteToBeginningOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.doc.cursor();
        let start = self.row_start(cursor);
        // At a row's start already, take the newline before it.
        let to = if start == cursor { self.doc.prev_char(cursor) } else { start };
        self.delete_to(to, cx);
    }

    fn delete_line_forward(&mut self, _: &DeleteToEndOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.doc.cursor();
        let end = self.row_end(cursor);
        let to = if end == cursor { self.doc.next_char(cursor) } else { end };
        self.delete_to(to, cx);
    }

    fn enter(&mut self, action: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        if !action.secondary {
            self.doc.insert("\n", EditKind::Other);
            self.changed(cx);
        }
        cx.emit(InputEvent::PressEnter { secondary: action.secondary });
    }

    fn left(&mut self, _: &MoveLeft, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.doc.selection();
        let to = if sel.is_empty() { self.doc.prev_char(sel.start) } else { sel.start };
        self.move_to(to, cx);
    }

    fn right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.doc.selection();
        let to = if sel.is_empty() { self.doc.next_char(sel.end) } else { sel.end };
        self.move_to(to, cx);
    }

    fn up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical_move(false, false, cx);
    }

    fn down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical_move(true, false, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.prev_char(self.doc.cursor());
        self.select_to(to, cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.next_char(self.doc.cursor());
        self.select_to(to, cx);
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical_move(false, true, cx);
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical_move(true, true, cx);
    }

    fn home(&mut self, _: &MoveHome, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_start(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn end(&mut self, _: &MoveEnd, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_end(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn line_start(&mut self, _: &MoveToStartOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_start(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn line_end(&mut self, _: &MoveToEndOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_end(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn select_line_start(&mut self, _: &SelectToStartOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_start(self.doc.cursor());
        self.select_to(to, cx);
    }

    fn select_line_end(&mut self, _: &SelectToEndOfLine, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.row_end(self.doc.cursor());
        self.select_to(to, cx);
    }

    fn start(&mut self, _: &MoveToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end_of_text(&mut self, _: &MoveToEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.doc.text().len(), cx);
    }

    fn page_up(&mut self, _: &MovePageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn page_down(&mut self, _: &MovePageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.doc.text().len(), cx);
    }

    fn select_start(&mut self, _: &SelectToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectToEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.doc.text().len(), cx);
    }

    fn word_left(&mut self, _: &MoveToPreviousWord, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.prev_word(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn word_right(&mut self, _: &MoveToNextWord, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.next_word(self.doc.cursor());
        self.move_to(to, cx);
    }

    fn select_word_left(&mut self, _: &SelectToPreviousWordStart, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.prev_word(self.doc.cursor());
        self.select_to(to, cx);
    }

    fn select_word_right(&mut self, _: &SelectToNextWordEnd, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.doc.next_word(self.doc.cursor());
        self.select_to(to, cx);
    }

    pub fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.doc.select_all();
        self.moved(cx);
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if self.doc.undo() {
            self.changed(cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.doc.redo() {
            self.changed(cx);
        }
    }

    fn character_palette(&mut self, _: &ShowCharacterPalette, window: &mut Window, _: &mut Context<Self>) {
        window.show_character_palette();
    }

    /// The selection as other apps take it: each chip as what the agent would get.
    fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        let sel = self.doc.selection();
        if sel.is_empty() {
            return false;
        }
        let part = self.doc.content().slice(sel);
        let plain = part.render(|m| m.sent.clone());
        let clip = Clip {
            text: part.text.clone(),
            chips: part
                .chips
                .iter()
                .map(|m| ClipChip {
                    label: m.label.clone(),
                    sent: m.sent.clone(),
                    reference: m.reference.clone(),
                    icon: m.icon.to_string(),
                    image: m.image.clone(),
                })
                .collect(),
        };
        cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(plain, clip));
        true
    }

    pub fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    pub fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_selection(cx) {
            self.delete_to(self.doc.cursor(), cx);
        }
    }

    pub fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        // Copied from a composer: the chips come back as chips.
        if let Some(clip) = item.entries().first().and_then(|e| match e {
            ClipboardEntry::String(s) => s.metadata_json::<Clip>(),
            _ => None,
        }) && clip.text.matches(OBJ).count() == clip.chips.len()
        {
            let chips = clip
                .chips
                .into_iter()
                .map(|c| FileMention { label: c.label, sent: c.sent, reference: c.reference, icon: c.icon.into(), image: c.image })
                .collect();
            self.insert_content(Content { text: clip.text.replace("\r\n", "\n"), chips }, cx);
            return;
        }
        if let Some(text) = item.text() {
            self.insert_text(&text, cx);
        }
    }

    // The pointer.

    fn offset_for(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(l)) = (self.bounds, self.current_layout()) else { return self.doc.text().len() };
        let local = position - bounds.origin;
        l.offset_at(local.x, local.y + self.scroll, self.doc.text())
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let at = self.offset_for(e.position);
        let unit = match e.click_count {
            1 => at..at,
            2 => self.doc.word_around(at),
            _ => self.doc.line_around(at),
        };
        if e.modifiers.shift && e.click_count == 1 {
            self.doc.select_to(at);
            self.drag = Some(self.doc.anchor()..self.doc.anchor());
        } else {
            self.doc.select(unit.start, unit.end);
            self.drag = Some(unit);
        }
        self.goal_x = None;
        self.moved(cx);
    }

    /// A right-click puts the caret where it lands, unless that's in the
    /// selection, which the menu then acts on.
    fn right_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let at = self.offset_for(e.position);
        let sel = self.doc.selection();
        if sel.is_empty() || !(sel.start..=sel.end).contains(&at) {
            self.doc.select(at, at);
            self.goal_x = None;
            self.moved(cx);
        }
        cx.stop_propagation();
        cx.emit(ContextMenu(e.position));
    }

    /// Whether some text or chips are selected, for the menu to cut or copy.
    pub fn has_selection(&self) -> bool {
        !self.doc.selection().is_empty()
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let hovered = if e.pressed_button.is_some() {
            None
        } else {
            self.chip_boxes.iter().copied().find(|(_, b)| b.contains(&e.position))
        };
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
        let Some(from) = self.drag.clone() else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let at = self.offset_for(e.position);
        // Dragging after a double or triple click keeps what it selected whole.
        if at < from.start {
            self.doc.select(from.end, at);
        } else {
            self.doc.select(from.start, at.max(from.end));
        }
        self.moved(cx);
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = None;
    }

    fn hover(&mut self, inside: &bool, _: &mut Window, cx: &mut Context<Self>) {
        if !inside && self.hovered.take().is_some() {
            cx.notify();
        }
    }

    /// The hovered chip's picture or comment, above it with its bottom-left at the chip's top-left.
    fn preview(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let (index, chip) = self.hovered?;
        let mention = self.doc.chips().get(index)?;
        // A comment's chip shows what was said.
        let card = match crate::mention::Comment::from_reference(&mention.reference) {
            Some(comment) => comment_card(&comment, palette(cx)),
            None => image_card(mention.image.as_deref()?, window, cx)?,
        };
        Some(chip_preview(chip, card))
    }

    fn scroll_wheel(&mut self, e: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = self.current_layout() else { return };
        let view = self.bounds.map_or(px(0.), |b| b.size.height);
        let most = (l.height() - view).max(px(0.));
        if most <= px(0.) {
            return;
        }
        let dy = e.delta.pixel_delta(window.line_height()).y;
        let scroll = (self.scroll - dy).clamp(px(0.), most);
        if scroll != self.scroll {
            self.scroll = scroll;
            self.hovered = None;
            cx.stop_propagation();
            cx.notify();
        }
    }

    // Layout.

    fn layout_for(&mut self, key: LayoutKey, window: &mut Window) -> Rc<Layout> {
        if let Some((k, l)) = &self.layout
            && *k == key
        {
            return l.clone();
        }
        let run = |len: usize, font: Font| TextRun { len, font, color: black(), background_color: None, underline: None, strikethrough: None };
        let text_system = window.text_system().clone();
        let chip_font = key.mono.clone();
        let chips = self.doc.chips();
        let l = layout::layout(
            self.doc.text(),
            Some(key.width),
            key.line_height,
            &mut |s| {
                let line = text_system.shape_line(s.to_string().into(), key.size, &[run(s.len(), key.font.clone())], None);
                s.char_indices().map(|(i, _)| line.x_for_index(i)).chain([line.width]).collect()
            },
            &mut |i| {
                let label = chips.get(i).map_or(String::new(), |m| m.label.clone());
                let line = text_system.shape_line(label.clone().into(), px(key.mono_size), &[run(label.len(), chip_font.clone())], None);
                px(CHIP_PAD_LEFT + CHIP_ICON + CHIP_GAP + CHIP_PAD_RIGHT + CHIP_MARGIN * 2.) + line.width
            },
        );
        let l = Rc::new(l);
        self.layout = Some((key, l.clone()));
        l
    }
}

impl EntityInputHandler for Composer {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let text = self.doc.text();
        let range = from_utf16(text, range.start)..from_utf16(text, range.end);
        actual.replace(to_utf16(text, range.start)..to_utf16(text, range.end));
        Some(text[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let text = self.doc.text();
        let sel = self.doc.selection();
        Some(UTF16Selection { range: to_utf16(text, sel.start)..to_utf16(text, sel.end), reversed: self.doc.reversed() })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let text = self.doc.text();
        self.doc.marked.as_ref().map(|r| to_utf16(text, r.start)..to_utf16(text, r.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.doc.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.input_range(range);
        let kind = if text.chars().count() == 1 && self.doc.marked.is_none() { EditKind::Typing } else { EditKind::Other };
        self.doc.replace(range, Content::plain(text), kind);
        self.changed(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.input_range(range);
        let selected = selected.map(|r| from_utf16(text, r.start)..from_utf16(text, r.end));
        self.doc.compose(range, text, selected);
        self.changed(cx);
    }

    fn bounds_for_range(&mut self, range: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let l = self.current_layout()?;
        let text = self.doc.text();
        let (x, y) = l.point_of(from_utf16(text, range.start));
        let origin = bounds.origin + point(x, y - self.scroll);
        Some(Bounds { origin, size: size(px(1.), l.line_height) })
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(to_utf16(self.doc.text(), self.offset_for(point)))
    }
}

impl Composer {
    /// The input method's range in bytes: as given, or the marked text, or the selection.
    fn input_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        let text = self.doc.text();
        range
            .map(|r| from_utf16(text, r.start)..from_utf16(text, r.end))
            .or(self.doc.marked.clone())
            .unwrap_or(self.doc.selection())
    }
}

fn to_utf16(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].encode_utf16().count()
}

fn from_utf16(text: &str, units: usize) -> usize {
    let mut count = 0;
    for (i, c) in text.char_indices() {
        if count >= units {
            return i;
        }
        count += c.len_utf16();
    }
    text.len()
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.preview(window, cx);
        div()
            .id("composer-text")
            .debug_selector(|| "composer-text".into())
            .key_context("Input")
            .track_focus(&self.focus)
            .w_full()
            .cursor(CursorStyle::IBeam)
            .text_sm()
            // Room for the chips' pills, so ones on wrapped lines don't touch.
            .line_height(rems(1.5))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_back))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::delete_line_back))
            .on_action(cx.listener(Self::delete_line_forward))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::line_start))
            .on_action(cx.listener(Self::line_end))
            .on_action(cx.listener(Self::select_line_start))
            .on_action(cx.listener(Self::select_line_end))
            .on_action(cx.listener(Self::start))
            .on_action(cx.listener(Self::end_of_text))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_start))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::character_palette))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::scroll_wheel))
            .on_hover(cx.listener(Self::hover))
            .child(ComposerElement { composer: cx.entity() })
            .children(preview)
    }
}

/// Lays out and paints the composer's text, chips, selection and caret.
struct ComposerElement {
    composer: Entity<Composer>,
}

impl IntoElement for ComposerElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

struct Look {
    font: Font,
    size: Pixels,
    line_height: Pixels,
    color: Hsla,
}

fn text_style(window: &Window) -> Look {
    let style = window.text_style();
    let rem = window.rem_size();
    Look { font: style.font(), size: style.font_size.to_pixels(rem), line_height: style.line_height_in_pixels(rem), color: style.color }
}

fn key(revision: u64, width: Pixels, style: &Look) -> LayoutKey {
    LayoutKey {
        revision,
        width,
        font: style.font.clone(),
        size: style.size,
        line_height: style.line_height,
        mono: crate::theme::mono_font(),
        mono_size: mono_size(),
    }
}

struct Chip {
    bounds: Bounds<Pixels>,
    icon: SharedString,
    label: ShapedLine,
    selected: bool,
}

struct Painted {
    text: Vec<(Point<Pixels>, ShapedLine)>,
    chips: Vec<Chip>,
    selection: Vec<Bounds<Pixels>>,
    caret: Option<Bounds<Pixels>>,
}

impl Element for ComposerElement {
    type RequestLayoutState = ();
    type PrepaintState = Painted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let style = text_style(window);
        let composer = self.composer.clone();
        let (min, max) = {
            let c = composer.read(cx);
            (c.min_rows, c.max_rows)
        };
        let mut layout_style = gpui::Style::default();
        layout_style.size.width = relative(1.).into();
        let id = window.request_measured_layout(layout_style, move |known, available, window, cx| {
            let width = match (known.width, available.width) {
                (Some(w), _) | (None, AvailableSpace::Definite(w)) => w,
                // Asked how wide it would like to be, before its width is
                // known: no wider than it's given. Claiming all the width
                // there is starved the panel beside the chat of its own, and
                // the commit field there was laid out 0px wide.
                _ => return size(px(0.), style.line_height * min as f32),
            };
            let rows = composer.update(cx, |c, _| {
                let key = key(c.revision, width, &style);
                c.layout_for(key, window).rows.len()
            });
            let rows = rows.clamp(min, max);
            size(width, style.line_height * rows as f32)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Painted {
        let style = text_style(window);
        let colors = palette(cx);
        let focused = self.composer.read(cx).focus.is_focused(window);
        self.composer.update(cx, |c, _| {
            let l = c.layout_for(key(c.revision, bounds.size.width, &style), window);
            // Keep the caret in view, and the scroll within the text.
            let most = (l.height() - bounds.size.height).max(px(0.));
            if std::mem::take(&mut c.autoscroll) {
                let (_, y) = l.point_of(c.doc.cursor());
                if y < c.scroll {
                    c.scroll = y;
                } else if y + l.line_height > c.scroll + bounds.size.height {
                    c.scroll = y + l.line_height - bounds.size.height;
                }
            }
            c.scroll = c.scroll.clamp(px(0.), most);
            c.bounds = Some(bounds);
            c.chip_boxes.clear();
            let origin = bounds.origin - point(px(0.), c.scroll);
            let text = c.doc.text();
            let mut painted = Painted { text: Vec::new(), chips: Vec::new(), selection: Vec::new(), caret: None };

            if text.is_empty() {
                let run = TextRun { len: c.placeholder.len(), font: style.font.clone(), color: rgb(colors.quiet).into(), background_color: None, underline: None, strikethrough: None };
                let line = window.text_system().shape_line(c.placeholder.clone(), style.size, &[run], None);
                painted.text.push((origin, line));
            }

            let sel = c.doc.selection();
            let marked = c.doc.marked.clone();
            // Each known slash command, wherever it starts a word, `/` included.
            let mut command: Vec<Range<usize>> = Vec::new();
            let mut at = 0;
            for word in text.split_inclusive(char::is_whitespace) {
                let name = word.trim_end_matches(char::is_whitespace);
                if name.strip_prefix('/').is_some_and(|n| c.commands.iter().any(|known| known == n)) {
                    command.push(at..at + name.len());
                }
                at += word.len();
            }
            let visible = |row: usize| {
                let top = l.line_height * row as f32 - c.scroll;
                top + l.line_height >= px(0.) && top <= bounds.size.height
            };
            for (i, row) in l.rows.iter().enumerate() {
                if !visible(i) {
                    continue;
                }
                let top = origin.y + l.line_height * i as f32;
                for f in &row.fragments {
                    let at = point(origin.x + f.x, top);
                    match f.chip {
                        Some(index) => {
                            let m = &c.doc.chips()[index];
                            let label_run = TextRun { len: m.label.len(), font: crate::theme::mono_font(), color: rgb(colors.text).into(), background_color: None, underline: None, strikethrough: None };
                            let label = window.text_system().shape_line(m.label.clone().into(), px(mono_size()), &[label_run], None);
                            let inset = px(CHIP_MARGIN);
                            let chip = Bounds::from_corners(at + point(inset, px(1.)), point(at.x + f.width - inset, top + l.line_height - px(1.)));
                            // Only the part inside the composer can be hovered.
                            let shown = chip.intersect(&bounds);
                            if shown.size.width > px(0.) && shown.size.height > px(0.) {
                                c.chip_boxes.push((index, chip));
                            }
                            painted.chips.push(Chip {
                                bounds: chip,
                                icon: m.icon.clone(),
                                label,
                                selected: sel.start <= f.range.start && f.range.end <= sel.end && !sel.is_empty(),
                            });
                        }
                        None => {
                            let s = &text[f.range.clone()];
                            let base = TextRun { len: 0, font: style.font.clone(), color: style.color, background_color: None, underline: None, strikethrough: None };
                            let clip = |r: Range<usize>| r.start.clamp(f.range.start, f.range.end)..r.end.clamp(f.range.start, f.range.end);
                            // Text being composed is underlined; a known command is pink.
                            let marked = marked.clone().map(clip).filter(|m| !m.is_empty());
                            let command: Vec<Range<usize>> = command.iter().cloned().map(clip).filter(|m| !m.is_empty()).collect();
                            let mut cuts = vec![f.range.start, f.range.end];
                            for r in marked.iter().chain(command.iter()) {
                                cuts.extend([r.start, r.end]);
                            }
                            cuts.sort();
                            cuts.dedup();
                            let underline = Some(UnderlineStyle { thickness: px(1.), color: Some(style.color), wavy: false });
                            let pink: Hsla = rgb(colors.pink).into();
                            let runs: Vec<TextRun> = cuts
                                .windows(2)
                                .map(|w| {
                                    let within = |r: &Option<Range<usize>>| r.as_ref().is_some_and(|r| r.start <= w[0] && w[1] <= r.end);
                                    TextRun {
                                        len: w[1] - w[0],
                                        color: if command.iter().any(|r| r.start <= w[0] && w[1] <= r.end) { pink } else { style.color },
                                        underline: if within(&marked) { underline } else { None },
                                        ..base.clone()
                                    }
                                })
                                .collect();
                            let line = window.text_system().shape_line(s.to_string().into(), style.size, &runs, None);
                            painted.text.push((at, line));
                        }
                    }
                }
            }

            if !sel.is_empty() {
                let newline = style.size * 0.3;
                for (row, left, right) in l.rects(sel.clone(), newline) {
                    if visible(row) {
                        let top = origin.y + l.line_height * row as f32;
                        painted.selection.push(Bounds::from_corners(point(origin.x + left, top), point(origin.x + right, top + l.line_height)));
                    }
                }
            } else if focused && c.caret_on {
                let (x, y) = l.point_of(c.doc.cursor());
                painted.caret = Some(Bounds { origin: origin + point(x, y), size: size(px(1.5), l.line_height) });
            }
            painted
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        painted: &mut Painted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.composer.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.composer.clone()), cx);
        let colors = palette(cx);
        let selection = cx.theme().selection;
        let caret = cx.theme().caret;
        let line_height = text_style(window).line_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for b in &painted.selection {
                window.paint_quad(fill(*b, selection));
            }
            for (at, line) in &painted.text {
                let _ = line.paint(*at, line_height, window, cx);
            }
            let ink: Hsla = rgb(colors.muted).into();
            // Pills on whole device pixels, so their edge is as crisp on every side.
            let scale = window.scale_factor();
            let snap = |v: Pixels| px((f32::from(v) * scale).round() / scale);
            for chip in &painted.chips {
                let b = Bounds::from_corners(
                    point(snap(chip.bounds.left()), snap(chip.bounds.top())),
                    point(snap(chip.bounds.right()), snap(chip.bounds.bottom())),
                );
                let border: Hsla = if chip.selected { rgb(colors.blue).into() } else { rgb(colors.border).into() };
                let fill_color: Hsla = if chip.selected { selection } else { rgb(colors.hover).into() };
                super::md::paint_pill(window, b, fill_color, border);
                let icon_at = point(b.left() + px(CHIP_PAD_LEFT - CHIP_MARGIN), b.center().y - px(CHIP_ICON / 2.));
                let _ = window.paint_svg(Bounds { origin: icon_at, size: size(px(CHIP_ICON), px(CHIP_ICON)) }, chip.icon.clone(), TransformationMatrix::unit(), ink, cx);
                let label_at = point(icon_at.x + px(CHIP_ICON + CHIP_GAP), b.top());
                let _ = chip.label.paint(label_at, b.size.height, window, cx);
            }
            if let Some(b) = painted.caret {
                window.paint_quad(fill(b, caret));
            }
        });
    }
}

/// A hovered chip's card, above it with its bottom-left at the chip's top-left,
/// or below it when there's no room above.
pub fn chip_preview(chip: Bounds<Pixels>, card: Div) -> AnyElement {
    deferred(ChipPreview { chip, card: card.into_any_element() }).with_priority(2).into_any_element()
}

/// The card a hovered chip shows, kept off the chip: it flips under the chip
/// rather than sliding over it when the window's top is too near, and slides
/// sideways only to stay in the window.
struct ChipPreview {
    /// The chip, in window coordinates.
    chip: Bounds<Pixels>,
    card: AnyElement,
}

impl IntoElement for ChipPreview {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ChipPreview {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, LayoutId) {
        let card = self.card.request_layout(window, cx);
        let style = Style { position: Position::Absolute, display: Display::Flex, ..Style::default() };
        (window.request_layout(style, [card], cx), card)
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, card: &mut LayoutId, window: &mut Window, cx: &mut App) {
        let size = window.layout_bounds(*card).size;
        let margin = px(8.);
        let gap = px(PREVIEW_GAP);
        let view = window.viewport_size();
        let above = self.chip.top() - gap - size.height;
        let below = self.chip.bottom() + gap;
        // Above if it fits; else below if that fits; else whichever side has
        // more room, held inside the window.
        let y = if above >= margin {
            above
        } else if below + size.height <= view.height - margin {
            below
        } else if self.chip.top() > view.height - self.chip.bottom() {
            above.max(margin)
        } else {
            below
        };
        let x = self.chip.left().min(view.width - margin - size.width).max(margin);
        let offset = point(x, y) - bounds.origin;
        window.with_element_offset(point(offset.x.round(), offset.y.round()), |window| self.card.prepaint(window, cx));
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut LayoutId, _: &mut (), window: &mut Window, cx: &mut App) {
        self.card.paint(window, cx);
    }
}

/// A picture as a hovered chip shows it, shrunk to fit and never grown.
/// Decoded through the asset cache, which draws the view again once it's
/// ready; until then, or if it's gone, there's nothing to show.
pub fn image_card(path: &std::path::Path, window: &mut Window, cx: &mut App) -> Option<Div> {
    if !path.is_file() {
        return None;
    }
    let picture = window.use_asset::<ImageAssetLoader>(&Resource::Path(path.into()), cx)?.ok()?;
    let natural = picture.size(0);
    let (w, h) = (natural.width.0.max(1) as f32, natural.height.0.max(1) as f32);
    // The box keeps the picture's shape.
    let scale = (PREVIEW_MAX.width / w).min(PREVIEW_MAX.height / h).min(1.);
    let colors = palette(cx);
    Some(
        div()
            .p_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(8.))
            .shadow_lg()
            .child(img(picture).w(px(w * scale)).h(px(h * scale)).rounded(px(5.))),
    )
}

/// A comment as its hover card shows it: what it's about, then what was said.
pub fn comment_card(comment: &crate::mention::Comment, colors: crate::theme::Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(300.))
        .px(px(12.))
        .py(px(10.))
        .gap(px(6.))
        .rounded(px(10.))
        .bg(rgb(colors.popover))
        .border_1()
        .border_color(rgb(colors.popover_border))
        .shadow_lg()
        .font_family(crate::theme::ui_font())
        .text_color(rgb(colors.text))
        .text_size(px(crate::theme::scaled_ui(13.)))
        .line_height(rems(1.45))
        // The quote at the text's size, set tighter, at most three lines.
        .child(
            div()
                .pl(px(8.))
                .border_l_2()
                .border_color(rgb(colors.rose))
                .text_color(rgb(colors.muted))
                .line_height(relative(1.2))
                .line_clamp(3)
                .child(comment.about.clone()),
        )
        .child(comment.text.clone())
}

