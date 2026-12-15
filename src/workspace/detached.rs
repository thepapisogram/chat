//! Windows of their own, out of the main one, for another display, say. Each
//! has a strip of tabs: files, and threads with a composer of their own. The
//! workspace still holds everything they show — a file's lines, Git marks,
//! editor and language server; a thread's turns and agent — and draws their
//! panes; a window is only a frame around them, redrawn whenever the
//! workspace changes.
//!
//! Tabs come in from the main window (Open in new window, or dragged out of
//! it), from other windows, and from Finder. Files drag the way macOS drags
//! them: out to Finder or any app, which takes a copy, and into Chat's own
//! windows as from Finder. A file tab let go where nothing takes it opens in
//! a window of its own there. Threads don't drag.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::input::InputEvent;
use gpui_component::{IconName, Root, Sizable, TitleBar, button::{Button, ButtonVariants}, tooltip::Tooltip};

/// What a window's tab holds.
#[derive(Clone, PartialEq, Debug)]
pub enum PopTab {
    File(PathBuf),
    /// A thread, by its saved id.
    Thread(i64),
}

/// A window of tabs, out of the main one.
pub(super) struct Popout {
    pub id: usize,
    /// `None` while the window is still opening.
    pub window: Option<AnyWindowHandle>,
    pub tabs: Vec<PopTab>,
    pub active: usize,
    /// The window has focus: a thread showing in it is being read.
    pub focused: bool,
    /// The thread tabs' scroll, and their composers by the thread's saved id.
    pub thread_scroll: ScrollHandle,
    pub inputs: HashMap<i64, Entity<InputState>>,
}

/// Files on the pointer in a drag macOS runs, which Finder and other apps
/// can take as well as Chat's own windows.
pub(super) struct NativeDrag {
    pub paths: Vec<PathBuf>,
    /// A file's tab, and the window it came from (`None` for the main one):
    /// let go where nothing takes it, it opens in a window of its own.
    pub tab: Option<(PopTab, Option<usize>)>,
    /// From the Files page: let go on it again, it moves rather than copies.
    pub from_files: bool,
}

/// What GPUI holds for a drag in the moment before macOS takes it over, and
/// draws for it: nothing, as macOS draws the file's icon under the pointer.
#[derive(Clone)]
pub(super) struct Dragged;

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The view at a popout window's root.
pub struct PopoutView {
    workspace: Entity<Workspace>,
    id: usize,
    title: String,
}

impl Workspace {
    pub(super) fn popout_index(&self, id: usize) -> Option<usize> {
        self.popouts.iter().position(|p| p.id == id)
    }

    /// The window holding `tab`, by id.
    pub(super) fn popout_with(&self, tab: &PopTab) -> Option<usize> {
        self.popouts.iter().find(|p| p.tabs.contains(tab)).map(|p| p.id)
    }

    /// Whether `path` is open in a window of its own.
    pub(super) fn in_popout(&self, path: &Path) -> bool {
        self.popouts.iter().any(|p| p.tabs.iter().any(|t| matches!(t, PopTab::File(f) if f == path)))
    }

    /// Threads showing in a window of their own, by saved id, with whether
    /// it's the tab showing in a window that has focus.
    pub(super) fn popout_threads(&self) -> impl Iterator<Item = (i64, bool)> + '_ {
        self.popouts.iter().flat_map(|p| {
            p.tabs.iter().enumerate().filter_map(move |(i, t)| match t {
                PopTab::Thread(row) => Some((*row, p.focused && p.active == i)),
                PopTab::File(_) => None,
            })
        })
    }

    /// Move the tab at `index` into a window of its own.
    pub(super) fn detach(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index).filter(|t| !t.fixed()).and_then(|t| pop_tab(&t.kind)) else { return };
        self.show_tab(tab, None, None, cx);
    }

    /// Show `path` in a window of its own, or bring its window forward.
    pub fn open_detached(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.show_tab(PopTab::File(path), None, None, cx);
    }

    /// Show the thread saved as `row` in a window of its own, or bring its window forward.
    pub(super) fn open_thread_window(&mut self, row: i64, cx: &mut Context<Self>) {
        self.show_tab(PopTab::Thread(row), None, None, cx);
    }

    /// ⌘ ⇧ N: a new window, with a new thread in the project showing.
    pub(super) fn new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.fresh_thread(self.project) {
            self.show_tab(PopTab::Thread(row), None, None, cx);
        }
    }

    /// A new, empty thread in `project`, left unselected; its saved id.
    pub(super) fn fresh_thread(&mut self, project: usize) -> Option<i64> {
        self.projects.get(project)?;
        self.next_thread += 1;
        let mut thread = Thread::new(self.next_thread, self.starting_agent(project));
        thread.picks = self.starting_picks(project, thread.agent);
        // At the end, so no index into the list moves; lists sort by activity.
        self.projects[project].threads.push(thread);
        let at = (project, self.projects[project].threads.len() - 1);
        self.row_id(at)
    }

    /// Show `tab` in a window: the one already holding it, or else `into`
    /// (a popout's id), or else a new window, opened at `at` if given. A file
    /// or thread showing in a tab of the main window leaves it.
    pub(super) fn show_tab(&mut self, tab: PopTab, into: Option<usize>, at: Option<(f64, f64)>, cx: &mut Context<Self>) {
        if let Some(holder) = self.popout_with(&tab) {
            if into.is_none_or(|into| into == holder) {
                return self.focus_popout_tab(holder, &tab, cx);
            }
            self.take_from_popout(holder, &tab, false, cx);
        }
        match &tab {
            PopTab::File(path) => {
                // An editor belongs to the window it was opened in: saved and
                // closed first, unless its edits wait for ⌘ S.
                self.let_go_of_edit(path, cx);
                if !self.files.contains_key(path) {
                    self.load_file(path.clone(), cx);
                    self.lsp_open(path, cx);
                }
            }
            PopTab::Thread(row) => {
                let Some((p, i)) = self.thread_by_row_anywhere(*row) else { return };
                if let Some(store) = &self.store {
                    store.load_blocks(&mut self.projects[p].threads[i]);
                }
            }
        }
        // Held by its window from now, so closing its tab here keeps it open.
        match into.and_then(|id| self.popout_index(id)) {
            Some(ix) => {
                let popout = &mut self.popouts[ix];
                popout.tabs.push(tab.clone());
                popout.active = popout.tabs.len() - 1;
                activate(popout.window, cx);
            }
            None => {
                self.open_popout(tab.clone(), at, cx);
            }
        }
        let main = match &tab {
            PopTab::File(path) => TabKind::File(path.clone()),
            PopTab::Thread(row) => TabKind::Thread(*row),
        };
        if let Some(index) = self.tabs.iter().position(|t| t.kind == main) {
            self.close(index, cx);
        }
        cx.notify();
    }

    fn focus_popout_tab(&mut self, id: usize, tab: &PopTab, cx: &mut Context<Self>) {
        let Some(ix) = self.popout_index(id) else { return };
        let popout = &mut self.popouts[ix];
        if let Some(i) = popout.tabs.iter().position(|t| t == tab) {
            popout.active = i;
        }
        activate(popout.window, cx);
        cx.notify();
    }

    /// A new window holding `tab`, opened once this update is over: it draws
    /// the workspace straight away, and can't while it's being updated.
    fn open_popout(&mut self, tab: PopTab, at: Option<(f64, f64)>, cx: &mut Context<Self>) -> usize {
        let id = self.next_popout;
        self.next_popout += 1;
        self.popouts.push(Popout {
            id,
            window: None,
            tabs: vec![tab],
            active: 0,
            focused: true,
            thread_scroll: ScrollHandle::new(),
            inputs: HashMap::new(),
        });
        let workspace = cx.entity();
        cx.defer(move |cx| {
            let bounds = Bounds::centered(None, size(px(900.), px(760.)), cx);
            let build = {
                let workspace = workspace.clone();
                move |window: &mut Window, cx: &mut App| {
                    // Under the pointer, by the tab that was dragged there.
                    if let Some(at) = at {
                        native::place(window, at);
                    }
                    crate::theme::sync(window, cx);
                    window.observe_window_appearance(crate::theme::sync).detach();
                    let view = cx.new(|cx| {
                        cx.observe_window_activation(window, move |this: &mut PopoutView, window, cx| {
                            let active = window.is_window_active();
                            this.workspace.update(cx, |s, cx| {
                                if let Some(ix) = s.popout_index(id) {
                                    s.popouts[ix].focused = active;
                                }
                                // Leaving the window is a change of focus too.
                                if !active && s.settings.save_mode == SaveMode::FocusChange {
                                    s.save_all_edits(cx);
                                }
                                // A thread read here isn't waiting to be read anymore.
                                if active {
                                    s.mark_popout_read(id);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                        PopoutView { workspace: workspace.clone(), id, title: String::new() }
                    });
                    // Unsaved edits left to ⌘ S are asked about before the window goes.
                    window.on_window_should_close(cx, {
                        let workspace = workspace.downgrade();
                        move |window, cx| {
                            let here = window.window_handle();
                            workspace.update(cx, |s, cx| s.may_close_popout(id, here, cx)).unwrap_or(true)
                        }
                    });
                    // The window going lets go of what it held.
                    let weak = workspace.downgrade();
                    cx.observe_release(&view, move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.popout_closed(id, cx));
                    })
                    .detach();
                    cx.new(|cx| Root::new(view, window, cx))
                }
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitleBar::title_bar_options()),
                // Draw our own title bar on Linux rather than get a second one from the window manager.
                window_decorations: if cfg!(target_os = "linux") { Some(gpui::WindowDecorations::Client) } else { None },
                app_id: Some("chat".into()),
                window_min_size: Some(gpui::size(px(420.), px(300.))),
                ..Default::default()
            };
            let opened = cx.open_window(options, build);
            workspace.update(cx, |s, cx| {
                match (opened, s.popout_index(id)) {
                    (Ok(handle), Some(ix)) => s.popouts[ix].window = Some(handle.into()),
                    // Emptied before it opened.
                    (Ok(handle), None) => {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    (Err(e), _) => {
                        eprintln!("couldn't open a window: {e}");
                        s.popout_closed(id, cx);
                    }
                }
                cx.notify();
            });
        });
        id
    }

    /// Take `tab` out of window `id`, which closes once nothing's left in it.
    /// With `forget`, a file nothing else shows is let go of.
    pub(super) fn take_from_popout(&mut self, id: usize, tab: &PopTab, forget: bool, cx: &mut Context<Self>) {
        let Some(ix) = self.popout_index(id) else { return };
        let popout = &mut self.popouts[ix];
        let Some(i) = popout.tabs.iter().position(|t| t == tab) else { return };
        popout.tabs.remove(i);
        if popout.active > i || popout.active >= popout.tabs.len() {
            popout.active = popout.active.saturating_sub(1);
        }
        if let PopTab::Thread(row) = tab {
            popout.inputs.remove(row);
        }
        let (empty, window) = (popout.tabs.is_empty(), popout.window);
        if empty {
            self.popouts.remove(ix);
            close_window(window, cx);
        }
        if let PopTab::File(path) = tab {
            self.let_go_of_edit(path, cx);
            if forget {
                self.forget_file(path, cx);
            }
        }
        cx.notify();
    }

    /// Close the tab at `index` in window `id`, asking first about edits left to ⌘ S.
    pub(super) fn close_popout_tab(&mut self, id: usize, index: usize, here: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(tab) = self.popout_index(id).and_then(|ix| self.popouts[ix].tabs.get(index).cloned()) else { return };
        if let PopTab::File(path) = &tab
            && self.needs_asking(path)
        {
            return self.ask_unsaved(path.clone(), here, move |s, cx| s.take_from_popout(id, &tab, true, cx), cx);
        }
        self.take_from_popout(id, &tab, true, cx);
    }

    /// Whether window `id` may close now. If a file in it has edits left to
    /// ⌘ S, it's asked about first, and the window closes after, unless the
    /// answer is Cancel.
    fn may_close_popout(&mut self, id: usize, here: AnyWindowHandle, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.popout_index(id) else { return true };
        let dirty = self.popouts[ix].tabs.iter().find_map(|t| match t {
            PopTab::File(path) if self.needs_asking(path) => Some(path.clone()),
            _ => None,
        });
        let Some(path) = dirty else { return true };
        self.ask_unsaved(path, here, move |s, cx| {
            if s.may_close_popout(id, here, cx) {
                close_window(Some(here), cx);
            }
        }, cx);
        false
    }

    /// A window has closed: let go of what it held.
    fn popout_closed(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(ix) = self.popout_index(id) else { return };
        let popout = self.popouts.remove(ix);
        for tab in &popout.tabs {
            if let PopTab::File(path) = tab {
                self.forget_file(path, cx);
            }
        }
        if let Some(window) = popout.window {
            if self.popup_window == Some(window) {
                self.popup = None;
                self.popup_window = None;
            }
            if self.pointer_window == Some(window) {
                self.pointer_window = None;
            }
        }
        cx.notify();
    }

    /// Back into a tab beside the chat, out of its window.
    pub(super) fn attach(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let tab = PopTab::File(path.clone());
        let Some(id) = self.popout_with(&tab) else { return };
        // Not let go of on the way: the tab takes it up.
        self.take_from_popout(id, &tab, false, cx);
        self.open(TabKind::File(path), cx);
        activate(self.main_window, cx);
    }

    /// A thread back into the main window's chat, out of its window.
    pub(super) fn attach_thread(&mut self, row: i64, cx: &mut Context<Self>) {
        let tab = PopTab::Thread(row);
        if let Some(id) = self.popout_with(&tab) {
            self.take_from_popout(id, &tab, false, cx);
        }
        self.open_thread_row(row, cx);
        activate(self.main_window, cx);
    }

    /// The threads showing in window `id` have been seen.
    fn mark_popout_read(&mut self, id: usize) {
        let Some(ix) = self.popout_index(id) else { return };
        let Some(PopTab::Thread(row)) = self.popouts[ix].tabs.get(self.popouts[ix].active).cloned() else { return };
        if let Some((p, i)) = self.thread_by_row_anywhere(row) {
            self.projects[p].threads[i].unread = false;
        }
    }

    /// A drag of `paths` begins in `window`, from a file's `tab` or the Files
    /// page: handed to macOS, which draws it and lets it go anywhere.
    pub(super) fn start_native_drag(&mut self, paths: Vec<PathBuf>, tab: Option<(PopTab, Option<usize>)>, from_files: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = native::DragStart::capture(window) else { return };
        let tear = tab.is_some();
        self.native_drag = Some(NativeDrag { paths: paths.clone(), tab, from_files });
        // Once GPUI is done with this event: its own drag ends, as it never
        // sees the button come up once macOS has the pointer, and macOS's begins.
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |s, _| s.file_drop = None);
            if !start.begin(&paths, tear) {
                let _ = this.update(cx, |s, _| s.native_drag = None);
            }
        })
        .detach();
    }

    /// macOS's drag ended, `taken` by Finder, an app or a window of Chat's, or
    /// not, with the pointer at `at` on the screen (AppKit's points).
    pub(super) fn native_drag_ended(&mut self, taken: bool, at: (f64, f64), cx: &mut Context<Self>) {
        let Some(NativeDrag { tab: Some((tab, from)), .. }) = self.native_drag.take() else { return };
        if taken {
            return;
        }
        if let Some(from) = from {
            // A window's only tab stays where it is.
            if self.popout_index(from).is_some_and(|ix| self.popouts[ix].tabs.len() < 2) {
                return;
            }
            self.take_from_popout(from, &tab, false, cx);
        }
        self.show_tab(tab, None, Some(at), cx);
    }

    /// Whether `paths` are being dragged from the Files page, and so move when
    /// let go on it.
    pub(super) fn moving_files(&self, paths: &[PathBuf]) -> bool {
        self.native_drag.as_ref().is_some_and(|d| d.from_files && d.paths == paths)
    }

    /// Files dropped on the main window's tab strip: a tab each, taken out
    /// of any window of their own.
    pub(super) fn drop_on_strip(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths.iter().filter(|p| p.is_file()) {
            if self.in_popout(path) {
                self.attach(path.clone(), cx);
            } else {
                self.open(TabKind::File(path.clone()), cx);
            }
        }
    }

    /// Files dropped on window `id` from Finder: a tab each.
    pub(super) fn drop_paths(&mut self, id: usize, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths.iter().filter(|p| p.is_file()) {
            self.show_tab(PopTab::File(path.clone()), Some(id), None, cx);
        }
    }

    /// Escape in a file's window: let go of what's picked or marked, a step at a time.
    fn detached_escape(&mut self, cx: &mut Context<Self>) {
        if self.servers.hover.as_ref().is_some_and(|h| h.text.is_some()) {
            self.close_card(cx);
        } else if self.line_selection.is_some() {
            self.line_selection = None;
        } else if !self.code_text.borrow().is_empty() {
            self.code_text.borrow_mut().clear();
        } else if self.symbol.is_some() {
            self.symbol = None;
        }
        cx.notify();
    }

    /// What floats over the window `here`: the open menu and the language
    /// server's cards, each in the window it was opened from.
    pub(super) fn window_overlays(&self, here: AnyWindowHandle, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut overlays = Vec::new();
        let pointer = self.pointer_window.or(self.main_window);
        if pointer.is_none_or(|w| w == here)
            && let Some(overlay) = self.lsp_overlay(cx)
        {
            overlays.push(overlay);
        }
        if pointer.is_none_or(|w| w == here)
            && let Some(overlay) = self.blame_overlay(cx)
        {
            overlays.push(overlay);
        }
        if let Some(menu) = self.popup.clone().filter(|_| self.popup_window.is_none_or(|w| w == here)) {
            let reveal = super::bubble::reveal(self.popup_opened);
            overlays.push(
                deferred(
                    anchored()
                        .anchor(self.popup_corner)
                        .position(self.popup_position)
                        .snap_to_window_with_margin(px(8.))
                        .child(super::bubble::bubble(
                            div().opacity(reveal).child(menu),
                            self.popup_from,
                            self.popup_opened,
                            Self::bubble_look(cx),
                            self.popup_settled.clone(),
                        )),
                )
                .with_priority(2)
                .into_any_element(),
            );
        }
        if let Some(closing) = self.popup_closing.as_ref().filter(|c| c.window == here && !c.done()) {
            overlays.push(deferred(closing.element()).with_priority(2).into_any_element());
        }
        overlays
    }

    /// A window tab's name and what tells it apart.
    fn pop_tab_name(&self, tab: &PopTab) -> (String, String) {
        match tab {
            PopTab::File(path) => {
                let relative = self.relative(path);
                let (name, dir) = split_path(&relative);
                (name.to_string(), dir.to_string())
            }
            PopTab::Thread(row) => match self.thread_by_row_anywhere(*row) {
                Some((p, i)) => (self.projects[p].threads[i].title.to_string(), self.projects[p].name.clone()),
                None => ("Thread".into(), String::new()),
            },
        }
    }

    /// A composer for each thread tab of window `id` that showing needs, made in its window.
    fn ensure_popout_input(&mut self, id: usize, row: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.popout_index(id) else { return };
        if self.popouts[ix].inputs.contains_key(&row) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).auto_grow(1, 8).placeholder("Message this thread"));
        cx.subscribe_in(&input, window, move |s, input, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { secondary: false } = e {
                s.submit_thread_input(row, input.clone(), window, cx);
            }
        })
        .detach();
        input.update(cx, |i, cx| i.focus(window, cx));
        self.popouts[ix].inputs.insert(row, input);
    }

    /// Window `id`'s strip of tabs, in its title bar.
    fn popout_strip(&self, id: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(popout) = self.popout_index(id).map(|ix| &self.popouts[ix]) else { return div().into_any_element() };
        let mut strip = row().id("popout-tabs").h_full().min_w_0().overflow_x_scroll();
        for (i, tab) in popout.tabs.iter().enumerate() {
            let active = popout.active == i;
            let (name, detail) = self.pop_tab_name(tab);
            let tip: SharedString = match tab {
                PopTab::File(path) => crate::model::tilde(path).into(),
                PopTab::Thread(_) if detail.is_empty() => name.clone().into(),
                PopTab::Thread(_) => format!("{name} · {detail}").into(),
            };
            let glyph: gpui_component::Icon = match tab {
                PopTab::File(path) => {
                    let (glyph, _) = super::file_kind::file_kind(path);
                    gpui_component::Icon::empty().path(glyph)
                }
                PopTab::Thread(row) => match self.thread_by_row_anywhere(*row) {
                    Some((p, t)) => self.agent_glyph(self.projects[p].threads[t].agent),
                    None => Glyph::Subagent.into(),
                },
            };
            let busy = matches!(tab, PopTab::Thread(row) if self.thread_by_row_anywhere(*row).is_some_and(|(p, t)| self.projects[p].threads[t].state.busy()));
            let shown = if detail.is_empty() { name.clone() } else { format!("{name}  {detail}") };
            let width = (text_width(window, &shown, 13.) + px(2.)).min(px(200.));
            let label = line_with_detail(name.clone(), (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))), 18.).w(width).flex_shrink_0();
            let group = SharedString::from(format!("popout-tab-{i}"));
            let weak = cx.weak_entity();
            let file = match tab {
                PopTab::File(path) => Some(path.clone()),
                PopTab::Thread(_) => None,
            };
            strip = strip.child(
                row()
                    .id(("popout-tab", i))
                    .debug_selector(move || format!("popout-tab-{i}"))
                    .group(group.clone())
                    .h_full()
                    .pl_3()
                    .pr_1()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .border_r_1()
                    .border_color(rgb(colors.border))
                    .cursor_pointer()
                    .map(|s| if active { s.bg(rgb(colors.background)).text_color(rgb(colors.text)) } else { s.text_color(rgb(colors.muted)).hover(|s| s.text_color(rgb(colors.text))) })
                    .child(if busy {
                        spinner(colors).into_any_element()
                    } else {
                        icon(glyph).size(px(13.)).text_color(rgb(if active { colors.blue } else { colors.muted })).into_any_element()
                    })
                    .child(label)
                    .child(
                        row().when(!active, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.))).child(
                            Button::new(("popout-close", i))
                                .icon(icon(IconName::Close))
                                .ghost()
                                .xsmall()
                                .tooltip("Close tab · ⌘ W")
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    cx.stop_propagation();
                                    s.close_popout_tab(id, i, window.window_handle(), cx);
                                })),
                        ),
                    )
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    // A file's tab drags as the file, out to anywhere.
                    .when_some(file, |s, path| {
                        s.on_drag(Dragged, move |_, _, window, cx| {
                            let tab = PopTab::File(path.clone());
                            let _ = weak.update(cx, |s, cx| s.start_native_drag(vec![path.clone()], Some((tab, Some(id))), false, window, cx));
                            cx.new(|_| Dragged)
                        })
                    })
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |s, _, window, cx| s.close_popout_tab(id, i, window.window_handle(), cx)))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(ix) = s.popout_index(id) {
                            s.popouts[ix].active = i;
                            s.mark_popout_read(id);
                        }
                        cx.notify();
                    })),
            );
        }
        strip.into_any_element()
    }
}

/// The tab of a window that shows what the main window's tab `kind` does.
fn pop_tab(kind: &TabKind) -> Option<PopTab> {
    match kind {
        TabKind::File(path) => Some(PopTab::File(path.clone())),
        TabKind::Thread(row) => Some(PopTab::Thread(*row)),
        _ => None,
    }
}

/// Bring `window` forward, once this update is over.
fn activate(window: Option<AnyWindowHandle>, cx: &mut App) {
    if let Some(window) = window {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        });
    }
}

fn close_window(window: Option<AnyWindowHandle>, cx: &mut App) {
    if let Some(window) = window {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// Hears when macOS's drags end, for as long as the workspace lives.
pub(super) fn listen_for_drag_ends(cx: &mut Context<Workspace>) {
    let (ended, mut heard) = futures::channel::mpsc::unbounded();
    native::on_drag_ended(ended);
    cx.spawn(async move |this, cx| {
        use futures::StreamExt;
        while let Some((taken, at)) = heard.next().await {
            if this.update(cx, |s, cx| s.native_drag_ended(taken, at, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

/// Files dragged the way macOS drags them, out to Finder and any app.
mod native {
    use gpui::Window;
    use std::path::PathBuf;

    pub type Ended = futures::channel::mpsc::UnboundedSender<(bool, (f64, f64))>;

    thread_local! {
        static ENDED: std::cell::RefCell<Option<Ended>> = const { std::cell::RefCell::new(None) };
    }

    /// Where to say a drag ended: whether something took it, and where.
    pub fn on_drag_ended(ended: Ended) {
        ENDED.with(|e| *e.borrow_mut() = Some(ended));
    }

    #[cfg(target_os = "macos")]
    pub use mac::*;

    #[cfg(target_os = "macos")]
    #[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
    mod mac {
        use super::*;
        use objc::declare::ClassDecl;
        use objc::runtime::{Class, NO, Object, Sel, YES};
        use objc::{Encode, Encoding, class, msg_send, sel, sel_impl};

        type Id = *mut Object;

        #[repr(C)]
        #[derive(Clone, Copy)]
        pub struct NSPoint {
            x: f64,
            y: f64,
        }
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct NSSize {
            width: f64,
            height: f64,
        }
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct NSRect {
            origin: NSPoint,
            size: NSSize,
        }
        // SAFETY: the layout of CGPoint, two doubles.
        unsafe impl Encode for NSPoint {
            fn encode() -> Encoding {
                unsafe { Encoding::from_str("{CGPoint=dd}") }
            }
        }

        /// macOS's `NSEventTypeLeftMouseDragged` and `NSEventTypeLeftMouseUp`.
        const LEFT_MOUSE_DRAGGED: usize = 6;
        const LEFT_MOUSE_UP: usize = 2;
        /// `NSDragOperationCopy`: what's let go anywhere is copied, never
        /// moved out of the project. Chat's own windows take it as a copy too.
        const COPY: usize = 1;
        const ICON: f64 = 32.;

        fn view_of(window: &Window) -> Option<Id> {
            use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let handle = HasWindowHandle::window_handle(window).ok()?;
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
            Some(handle.ns_view.as_ptr() as Id)
        }

        /// The view a drag began in and the event that began it, held for
        /// macOS's drag, which starts once GPUI is done with that event.
        pub struct DragStart {
            view: Id,
            event: Id,
        }

        impl DragStart {
            pub fn capture(window: &Window) -> Option<Self> {
                // A test's window has no AppKit view behind it.
                if cfg!(test) {
                    return None;
                }
                let view = view_of(window)?;
                // SAFETY: AppKit's objects, on the main thread; both kept until dropped.
                unsafe {
                    let app: Id = msg_send![class!(NSApplication), sharedApplication];
                    let event: Id = msg_send![app, currentEvent];
                    if event.is_null() {
                        return None;
                    }
                    let kind: usize = msg_send![event, type];
                    if kind != LEFT_MOUSE_DRAGGED {
                        return None;
                    }
                    let _: Id = msg_send![view, retain];
                    let _: Id = msg_send![event, retain];
                    Some(DragStart { view, event })
                }
            }

            /// Hand the drag of `paths` to macOS. With `tear`, a drag let go
            /// where nothing takes it doesn't fly back: its tab opens there.
            pub fn begin(self, paths: &[PathBuf], tear: bool) -> bool {
                // SAFETY: AppKit's objects, on the main thread.
                unsafe {
                    let at: NSPoint = msg_send![self.event, locationInWindow];
                    // GPUI's own drag ends first: the button coming up is what
                    // it waits for, and macOS keeps that to itself from now.
                    let when: f64 = msg_send![self.event, timestamp];
                    let number: isize = msg_send![self.event, windowNumber];
                    let up: Id = msg_send![class!(NSEvent),
                        mouseEventWithType: LEFT_MOUSE_UP
                        location: at
                        modifierFlags: 0usize
                        timestamp: when
                        windowNumber: number
                        context: std::ptr::null_mut::<Object>()
                        eventNumber: 0isize
                        clickCount: 1isize
                        pressure: 0f32];
                    if !up.is_null() {
                        let _: () = msg_send![self.view, mouseUp: up];
                    }

                    let in_view: NSPoint = msg_send![self.view, convertPoint: at fromView: std::ptr::null_mut::<Object>()];
                    let items: Id = msg_send![class!(NSMutableArray), array];
                    let workspace: Id = msg_send![class!(NSWorkspace), sharedWorkspace];
                    for (n, path) in paths.iter().enumerate() {
                        let Some(path) = path.to_str().and_then(|p| std::ffi::CString::new(p).ok()) else { continue };
                        let string: Id = msg_send![class!(NSString), stringWithUTF8String: path.as_ptr()];
                        let url: Id = msg_send![class!(NSURL), fileURLWithPath: string];
                        let item: Id = msg_send![class!(NSDraggingItem), alloc];
                        let item: Id = msg_send![item, initWithPasteboardWriter: url];
                        let _: Id = msg_send![item, autorelease];
                        // The file's own icon, as Finder drags it.
                        let icon: Id = msg_send![workspace, iconForFile: string];
                        let _: () = msg_send![icon, setSize: NSSize { width: ICON, height: ICON }];
                        let step = n as f64 * 4.;
                        let frame = NSRect {
                            origin: NSPoint { x: in_view.x - ICON / 2. + step, y: in_view.y - ICON / 2. - step },
                            size: NSSize { width: ICON, height: ICON },
                        };
                        let _: () = msg_send![item, setDraggingFrame: frame contents: icon];
                        let _: () = msg_send![items, addObject: item];
                    }
                    let count: usize = msg_send![items, count];
                    if count == 0 {
                        return false;
                    }
                    let session: Id = msg_send![self.view, beginDraggingSessionWithItems: items event: self.event source: source()];
                    if session.is_null() {
                        return false;
                    }
                    let _: () = msg_send![session, setAnimatesToStartingPositionsOnCancelOrFail: if tear { NO } else { YES }];
                    true
                }
            }
        }

        impl Drop for DragStart {
            fn drop(&mut self) {
                // SAFETY: retained in `capture`.
                unsafe {
                    let _: () = msg_send![self.event, release];
                    let _: () = msg_send![self.view, release];
                }
            }
        }

        /// The object that answers macOS about Chat's drags: what may be done
        /// with them, and hearing where they ended.
        fn source() -> Id {
            thread_local! {
                static SOURCE: Id = {
                    const NAME: &str = "ChatDragSource";
                    let class = Class::get(NAME).unwrap_or_else(|| {
                        let mut decl = ClassDecl::new(NAME, class!(NSObject)).expect("drag source class");
                        // SAFETY: the signatures match the NSDraggingSource methods they stand for.
                        unsafe {
                            decl.add_method(
                                sel!(draggingSession:sourceOperationMaskForDraggingContext:),
                                operations as extern "C" fn(&Object, Sel, Id, isize) -> usize,
                            );
                            decl.add_method(
                                sel!(draggingSession:endedAtPoint:operation:),
                                ended as extern "C" fn(&Object, Sel, Id, NSPoint, usize),
                            );
                        }
                        decl.register()
                    });
                    // SAFETY: a plain NSObject subclass, kept for the app's life.
                    unsafe { msg_send![class, new] }
                };
            }
            SOURCE.with(|s| *s)
        }

        extern "C" fn operations(_: &Object, _: Sel, _session: Id, _context: isize) -> usize {
            COPY
        }

        extern "C" fn ended(_: &Object, _: Sel, _session: Id, at: NSPoint, operation: usize) {
            ENDED.with(|e| {
                if let Some(ended) = &*e.borrow() {
                    let _ = ended.unbounded_send((operation != 0, (at.x, at.y)));
                }
            });
        }

        /// Put `window`'s top left by the screen point `at` (AppKit's), with
        /// the pointer over its title bar.
        pub fn place(window: &Window, at: (f64, f64)) {
            if cfg!(test) {
                return;
            }
            let Some(view) = view_of(window) else { return };
            // SAFETY: GPUI's own view and its window, on the main thread.
            unsafe {
                let ns_window: Id = msg_send![view, window];
                if ns_window.is_null() {
                    return;
                }
                let corner = NSPoint { x: at.0 - 80., y: at.1 + 16. };
                let _: () = msg_send![ns_window, setFrameTopLeftPoint: corner];
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub struct DragStart;
    #[cfg(not(target_os = "macos"))]
    impl DragStart {
        pub fn capture(_: &Window) -> Option<Self> {
            None
        }
        pub fn begin(self, _: &[PathBuf], _: bool) -> bool {
            false
        }
    }
    #[cfg(not(target_os = "macos"))]
    pub fn place(_: &Window, _: (f64, f64)) {}
}

impl Render for PopoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let (id, here) = (self.id, window.window_handle());
        let parts = self.workspace.update(cx, |s, cx| {
            let ix = s.popout_index(id)?;
            let tab = s.popouts[ix].tabs.get(s.popouts[ix].active).cloned()?;
            let body = match &tab {
                PopTab::File(path) => {
                    s.ensure_editor(path, window, cx);
                    s.file_view(path.clone(), window, cx)
                }
                PopTab::Thread(row) => {
                    s.ensure_popout_input(id, *row, window, cx);
                    let popout = &s.popouts[ix];
                    s.thread_pane(*row, &popout.thread_scroll, popout.inputs.get(row), window, cx)
                }
            };
            let input = match &tab {
                PopTab::Thread(row) => s.popouts[ix].inputs.get(row).cloned(),
                PopTab::File(_) => None,
            };
            Some((tab.clone(), s.pop_tab_name(&tab).0, body, s.popout_strip(id, window, cx), s.window_overlays(here, cx), s.focus.clone(), input))
        });
        let Some((tab, title, body, strip, overlays, focus, input)) = parts else {
            return div().size_full().bg(rgb(colors.background)).into_any_element();
        };
        if self.title != title {
            window.set_window_title(&title);
            self.title = title;
        }
        if window.focused(cx).is_none() {
            match &input {
                Some(input) => input.update(cx, |i, cx| i.focus(window, cx)),
                None => focus.focus(window),
            }
        }
        let ws = self.workspace.clone();
        let act = move |f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let ws = ws.clone();
            move |window: &mut Window, cx: &mut App| ws.update(cx, |s, cx| f(s, window, cx))
        };
        let (go_to, references, add, escape, new_window) = (
            act(|s, w, cx| s.go_to_definition(w, cx)),
            act(|s, w, cx| s.find_references(w, cx)),
            act(|s, w, cx| s.add_to_chat(&AddToChat, w, cx)),
            act(|s, _, cx| s.detached_escape(cx)),
            act(|s, w, cx| s.new_window(&NewWindow, w, cx)),
        );
        let step = |by: isize| {
            let ws = self.workspace.clone();
            move |window: &mut Window, cx: &mut App| {
                ws.update(cx, |s, cx| {
                    if let Some(ix) = s.popout_index(id) {
                        let n = s.popouts[ix].tabs.len() as isize;
                        s.popouts[ix].active = ((s.popouts[ix].active as isize + by).rem_euclid(n.max(1))) as usize;
                        s.mark_popout_read(id);
                    }
                    cx.notify();
                });
                let _ = window;
            }
        };
        let (next, previous) = (step(1), step(-1));
        let (copy, moved, back, dropped) = (self.workspace.clone(), self.workspace.clone(), self.workspace.clone(), self.workspace.clone());
        let file = matches!(tab, PopTab::File(_));
        col()
            .relative()
            .size_full()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.text))
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::ui_size()))
            .when(file, |s| s.track_focus(&focus))
            .on_action({
                let ws = self.workspace.clone();
                move |_: &CloseTab, window, cx| {
                    let here = window.window_handle();
                    ws.update(cx, |s, cx| {
                        if let Some(ix) = s.popout_index(id) {
                            let active = s.popouts[ix].active;
                            s.close_popout_tab(id, active, here, cx);
                        }
                    });
                }
            })
            .on_action({
                let (ws, tab) = (self.workspace.clone(), tab.clone());
                move |_: &Save, _, cx| {
                    if let PopTab::File(path) = &tab {
                        ws.update(cx, |s, cx| s.save_edit(path, cx));
                    }
                }
            })
            .on_action({
                // ⌘ N here: a new thread, in a tab of this window.
                let ws = self.workspace.clone();
                move |_: &NewThread, _, cx| {
                    ws.update(cx, |s, cx| {
                        if let Some(row) = s.fresh_thread(s.project) {
                            s.show_tab(PopTab::Thread(row), Some(id), None, cx);
                        }
                    });
                }
            })
            .on_action(move |_: &NewWindow, window, cx| new_window(window, cx))
            .on_action(move |_: &NextTab, window, cx| next(window, cx))
            .on_action(move |_: &PreviousTab, window, cx| previous(window, cx))
            .on_action(move |_: &GoToDefinition, window, cx| go_to(window, cx))
            .on_action(move |_: &FindReferences, window, cx| references(window, cx))
            .on_action(move |_: &AddToChat, window, cx| add(window, cx))
            .on_mouse_move(move |_: &MouseMoveEvent, window, cx| {
                let here = window.window_handle();
                moved.update(cx, |s, _| s.pointer_window = Some(here));
            })
            .on_modifiers_changed({
                let ws = self.workspace.clone();
                move |e: &ModifiersChangedEvent, _, cx| ws.update(cx, |s, cx| s.lsp_modifiers(e.modifiers.platform, cx))
            })
            .when(file, |s| {
                s.on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let key = e.keystroke.key.as_str();
                    if key == "c" && e.keystroke.modifiers.platform {
                        if let Some(text) = copy.read(cx).code_text_selected() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    } else if key == "escape" {
                        escape(window, cx);
                    }
                })
            })
            // Files from Finder open in tabs here.
            .on_drop(move |paths: &ExternalPaths, _, cx| {
                let paths = paths.paths().to_vec();
                dropped.update(cx, |s, cx| s.drop_paths(id, &paths, cx));
            })
            .child(
                TitleBar::new().bg(rgb(colors.chrome)).border_b_1().border_color(rgb(colors.border)).child(
                    row()
                        .w_full()
                        .min_w_0()
                        .pr_2()
                        .gap(px(6.))
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().font_weight(FontWeight::MEDIUM).child(self.title.clone()))
                        .child(
                            Button::new("attach")
                                .ghost()
                                .xsmall()
                                .label("Move to main window")
                                .tooltip(match tab {
                                    PopTab::File(_) => "Show it in a tab beside the chat again",
                                    PopTab::Thread(_) => "Show this thread in the main window's chat",
                                })
                                .on_click(move |_, _, cx| {
                                    let tab = tab.clone();
                                    back.update(cx, |s, cx| match tab {
                                        PopTab::File(path) => s.attach(path, cx),
                                        PopTab::Thread(row) => s.attach_thread(row, cx),
                                    });
                                }),
                        ),
                ),
            )
            // Under the title bar, not in it: a press there moves the window,
            // and tabs need to drag on their own.
            .child(
                row()
                    .id("popout-strip")
                    .h(px(BAR))
                    .flex_shrink_0()
                    .bg(rgb(colors.chrome))
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(rgb(colors.blue_tint)))
                    .child(div().min_w_0().h_full().child(strip)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .children(overlays)
                        .into_any_element()
    }
}
