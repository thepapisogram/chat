//! The window's state: which project and thread are showing, the open tabs and
//! the panels around them. Views live in the submodules.
mod ask;
mod saved_tabs;
mod browser;
mod browser_agent;
mod canvas_view;
mod dev_servers;
mod served;
mod chat;
mod comments;
mod confetti;
mod composer_view;
mod commands;
use chat_widgets::composer;
mod dashboard;
mod detached;
mod editing;
mod effort;
mod file_ops;
use chat_widgets::file_kind;
use chat_widgets::mention::FileMention;
mod find;
mod project_search;
mod launcher;
mod chrome;
use chat_widgets::md;
mod media;
mod mentions;
mod missions;
mod new_project;
mod panes;
use chat_widgets::retro_mac;
mod self_update;
mod preferences;
mod remote;
use chat_widgets::search;
use chat_widgets::select;
mod side;
mod symbols;
mod lsp;
mod servers;
mod git_panel;
mod history;
use chat_widgets::syntax;
use chat_widgets::terminal;
mod toast;
mod child_tab;
mod tasks;
mod threads;
mod transcript;
mod usage;
mod working;
use chat_widgets::bubble;
pub use terminal::init_terminal_keys;
mod ui;
#[cfg(test)]
mod e2e;

use crate::{
    agent::{self, Command, Event, Role, Setting},
    store,
    menu::{self as popover, Menu},
    model::{Block, Project, ProjectId, Session, Thread, ThreadState, tilde},
    settings::{ActivityMode, Confetti, FollowUpMode, SaveMode, Settings, ThreadSort},
    theme::{MonoText, Palette, mono, palette},
};
use futures::StreamExt;
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{input::InputState, resizable::ResizableState};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

actions!(
    chat,
    [
        Quit,
        ToggleThreads,
        ToggleSide,
        NewThread,
        NewWindow,
        AddProject,
        CloseTab,
        NextTab,
        PreviousTab,
        Submit,
        ShowContext,
        ShowChanges,
        ShowFiles,
        OpenTerminal,
        OpenBrowser,
        OpenPreferences,
        AddToChat,
        GoToDefinition,
        FindReferences,
        GoBack,
        GoForward,
        AskUp,
        AskDown,
        AskNext,
        AskPrevious,
        AskPick,
        AskSubmit,
        AskSkip,
        Find,
        FindInThread,
        FindNext,
        FindPrevious,
        CloseFind,
        FindInFiles,
        CloseFileFind,
        OpenFound,
        FoundUp,
        FoundDown,
        OpenLauncher,
        CloseLauncher,
        LauncherUp,
        LauncherDown,
        LauncherPick,
        GoToSymbol,
        GoToSymbolInFile,
        Save,
        SearchProject,
        SearchCase,
        SearchWord,
        SearchRegex,
        SearchReplace,
        SearchFilters,
        SearchUp,
        SearchDown,
        SearchPick,
        SearchReplaceAll,
    ]
);

#[derive(Clone, Debug, PartialEq)]
pub enum TabKind {
    Chat,
    File(PathBuf),
    Diff(PathBuf),
    /// One side of a file's change, from the Git panel: staged (HEAD → index) or not.
    GitDiff(PathBuf, bool),
    /// A shell, by the folder it started in: one per project folder.
    Terminal(PathBuf),
    /// A language server's log, by its name and root.
    ServerLog(String, PathBuf),
    /// What the last failed Git command in a folder printed.
    GitOutput(PathBuf),
    /// A web page, by its tab's id: several can be open at once.
    Browser(usize),
    /// A repository's commit graph, by its root.
    Commits(PathBuf),
    /// One file's change in a commit, from the commit graph: the repository's
    /// root, the commit, and the file's path in it.
    CommitDiff(PathBuf, String, PathBuf),
    /// A subagent's transcript, by the id of the current thread's call that started it.
    Subagent(String),
    /// A hand-off's child thread, by its saved id, with its own composer.
    Thread(i64),
    /// Text searched for across the project's folders (⌘ ⇧ F): one per project.
    Search,
}

pub struct Tab {
    pub id: usize,
    pub kind: TabKind,
    /// Held at the start of the strip beside the chat, and not closed with the rest.
    pub pinned: bool,
}
impl Tab {
    /// The chat always stays; a pinned tab stays until it's unpinned.
    pub fn fixed(&self) -> bool {
        self.pinned || self.kind == TabKind::Chat
    }
}

/// The right panel's pages.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Context,
    Changes,
    Files,
}
impl Side {
    pub const ALL: [Side; 3] = [Side::Context, Side::Changes, Side::Files];
    pub fn title(self) -> &'static str {
        match self {
            Side::Context => "Context",
            Side::Changes => "Changes",
            Side::Files => "Files",
        }
    }
}

/// What a project had showing when you left it, put back when you return. Its
/// terminals are kept here too, so their shells go on running in the background.
struct ProjectView {
    tabs: Vec<Tab>,
    active: usize,
    expanded: HashSet<PathBuf>,
    terminals: Terminals,
    /// The thread that was showing, by id: indexes shift as threads are added.
    thread: Option<usize>,
    /// The folder picked on the Changes page.
    git_repo: Option<PathBuf>,
}

/// Files dragged over the Files page: the folder they'd land in, and the
/// folder row under the pointer, which opens if they rest on it.
#[derive(Clone, PartialEq)]
struct FileDrop {
    target: PathBuf,
    over: Option<PathBuf>,
}

/// How long dragged files rest on a closed folder before it opens.
const SPRING_DELAY: Duration = Duration::from_millis(600);

/// Shells by the folder each started in, or why one couldn't start.
type Terminals = HashMap<PathBuf, Result<Entity<terminal::TerminalView>, SharedString>>;

/// A file or folder in the Files page.
#[derive(Clone, PartialEq)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    pub dir: bool,
    /// Git ignores it, or a folder it's in: shown faded.
    pub ignored: bool,
}

/// Folders that are never worth walking into.
const SKIPPED: &[&str] = &[".git", ".DS_Store", "node_modules", "target"];
/// Agent processes kept running at once. Past this, the least recently shown
/// idle thread's agent is stopped; its session reopens when it is shown again.
const LIVE_SESSIONS: usize = 4;
/// The tab strip's terminal button, where the folder picker opens.
const TERMINAL_BUTTON: &str = "open-terminal";
/// Files larger than this aren't opened in a tab.
const MAX_FILE: u64 = 2 * 1024 * 1024;

pub struct Workspace {
    focus: FocusHandle,
    /// Whether the window has focus: a thread that finishes while it doesn't
    /// hasn't been seen, even if it's the one showing.
    window_active: bool,
    settings: Settings,
    projects: Vec<Project>,
    project: usize,
    thread: usize,
    next_thread: usize,
    /// The chat tab is always first and can't be closed.
    tabs: Vec<Tab>,
    active: usize,
    next_tab: usize,
    /// The tab strip's scroll, and the tab it last brought into view (by id),
    /// so a newly active tab scrolls in once without fighting the wheel after.
    tabs_scroll: ScrollHandle,
    tab_in_view: std::cell::Cell<Option<usize>>,
    side: Side,
    threads_open: bool,
    side_open: bool,
    /// Folders open in the Files page.
    expanded: HashSet<PathBuf>,
    /// Folder listings, read when a folder is opened and again whenever git
    /// looks (the watcher, the window coming forward), for those showing.
    listings: HashMap<PathBuf, Vec<Entry>>,
    /// Bumped per re-read of the listings, so a slow one can't undo a newer one.
    listings_revision: u64,
    /// The lines of each file open in a tab, or why it couldn't be shown.
    files: HashMap<PathBuf, Result<Rc<FileView>, SharedString>>,
    /// Open images and videos, shown as pictures rather than lines.
    media: HashMap<PathBuf, media::Media>,
    /// Each open file's changes since HEAD and blame, read in the background.
    file_git: HashMap<PathBuf, Rc<crate::git::FileInfo>>,
    /// Changes in each open file whose replaced lines show above them, by
    /// the first line of the change.
    hunks_open: HashMap<PathBuf, HashSet<usize>>,
    /// The row last clicked in each file or diff pane, where its blame shows.
    cursor_line: HashMap<panes::LineSource, usize>,
    /// Blame for each diff pane's two sides, read in the background.
    diff_blame: RefCell<HashMap<panes::LineSource, panes::DiffBlame>>,
    /// Each diff pane's rows and syntax, worked out in the background.
    diff_models: RefCell<HashMap<panes::LineSource, panes::DiffModel>>,
    /// Each repository's commit graph, by root, once its tab has been opened.
    histories: HashMap<PathBuf, history::History>,
    /// The card over a hovered blame note.
    blame_cards: history::BlameCards,
    /// Finds commits in the commit graph.
    history_search: Entity<InputState>,
    /// Commit authors' pictures, for those GitHub knows.
    avatars: history::Avatars,
    /// File views show who last changed the cursor's line.
    show_blame: bool,
    /// How each Markdown or SVG file shows: its source, drawn, or both.
    previews: HashMap<PathBuf, editing::Preview>,
    /// Lines a link jumped to, lit briefly so the eye finds them.
    flash: Option<Flash>,
    /// The project's shells, by the folder each started in.
    terminals: Terminals,
    /// Open web pages, by their tab's id. Pages of projects not showing
    /// stay here, hidden, so they keep their state.
    browsers: browser::Browsers,
    /// Each project's prototyping canvases, by its folder, re-read as agents make them.
    prototypes: HashMap<Option<PathBuf>, Vec<browser::CanvasEntry>>,
    /// Dev servers each thread's agent started, by thread id, read while the Context panel shows.
    thread_servers: HashMap<usize, Vec<dev_servers::DevServer>>,
    /// The browser tab each thread's agent works in, by thread id.
    agent_browsers: HashMap<usize, usize>,
    /// Projects not showing, by index, as they were left.
    views: HashMap<ProjectId, ProjectView>,
    thread_search: Entity<InputState>,
    /// The find bar over the transcript (⌘ F), and whether it's showing.
    thread_find: Entity<InputState>,
    thread_find_open: bool,
    /// What had focus before ⌘K or a find bar opened, to give it back on close.
    return_focus: Option<FocusHandle>,
    /// The search box atop the Files page (⌘ ⇧ O), and whether it's showing.
    file_find: Entity<InputState>,
    file_find_open: bool,
    /// The file picked among those found, and the list's scroll.
    file_find_selected: usize,
    file_find_scroll: ScrollHandle,
    /// The ⌘ K panel.
    launcher: launcher::Launcher,
    /// Each project's search across its files, once opened.
    searches: HashMap<ProjectId, project_search::ProjectSearch>,
    /// What the last content search found, once it's done.
    thread_hits: Option<search::Results>,
    /// The search under way: for which project and query.
    thread_searching: Option<(ProjectId, String, Task<()>)>,
    /// Looking through a project's files for icons, before its menu opens.
    icon_scan: Option<Task<()>>,
    /// The message being written, its files and snippets as chips.
    composer: Entity<composer::Composer>,
    command_index: usize,
    command_scroll: ScrollHandle,
    thread_scroll: ScrollHandle,
    /// The right panel's page (context or files) and the Git changes list.
    side_scroll: ScrollHandle,
    git_changes_scroll: ScrollHandle,
    commands_dismissed: bool,
    /// Empty the composer on the next render, outside the action that sent it.
    clear_composer: bool,
    transcript: chat::Transcript,
    /// The rows the transcript list was last told about (see `chat::Shown`).
    shown: std::cell::RefCell<chat::Shown>,
    /// The find bar's match on its way into view, and frames left to wait
    /// for it to be drawn (see `find::resolve_find`).
    find_target: std::cell::Cell<Option<(find::Hit, u8)>>,
    /// Agents' `thread_wait` calls still waiting on a thread's turn to end.
    thread_waits: Vec<threads::ThreadWait>,
    /// Hand-offs from one thread to a child (`delegate_task`), saved with the threads.
    tasks: Vec<crate::task::Task>,
    subagent_scroll: ScrollHandle,
    /// The composers of open child tabs, by the child's saved id.
    child_inputs: HashMap<i64, Entity<InputState>>,
    child_scroll: ScrollHandle,
    /// Keep the transcript pinned to its end as output streams in. Scrolling up
    /// lets go; scrolling back to the end, sending, or switching threads takes hold again.
    follow: bool,
    /// While a press is down in the transcript (on its scrollbar, say), where the
    /// view sat when it began. New output waits to pin until it lifts.
    holding_transcript: Option<Pixels>,
    thread_panels: Entity<ResizableState>,
    side_panels: Entity<ResizableState>,
    popup: Option<Entity<Menu>>,
    popup_position: Point<Pixels>,
    /// The popover's corner that sits at `popup_position`: menus low in the window open upward.
    popup_corner: Corner,
    popup_anchor: Option<&'static str>,
    /// The editor the code menu was opened over, which gets focus back when it closes.
    menu_editor: Option<Entity<gpui_component::input::InputState>>,
    /// When the popover opened, and the point on its trigger its drop grows from.
    popup_opened: Instant,
    popup_from: Point<Pixels>,
    /// Where the open popover settled, for its drop to close from.
    popup_settled: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// A popover's drop running back into its trigger.
    popup_closing: Option<bubble::Closing>,
    /// The trigger whose menu a mouse-down just closed, so its click doesn't reopen it.
    dismissed: Option<(&'static str, Instant)>,
    /// Where each popover trigger was last painted.
    anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    /// Settings, in a window of its own: open (or on its way), and its window once up.
    /// Chat's own repository, when it's one of the projects, whether a build
    /// of it is being installed, and whether one is installed and waiting on
    /// running turns to restart into.
    own_repo: Option<PathBuf>,
    /// How far that repository has moved past this build, and whether that's being worked out.
    update: self_update::Update,
    update_checking: bool,
    installing: bool,
    /// How far the running build has got, 0–100, once Cargo has said.
    install_percent: Option<u8>,
    restart_pending: bool,
    prefs_open: bool,
    prefs_window: Option<AnyWindowHandle>,
    prefs_focus: FocusHandle,
    /// The settings page showing, the search across them, and the page's scroll.
    prefs_section: preferences::Section,
    prefs_search: Entity<InputState>,
    prefs_page_scroll: ScrollHandle,
    /// Installed font families, listed once when a font menu first opens.
    font_names: Rc<std::cell::OnceCell<Vec<String>>>,
    /// Instruction files found for each project (by folder; `None` for chats).
    instructions: HashMap<Option<PathBuf>, Vec<(PathBuf, &'static str)>>,
    /// Tool calls opened to show their full command and output, by thread and block.
    open_tools: HashSet<(usize, usize)>,
    /// Finished turns whose folded activity is shown, by thread and the turn's closing block.
    open_summaries: HashSet<(usize, usize)>,
    /// The last thought line shown in each collapsed thought block. Entries are
    /// created only after hovering, so a growing block otherwise follows its
    /// newest line automatically.
    thought_selection: HashMap<(usize, usize), usize>,
    /// Thought blocks opened to show their whole text, by thread and block.
    open_thoughts: HashSet<(usize, usize)>,
    /// Threads with a running agent, least recently shown first.
    live: Vec<usize>,
    /// A save is already scheduled.
    saving: bool,
    /// A write of settings, for tabs that changed, is already scheduled.
    tabs_saving: bool,
    /// Where threads are saved; `None` when the database couldn't be opened,
    /// and nothing is.
    store: Option<store::Store>,
    git_snapshots: HashMap<PathBuf, Result<crate::git::Snapshot, String>>,
    git_diffs: HashMap<(PathBuf, bool), Result<crate::git::Diff, String>>,
    git_refreshing: bool,
    /// Counts readings of open files from disk; only the latest is shown.
    lsp_sync_generation: u64,
    /// How long the last refresh took to read; file events wait about that
    /// long again, so a build in an unignored folder can't keep git running nonstop.
    git_refresh_cost: Duration,
    /// Something changed during a refresh: read again once it lands.
    git_queued: bool,
    git_watch: Option<crate::git_watch::Watcher>,
    git_busy: bool,
    git_revision: usize,
    git_errors: HashMap<PathBuf, toast::GitFailure>,
    toast: Option<toast::Toast>,
    toast_count: usize,
    /// Worktrees picked in the Changes page, by thread and project folder. They
    /// win over what the thread's agent reported until it reports again.
    git_picks: HashMap<(Option<usize>, PathBuf), PathBuf>,
    commit_message: Entity<InputState>,
    clear_commit_message: Option<String>,
    /// An undone commit's message, to put back in an empty commit box.
    restore_commit_message: Option<String>,
    /// An agent writing a commit message for this folder's changes.
    commit_writing: Option<(PathBuf, Task<()>)>,
    /// A message an agent wrote, for the folder it was written for.
    written_commit_message: Option<(PathBuf, String)>,
    /// Which Git operation is running, so its button can say so.
    git_running: Option<GitRunning>,
    /// Confetti flying after a push landed.
    confetti: Option<confetti::Burst>,
    /// The stash a first click on Drop armed; a second click drops it.
    stash_drop_armed: Option<usize>,
    /// The section, staged or not, a first click on Discard all armed; a
    /// second click discards.
    discard_armed: Option<bool>,
    /// The commit button amends the last commit instead.
    amend: bool,
    /// When each repository's remote was last fetched unasked, and whether one is being fetched now.
    git_fetched: HashMap<PathBuf, std::time::Instant>,
    git_fetching: bool,
    /// Files of the last commit unticked while amending, to take out of it.
    amend_drop: HashSet<PathBuf>,
    /// The repository the Changes page shows, when a project spans several folders.
    git_repo: Option<PathBuf>,
    /// Text selected in the transcript.
    selection: select::Shared,
    /// Transcript text quoted into a draft, marked until the chip goes or is sent.
    quote_marks: Vec<select::QuoteMark>,
    /// The comment box open over a selection, until it's added or let go.
    comment: Option<comments::PendingComment>,
    /// Lines selected in a file or diff pane.
    line_selection: Option<panes::LineSelection>,
    /// Text selected in a file or diff pane, and which pane it is in.
    code_text: select::Shared,
    code_text_source: Option<panes::LineSource>,
    /// The word clicked in a file or diff pane, marked wherever it appears there.
    symbol: Option<symbols::SymbolMark>,
    /// Language servers for the files open in tabs.
    servers: lsp::Servers,
    /// The reasoning effort slider is showing.
    effort_open: bool,
    /// The usage widget is open while this redraws it.
    usage_tick: Option<Task<()>>,
    /// The working threads list over the status bar.
    working: working::Hover,
    /// The dashboard, while it shows in place of the threads and tabs.
    dashboard: Option<dashboard::Dashboard>,
    /// Where the effort slider's track was last painted, to map the pointer to a step.
    effort_track: Rc<std::cell::Cell<Bounds<Pixels>>>,
    effort_dragging: bool,
    /// The project being renamed, and the field its new name is typed in.
    renaming: Option<ProjectId>,
    rename_input: Entity<InputState>,
    /// The project being added, while its popover is open: the folders picked so far.
    new_project: Option<Vec<PathBuf>>,
    new_project_input: Entity<InputState>,
    /// The text fields of questions still waiting, by thread, question set and field.
    ask_inputs: HashMap<(usize, u64, String), Entity<InputState>>,
    /// Why a set of questions couldn't be sent yet, by thread and question set.
    ask_errors: HashMap<(usize, u64), String>,
    /// The waiting question card takes keys through this.
    ask_focus: FocusHandle,
    /// Where the keys are in that card: thread, question set, question, choice.
    ask_cursor: Option<(usize, u64, usize, usize)>,
    /// A question just arrived on the showing thread; the next frame moves the keys to it.
    focus_ask: bool,
    rename_position: Point<Pixels>,
    /// The file or folder being made from the Files page: the folder it goes
    /// in and whether it's a folder, with the field its name is typed in.
    creating: Option<(PathBuf, bool)>,
    /// The Files page's row last clicked, which ⌘ ⌫ sends to the Trash while
    /// the page has the keys.
    file_selected: Option<PathBuf>,
    files_focus: FocusHandle,
    create_input: Entity<InputState>,
    create_position: Point<Pixels>,
    /// The thread the composer's text belongs to, and what other threads had
    /// typed when they were left: text and the files mentioned in it.
    draft_owner: Option<usize>,
    drafts: HashMap<usize, composer::Draft>,
    restore_draft: bool,
    /// A project's commit message and thread search, kept while it isn't showing.
    project_inputs: HashMap<ProjectId, (String, String)>,
    restore_project_inputs: bool,
    /// Files and symbols to mention with `@`, for the current project.
    mention_index: Option<Rc<mentions::Index>>,
    mention_indexing: bool,
    mention_selected: usize,
    mention_scroll: ScrollHandle,
    mention_dismissed: bool,
    /// Code views scrolled sideways, by view: their line numbers stay put.
    sideways: Rc<RefCell<HashMap<SharedString, panes::Sideways>>>,
    /// The commit box was resized and the new height isn't saved yet; it is
    /// when the drag ends.
    commit_height_unsaved: bool,
    /// While a project is dragged along the rail: which one, and the gap it
    /// would drop into, counted as the index of the project below that gap.
    drop_slot: Option<(usize, usize)>,
    /// The rail's stale projects, folded into one tile: whether they're shown,
    /// and whether that's been toggled yet (so a closed fold doesn't animate
    /// shut when the window first opens).
    fold_open: bool,
    fold_toggled: bool,
    /// Where files dragged from Finder over the Files page would land.
    file_drop: Option<FileDrop>,
    /// What the rows under the pointer said on the last drag move, before it's
    /// taken up: the folder it would land in, and the folder row under it.
    file_drop_probe: Rc<RefCell<Option<(PathBuf, Option<PathBuf>)>>>,
    /// The usage limits each agent (by index) last reported, by window. They
    /// belong to the account, so any of the agent's threads updates them.
    limits: HashMap<usize, HashMap<String, agent::RateLimit>>,
    /// Other apps a file can be opened in, found once at startup.
    editors: Rc<crate::editors::Editors>,
    /// The mission in the mailbox and the streak; for the app, not a project.
    missions: crate::missions::Missions,
    /// What the mission card shows beyond the mission itself.
    mission_ui: missions::MissionUi,
    /// Phones paired to reach this Mac, and the ones connected.
    remote: remote::RemoteState,
    /// The window the workspace itself draws in, known from its first frame.
    main_window: Option<AnyWindowHandle>,
    /// Each open file's editor, by path, wherever it shows.
    edits: HashMap<PathBuf, editing::Edit>,
    /// The file line under the pointer, whose gutter shows its `+`.
    code_hover: Option<(PathBuf, usize)>,
    /// Windows of their own, out of the main one, each with tabs of files and threads.
    popouts: Vec<detached::Popout>,
    next_popout: usize,
    /// Files on the pointer in a drag macOS runs, out to anywhere.
    native_drag: Option<detached::NativeDrag>,
    /// The window the open popover belongs to, and the one the pointer was
    /// last in: overlays draw there, as a detached file shares this state.
    popup_window: Option<AnyWindowHandle>,
    pointer_window: Option<AnyWindowHandle>,
    /// Which window each popover trigger was last painted in.
    anchor_windows: Rc<RefCell<HashMap<&'static str, AnyWindowHandle>>>,
    _quit: Option<Subscription>,
}

/// A Git operation in progress, as far as the commit box cares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GitRunning {
    Commit,
    Push,
    Pull,
    Sync,
    Fetch,
    Undo,
    Stash,
    Branch,
    Other,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let thread_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search threads…"));
        let composer = cx.new(|cx| composer::Composer::new(window, cx).rows(2, 12).placeholder("Ask for a change, or how something works…"));
        cx.observe(&thread_search, |s, _, cx| {
            s.search_threads(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&composer, |_, _, cx| cx.notify()).detach();
        detached::listen_for_drag_ends(cx);
        let thread_find = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
        cx.subscribe(&thread_find, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.sync_thread_find(true, cx);
            }
        })
        .detach();
        let file_find = cx.new(|cx| InputState::new(window, cx).placeholder("Go to file…"));
        cx.subscribe(&file_find, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.file_query_changed(cx);
            }
        })
        .detach();
        let launcher = launcher::Launcher::new(window, cx);
        let history_search = cx.new(|cx| InputState::new(window, cx).placeholder("Find commits"));
        cx.subscribe(&history_search, |s, _, e: &gpui_component::input::InputEvent, cx| match e {
            gpui_component::input::InputEvent::Change => cx.notify(),
            gpui_component::input::InputEvent::PressEnter { secondary } => s.next_commit_match(*secondary, cx),
            _ => {}
        })
        .detach();
        let prefs_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings…"));
        cx.observe(&prefs_search, |_, _, cx| cx.notify()).detach();
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        cx.subscribe_in(&rename_input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                s.finish_rename(true, window, cx);
            }
        })
        .detach();
        let create_input = cx.new(|cx| InputState::new(window, cx).placeholder("name, or folder/name"));
        let new_project_input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        cx.subscribe_in(&new_project_input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                s.create_new_project(window, cx);
            }
        })
        .detach();
        let settings = Settings::load();
        let commit_message = git_panel::commit_input(settings.commit_box_height.is_some(), window, cx);
        let mut projects = vec![Project::chats()];
        projects.extend(settings.projects.iter().filter(|p| p.path.is_dir()).cloned().map(Project::open));
        let mut next_thread = 0;
        let store = store::Store::open();
        if let Some(store) = &store {
            for project in &mut projects {
                project.threads = store.load(project, &settings.agents, settings.agent, &mut next_thread);
            }
        }
        // Open where the app was last; failing that, on the first real project
        // when there is one.
        let last_open = settings.last_open.clone();
        let project =
            last_open.as_ref().and_then(|l| projects.iter().position(|p| p.key() == l.project)).unwrap_or(projects.len().min(2) - 1);
        let mut workspace = Self {
            focus: cx.focus_handle(),
            project,
            settings,
            projects,
            thread: 0,
            next_thread,
            tabs: vec![Tab { id: 0, kind: TabKind::Chat, pinned: false }],
            active: 0,
            next_tab: 1,
            side: Side::Context,
            threads_open: true,
            side_open: true,
            expanded: HashSet::new(),
            listings: HashMap::new(),
            listings_revision: 0,
            files: HashMap::new(),
            media: HashMap::new(),
            file_git: HashMap::new(),
            hunks_open: HashMap::new(),
            cursor_line: HashMap::new(),
            diff_blame: RefCell::new(HashMap::new()),
            diff_models: RefCell::new(HashMap::new()),
            histories: HashMap::new(),
            blame_cards: Default::default(),
            history_search,
            avatars: Default::default(),
            show_blame: true,
            previews: HashMap::new(),
            flash: None,
            terminals: HashMap::new(),
            browsers: HashMap::new(),
            agent_browsers: HashMap::new(),
            prototypes: HashMap::new(),
            thread_servers: HashMap::new(),
            views: HashMap::new(),
            thread_search,
            thread_find,
            thread_find_open: false,
            return_focus: None,
            file_find,
            file_find_open: false,
            file_find_selected: 0,
            file_find_scroll: ScrollHandle::new(),
            launcher,
            searches: HashMap::new(),
            thread_hits: None,
            thread_searching: None,
            icon_scan: None,
            composer,
            command_index: 0,
            tabs_scroll: ScrollHandle::new(),
            tab_in_view: std::cell::Cell::new(None),
            command_scroll: ScrollHandle::new(),
            thread_scroll: ScrollHandle::new(),
            side_scroll: ScrollHandle::new(),
            git_changes_scroll: ScrollHandle::new(),
            commands_dismissed: false,
            clear_composer: false,
            transcript: chat::Transcript::new(),
            shown: Default::default(),
            find_target: Default::default(),
            thread_waits: Vec::new(),
            subagent_scroll: ScrollHandle::new(),
            child_inputs: HashMap::new(),
            child_scroll: ScrollHandle::new(),
            follow: true,
            holding_transcript: None,
            thread_panels: cx.new(|_| ResizableState::default()),
            side_panels: cx.new(|_| ResizableState::default()),
            popup: None,
            popup_position: Point::default(),
            popup_corner: Corner::TopLeft,
            popup_anchor: None,
            menu_editor: None,
            popup_opened: Instant::now(),
            popup_from: Point::default(),
            popup_settled: Rc::default(),
            popup_closing: None,
            dismissed: None,
            anchors: Rc::default(),
            own_repo: None,
            update: Default::default(),
            update_checking: false,
            installing: false,
            install_percent: None,
            restart_pending: false,
            prefs_open: false,
            prefs_window: None,
            prefs_focus: cx.focus_handle(),
            prefs_section: Default::default(),
            prefs_search,
            prefs_page_scroll: ScrollHandle::new(),
            font_names: Rc::default(),
            instructions: HashMap::new(),
            open_tools: HashSet::new(),
            open_summaries: HashSet::new(),
            thought_selection: HashMap::new(),
            open_thoughts: HashSet::new(),
            live: Vec::new(),
            saving: false,
            tabs_saving: false,
            git_snapshots: HashMap::new(),
            git_diffs: HashMap::new(),
            git_refreshing: false,
            lsp_sync_generation: 0,
            git_refresh_cost: Duration::ZERO,
            git_queued: false,
            git_watch: None,
            git_busy: false,
            git_revision: 0,
            git_errors: HashMap::new(),
            toast: None,
            toast_count: 0,
            git_picks: HashMap::new(),
            commit_message,
            clear_commit_message: None,
            restore_commit_message: None,
            commit_writing: None,
            written_commit_message: None,
            git_running: None,
            confetti: None,
            stash_drop_armed: None,
            discard_armed: None,
            amend: false,
            git_fetched: HashMap::new(),
            git_fetching: false,
            amend_drop: HashSet::new(),
            git_repo: None,
            selection: Rc::new(std::cell::RefCell::new(select::Selection::keeping_texts())),
            quote_marks: Vec::new(),
            comment: None,
            line_selection: None,
            code_text: Rc::default(),
            code_text_source: None,
            symbol: None,
            servers: lsp::Servers::default(),
            effort_open: false,
            usage_tick: None,
            working: Default::default(),
            dashboard: None,
            effort_track: Rc::default(),
            effort_dragging: false,
            renaming: None,
            rename_input,
            creating: None,
            file_selected: None,
            files_focus: cx.focus_handle(),
            create_input,
            create_position: Point::default(),
            new_project: None,
            new_project_input,
            ask_inputs: HashMap::new(),
            ask_errors: HashMap::new(),
            ask_focus: cx.focus_handle(),
            ask_cursor: None,
            focus_ask: false,
            rename_position: Point::default(),
            draft_owner: None,
            drafts: HashMap::new(),
            restore_draft: false,
            project_inputs: HashMap::new(),
            restore_project_inputs: false,
            mention_index: None,
            mention_indexing: false,
            mention_selected: 0,
            mention_scroll: ScrollHandle::new(),
            mention_dismissed: false,
            sideways: Rc::default(),
            drop_slot: None,
            fold_open: false,
            fold_toggled: false,
            file_drop: None,
            file_drop_probe: Rc::default(),
            limits: HashMap::new(),
            commit_height_unsaved: false,
            window_active: window.is_window_active(),
            editors: Rc::default(),
            missions: crate::missions::Missions::from_saved(store.as_ref().map(|s| s.load_missions()).unwrap_or_default()),
            tasks: store.as_ref().map(|s| s.load_tasks()).unwrap_or_default(),
            mission_ui: missions::MissionUi::new(cx),
            store,
            remote: remote::RemoteState::new(),
            main_window: None,
            popouts: Vec::new(),
            next_popout: 0,
            native_drag: None,
            edits: HashMap::new(),
            code_hover: None,
            popup_window: None,
            pointer_window: None,
            anchor_windows: Rc::default(),
            _quit: None,
        };
        cx.spawn(async move |this, cx| {
            let editors = cx.background_executor().spawn(async { crate::editors::load() }).await;
            let _ = this.update(cx, |s, cx| {
                s.editors = Rc::new(editors);
                cx.notify();
            });
        })
        .detach();
        // Whatever hasn't been written yet is written on the way out.
        workspace._quit = Some(cx.on_app_quit(|s, cx| {
            if s.settings.save_mode != SaveMode::Manual {
                s.save_all_edits(cx);
            }
            s.save_now();
            s.lsp_shutdown();
            async {}
        }));
        crate::theme::set_fonts(
            workspace.settings.ui_font.as_deref(),
            workspace.settings.mono_font.as_deref(),
            workspace.settings.ui_font_size,
            workspace.settings.mono_font_size,
            workspace.settings.mono_font_weight,
            cx,
        );
        crate::theme::set_editor_font(workspace.settings.editor_font.as_deref(), workspace.settings.editor_font_size, cx);
        syntax::set_indentation(
            workspace.settings.tab_width.unwrap_or(syntax::DEFAULT_TAB_WIDTH),
            workspace.settings.indent_guides.unwrap_or(true),
        );
        // Before any agent starts, so each one is offered the worktree tool.
        workspace.listen_for_worktrees(cx);
        workspace.recover_tasks(cx);
        workspace.watch_prototypes(cx);
        workspace.watch_thread_servers(cx);
        // Reopen where things were left: the thread that was on show, or the
        // project's latest when that one was never saved or is gone.
        let threads = &workspace.current_project().threads;
        let resumed = last_open.and_then(|l| l.thread).and_then(|id| threads.iter().position(|t| t.stored == Some(id)));
        match resumed {
            Some(at) => workspace.select_thread(at, cx),
            None if threads.is_empty() => workspace.start_thread(cx),
            None => workspace.select_thread(workspace.first_listed(), cx),
        }
        workspace.restore_tabs(cx);
        workspace.start_git_watch(window, cx);
        workspace.listen_for_notification_clicks(window, cx);
        workspace.remote_init(cx);
        workspace.find_own_repo(cx);
        cx.observe_window_activation(window, |s, window, cx| {
            s.window_active = window.is_window_active();
            // Leaving the window is a change of focus too.
            if !s.window_active && s.settings.save_mode == SaveMode::FocusChange {
                s.save_all_edits(cx);
            }
            // Coming back to the window is seeing the thread on show.
            if s.window_active && let Some(t) = s.current_thread_mut() {
                crate::notify::withdraw(t.id);
                if t.unread {
                    t.unread = false;
                    s.save_soon(cx);
                    cx.notify();
                }
            }
        })
        .detach();
        workspace.observe_command_draft(cx);
        workspace.observe_mention_draft(cx);
        cx.subscribe_in(&workspace.composer, window, |s, _, e: &composer::ContextMenu, window, cx| s.composer_menu(e.0, window, cx))
            .detach();
        workspace.composer.update(cx, |s, cx| s.focus(window, cx));
        workspace
    }

    fn current_project(&self) -> &Project {
        &self.projects[self.project]
    }
    fn current_thread(&self) -> Option<&Thread> {
        self.current_project().threads.get(self.thread)
    }
    fn current_thread_mut(&mut self) -> Option<&mut Thread> {
        self.projects[self.project].threads.get_mut(self.thread)
    }
    /// The setting of the current thread that plays `role`, if its agent offers one.
    fn setting(&self, role: Role) -> Option<&Setting> {
        self.current_thread()?.settings.iter().find(|s| s.role == role)
    }
    fn agent_name(&self, thread: &Thread) -> &str {
        self.settings.agents.get(thread.agent).map_or("Agent", |a| a.name.as_str())
    }

    // ── Projects and threads ────────────────────────────────────────────────

    fn select_project(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_dashboard(cx);
        if self.project == index {
            return;
        }
        self.stash_transcript_place();
        // Tabs, the file tree and the terminal belong to the project that was
        // showing: put them away as they are, and bring back the new one's.
        let leaving = ProjectView {
            tabs: std::mem::take(&mut self.tabs),
            active: self.active,
            expanded: std::mem::take(&mut self.expanded),
            terminals: std::mem::take(&mut self.terminals),
            thread: self.current_thread().map(|t| t.id),
            git_repo: self.git_repo.take(),
        };
        let leaving_id = self.current_project().id;
        self.views.insert(leaving_id, leaving);
        let inputs = (self.commit_message.read(cx).value().to_string(), self.thread_search.read(cx).value().to_string());
        self.project_inputs.insert(leaving_id, inputs);
        self.restore_project_inputs = true;
        self.project = index;
        let id = self.current_project().id;
        let back = self.views.remove(&id);
        let thread = back.as_ref().and_then(|v| v.thread);
        let first_showing = back.is_none();
        match back {
            Some(view) => {
                self.tabs = view.tabs;
                self.expanded = view.expanded;
                self.terminals = view.terminals;
                self.git_repo = view.git_repo;
                self.active = view.active.min(self.tabs.len().saturating_sub(1));
            }
            None => {
                self.tabs = vec![Tab { id: self.next_tab, kind: TabKind::Chat, pinned: false }];
                self.next_tab += 1;
                self.active = 0;
            }
        }
        let threads = &self.projects[index].threads;
        match thread.and_then(|id| threads.iter().position(|t| t.id == id)) {
            Some(at) => {
                // Back to the same thread and the same tab.
                let active = self.active;
                self.select_thread(at, cx);
                self.active = active;
                self.focus_terminal(cx);
            }
            None if threads.is_empty() => self.start_thread(cx),
            None => self.select_thread(self.first_listed(), cx),
        }
        // First shown this launch: with the tabs it had last time.
        if first_showing {
            self.restore_tabs(cx);
        }
        self.refresh_git(cx);
    }
    /// Show a thread, starting its agent if it has none, so its models and
    /// settings are there before the next message.
    /// Put the composer's text away for the thread it belongs to.
    fn stash_draft(&mut self, cx: &App) {
        let Some(owner) = self.draft_owner else { return };
        let draft = self.composer.read(cx).content().clone();
        if draft.text.trim().is_empty() {
            self.drafts.remove(&owner);
        } else {
            self.drafts.insert(owner, draft);
        }
    }
    /// Look through the threads' contents for the search query, off the main
    /// thread, once typing pauses.
    fn search_threads(&mut self, cx: &mut Context<Self>) {
        let query = self.thread_search.read(cx).value().trim().to_string();
        let project = self.current_project().id;
        if query.is_empty() {
            self.thread_hits = None;
            self.thread_searching = None;
            return;
        }
        // The input also notifies on cursor moves and focus.
        let same = |p: ProjectId, q: &str| p == project && q == query;
        if self.thread_hits.as_ref().is_some_and(|r| same(r.project, &r.query))
            || self.thread_searching.as_ref().is_some_and(|(p, q, _)| same(*p, q))
        {
            return;
        }
        let task = cx.spawn({
            let query = query.clone();
            async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                // Threads read in are searched as they are, saved or not; the
                // rest through the database's index.
                let Ok(Some((mut docs, db, ids))) = this.update(cx, |s, _| {
                    let p = s.projects.iter().find(|p| p.id == project)?;
                    let docs: Vec<search::Doc> = p.threads.iter().filter(|t| !t.unloaded).map(search::doc).collect();
                    let ids: HashMap<i64, usize> = p.threads.iter().filter(|t| t.unloaded).filter_map(|t| Some((t.stored?, t.id))).collect();
                    let db = s.store.as_ref().map(|st| (st.path().to_path_buf(), store::search_key(p)));
                    Some((docs, db, ids))
                }) else {
                    return;
                };
                let hits = cx.background_executor().spawn({
                    let query = query.clone();
                    async move {
                        if let Some((path, key)) = db {
                            let rows = store::search(&path, &key, &query).unwrap_or_else(|e| {
                                eprintln!("chat: couldn't search threads: {e}");
                                Vec::new()
                            });
                            let mut by_thread: Vec<(usize, Vec<(usize, String)>)> = Vec::new();
                            for (stored, seq, text) in rows {
                                let Some(&id) = ids.get(&stored) else { continue };
                                match by_thread.last_mut() {
                                    Some((last, texts)) if *last == id => texts.push((seq, text)),
                                    _ => by_thread.push((id, vec![(seq, text)])),
                                }
                            }
                            docs.extend(by_thread.into_iter().map(|(id, texts)| search::doc_from(id, texts)));
                        }
                        search::run(&docs, &query)
                    }
                });
                let hits = hits.await;
                let _ = this.update(cx, |s, cx| {
                    s.thread_hits = Some(search::Results { project, query, hits });
                    s.thread_searching = None;
                    cx.notify();
                });
            }
        });
        self.thread_searching = Some((project, query, task));
    }

    /// A subagent tab shows one of the thread's calls; another thread has none of them.
    fn drop_foreign_subagent_tabs(&mut self) {
        let Some(t) = self.current_thread() else { return };
        let blocks = &t.blocks;
        let keep: Vec<bool> = self
            .tabs
            .iter()
            .map(|tab| match &tab.kind {
                TabKind::Subagent(id) => crate::model::find_subagent(blocks, id).is_some(),
                _ => true,
            })
            .collect();
        let mut keep = keep.into_iter();
        self.tabs.retain(|_| keep.next().unwrap_or(true));
    }

    fn select_thread(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_dashboard(cx);
        let id = self.current_project().threads.get(index).map(|t| t.id);
        self.stash_transcript_place();
        if id != self.draft_owner {
            self.stash_draft(cx);
            self.draft_owner = id;
            // The composer is refilled on the next render, which has the window it needs.
            self.restore_draft = true;
        }
        self.thread = index;
        // A saved thread's blocks are read in when it's first shown, off the
        // UI thread: a long thread took a moment to read and decode.
        let reader = self.store.as_ref().zip(self.projects[self.project].threads.get(index)).and_then(|(store, t)| store.blocks_reader(t));
        if let (Some(reader), Some(id)) = (reader, id) {
            cx.spawn(async move |this, cx| {
                let Some(loaded) = cx.background_executor().spawn(async move { reader() }).await else { return };
                this.update(cx, |s, cx| {
                    let Some(t) = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else { return };
                    store::fill_blocks(t, loaded);
                    if s.current_thread().is_some_and(|t| t.id == id) {
                        s.drop_foreign_subagent_tabs();
                        // Back where it was left, now there's somewhere to scroll to.
                        if s.follow || !s.restore_transcript_place(id) {
                            s.transcript.scroll_to_bottom();
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        self.remember_place();
        self.selection.borrow_mut().clear();
        self.active = 0;
        if self.projects[self.project].threads.get(index).is_some_and(|t| !t.unloaded) {
            self.drop_foreign_subagent_tabs();
        }
        // Back where the thread was left this session, or else at its end.
        self.follow = !id.is_some_and(|id| self.restore_transcript_place(id));
        if self.follow {
            self.transcript.scroll_to_bottom();
        }
        if let Some(t) = self.current_thread_mut() {
            t.unread = false;
            crate::notify::withdraw(t.id);
        }
        if let Some(t) = self.current_thread() {
            let id = t.id;
            if t.session.is_none() && t.problem.is_none() {
                self.connect(self.project, index, cx);
            }
            // Most recently shown goes last.
            if let Some(at) = self.live.iter().position(|l| *l == id) {
                self.live.remove(at);
                self.live.push(id);
            }
        }
        cx.notify();
    }
    /// Put a fresh thread at the top of the current project and connect its agent,
    /// so its models are there to pick from before the first message.
    fn start_thread(&mut self, cx: &mut Context<Self>) {
        // An untouched thread is already what a new one would be.
        let windowed: Vec<i64> = self.popout_threads().map(|(row, _)| row).collect();
        if let Some(blank) = self.current_project().threads.iter().position(|t| t.is_blank() && t.stored.is_none_or(|r| !windowed.contains(&r))) {
            return self.select_thread(blank, cx);
        }
        self.next_thread += 1;
        let mut thread = Thread::new(self.next_thread, self.starting_agent(self.project));
        thread.picks = self.starting_picks(self.project, thread.agent);
        self.projects[self.project].threads.insert(0, thread);
        self.select_thread(0, cx);
    }
    fn new_thread(&mut self, _: &NewThread, window: &mut Window, cx: &mut Context<Self>) {
        self.start_thread(cx);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }
    /// Write the rail back to settings: paths, names and folders.
    fn save_projects(&mut self) {
        self.settings.projects = self.projects.iter().filter_map(Project::entry).collect();
        // Picks go with their project.
        let kept: Vec<PathBuf> = self.projects.iter().map(|p| PathBuf::from(p.key())).collect();
        self.settings.project_picks.retain(|path, _| kept.contains(path));
        self.settings.project_agents.retain(|path, _| kept.contains(path));
        let _ = self.settings.save();
    }
    /// Add folders to a project. Its agents are told about them from their next session on.
    fn add_folders(&mut self, project: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects.get(project).is_none_or(|p| p.path.is_none()) {
            return;
        }
        // The panel doesn't block the rail, which may change while it's up.
        let project = self.projects[project].id;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add to project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                let Some(p) = s.projects.iter_mut().find(|p| p.id == project) else { return };
                for path in paths {
                    if !p.roots().contains(&path) {
                        p.folders.push(path);
                    }
                }
                s.save_projects();
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }
    /// Give a project a picture on the rail, or take it back to its initials.
    fn set_project_icon(&mut self, project: ProjectId, icon: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(p) = self.projects.iter_mut().find(|p| p.id == project) else { return };
        p.icon_drawn = icon.as_deref().and_then(crate::project_icon::drawable);
        // A picture that can't be drawn would only leave the initials, so it isn't kept.
        p.icon = icon.filter(|_| p.icon_drawn.is_some());
        self.save_projects();
        cx.notify();
    }
    /// Pick any picture on disk for the project's icon.
    fn choose_project_icon(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as icon".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.pop() else { return };
            let _ = this.update(cx, |s, cx| s.set_project_icon(project, Some(path), cx));
        })
        .detach();
    }
    fn remove_folder(&mut self, project: usize, folder: &Path, cx: &mut Context<Self>) {
        self.projects[project].folders.retain(|f| f != folder);
        if self.git_repo.as_deref() == Some(folder) {
            self.git_repo = None;
        }
        self.save_projects();
        self.refresh_git(cx);
        cx.notify();
    }
    /// Ask before taking a project off the rail.
    fn confirm_remove_project(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get(index).filter(|p| p.path.is_some()) else {
            return;
        };
        let message = format!("Remove “{}”?", project.name);
        // The prompt doesn't block the rail, which may change while it's up.
        let id = project.id;
        let detail = "Its folders stay on disk, and its threads are kept: add the folder again to get them back. Agents and terminals running in it are stopped.";
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &["Remove", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |s, cx| {
                    if let Some(index) = s.projects.iter().position(|p| p.id == id) {
                        s.remove_project(index, cx);
                    }
                });
            }
        })
        .detach();
    }
    /// Take a project off the rail. Its threads stay in the store, so adding
    /// the folder back brings them back. Chats can't be removed.
    fn remove_project(&mut self, index: usize, cx: &mut Context<Self>) {
        if index == 0 || self.projects.get(index).is_none_or(|p| p.path.is_none()) {
            return;
        }
        // Everything it has goes to disk before it goes.
        self.save_now();
        if self.project == index {
            self.select_project(index - 1, cx);
        }
        let project = self.projects.remove(index);
        let project_id = project.id;
        let ids: HashSet<usize> = project.threads.iter().map(|t| t.id).collect();
        // Dropping the sessions and the view stops its agents and shells.
        drop(project);
        self.live.retain(|id| !ids.contains(id));
        self.drafts.retain(|id, _| !ids.contains(id));
        self.git_picks.retain(|(thread, _), _| thread.is_none_or(|t| !ids.contains(&t)));
        let gone = project_id;
        self.views.remove(&gone);
        self.project_inputs.remove(&gone);
        if self.project > index {
            self.project -= 1;
        }
        self.renaming = self.renaming.filter(|&id| id != gone);
        self.drop_slot = None;
        if self.thread_hits.as_ref().is_some_and(|r| r.project == gone) {
            self.thread_hits = None;
        }
        if self.thread_searching.as_ref().is_some_and(|(p, _, _)| *p == gone) {
            self.thread_searching = None;
        }
        self.save_projects();
        cx.notify();
    }
    /// Move a project to another place on the rail. Chats stay first.
    fn move_project(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let len = self.projects.len();
        if from == to || from == 0 || to == 0 || from >= len || to >= len {
            return;
        }
        let project = self.projects.remove(from);
        self.projects.insert(to, project);
        // The one showing stays showing, wherever it went. Everything else is
        // kept by project id, so it follows its project.
        self.project = match self.project {
            i if i == from => to,
            i if from < to && i > from && i <= to => i - 1,
            i if from > to && i >= to && i < from => i + 1,
            i => i,
        };
        self.save_projects();
        cx.notify();
    }
    /// Show the rename field over the project, at `position`.
    fn start_rename(&mut self, project: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.projects.get(project).filter(|p| p.path.is_some()).map(|p| p.name.clone()) else {
            return;
        };
        self.renaming = Some(self.projects[project].id);
        self.rename_position = position;
        self.rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        // Typing replaces the old name, as in a Finder rename.
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        cx.notify();
    }
    /// Keep the typed name (an empty one goes back to the folder's), or drop it.
    fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.renaming.take() else {
            return;
        };
        if keep && let Some(project) = self.projects.iter_mut().find(|p| p.id == id) {
            let name = self.rename_input.read(cx).value().trim().to_string();
            project.name = match (&project.path, name.is_empty()) {
                (Some(path), true) => crate::model::folder_name(path),
                _ => name,
            };
            self.save_projects();
        }
        self.composer.update(cx, |c, cx| c.focus(window, cx));
        cx.notify();
    }

    // ── Agent sessions ──────────────────────────────────────────────────────

    /// Start the thread's agent and fold its events into the thread as they arrive.
    fn connect(&mut self, project: usize, thread: usize, cx: &mut Context<Self>) {
        let cwd = self.projects[project].path.clone().unwrap_or_else(Settings::scratch);
        let extra = self.projects[project].folders.clone();
        let roots = self.projects[project].roots();
        let t = &mut self.projects[project].threads[thread];
        let Some(spec) = self.settings.agents.get(t.agent).cloned() else {
            return;
        };
        let id = t.id;
        // Capture the latest choices before clearing the controls for reconnect.
        t.picks = t.current_picks();
        let tool = crate::worktree_tool::socket().map(|s| crate::worktree_tool::args(s, t.id, &roots));
        let tag = side::thread_tag(t.id);
        let (commands, mut events, run) = agent::connect(spec, cwd, extra, t.session_id.clone(), t.picks.clone(), tool, Some(tag));
        let driver = cx.background_executor().spawn(run);
        let listener = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |s, cx| s.on_event(id, event, cx)).is_err() {
                    break;
                }
            }
        });
        t.ready = false;
        t.supports_steering = false;
        t.problem = None;
        if t.state == ThreadState::Failed && t.is_blank() {
            t.state = ThreadState::Idle;
        }
        t.settings.clear();
        t.session = Some(Session { commands, _driver: driver, _listener: listener });
        self.live.retain(|l| *l != id);
        self.live.push(id);
        self.stop_idle_agents();
    }
    /// Take reports from agents' tools as they come.
    fn listen_for_worktrees(&mut self, cx: &mut Context<Self>) {
        let (tx, mut reports) = futures::channel::mpsc::unbounded();
        if crate::worktree_tool::listen(move |report, answer| {
            let _ = tx.unbounded_send((report, answer));
        })
        .is_err()
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            while let Some((report, answer)) = reports.next().await {
                let handled = this.update(cx, |s, cx| match report {
                    crate::worktree_tool::Message::Worktree(report) => s.on_worktree(report, cx),
                    crate::worktree_tool::Message::Title { thread, title } => s.on_title(thread, title, cx),
                    crate::worktree_tool::Message::Browser { thread, call } => match answer {
                        Some(answer) => s.on_browser_call(thread, call, answer, cx),
                        None => {}
                    },
                    crate::worktree_tool::Message::Threads { thread, call } => match answer {
                        Some(answer) => s.on_thread_call(thread, call, answer, cx),
                        None => {}
                    },
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
    /// Bring up the thread whose notification was clicked.
    fn listen_for_notification_clicks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut clicks) = crate::notify::init() else { return };
        cx.spawn_in(window, async move |this, cx| {
            while let Some(id) = clicks.next().await {
                if this.update_in(cx, |s, window, cx| s.reveal_thread(id, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
    fn reveal_thread(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.projects.iter().enumerate().find_map(|(p, project)| {
            project.threads.iter().position(|t| t.id == id).map(|t| (p, t))
        });
        let Some((project, thread)) = found else { return };
        cx.activate(true);
        window.activate_window();
        self.select_project(project, cx);
        self.select_thread(thread, cx);
    }
    /// A thread's agent says which worktree it works in for a project folder.
    fn on_worktree(&mut self, report: crate::worktree_tool::Report, cx: &mut Context<Self>) {
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == report.thread) else {
            return;
        };
        match report.worktree {
            Some(tree) => thread.worktrees.insert(report.folder.clone(), tree),
            None => thread.worktrees.remove(&report.folder),
        };
        // The agent's word is newer than a pick made before it.
        self.git_picks.remove(&(Some(report.thread), report.folder));
        self.save_soon(cx);
        self.refresh_git(cx);
        cx.notify();
    }
    /// A thread's agent renamed it.
    fn on_title(&mut self, id: usize, title: String, cx: &mut Context<Self>) {
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        thread.title = title.into();
        self.save_soon(cx);
        cx.notify();
    }
    /// Keep at most `LIVE_SESSIONS` agents running, stopping the ones shown
    /// longest ago. A thread mid-turn, or the one on screen, is never stopped.
    fn stop_idle_agents(&mut self) {
        let showing = self.current_thread().map(|t| t.id);
        while self.live.len() > LIVE_SESSIONS {
            let threads = self.projects.iter_mut().flat_map(|p| &mut p.threads);
            let mut threads: HashMap<usize, &mut Thread> = threads.map(|t| (t.id, t)).collect();
            let victim = self.live.iter().position(|id| {
                Some(*id) != showing && threads.get(id).is_none_or(|t| !t.is_active())
            });
            let Some(at) = victim else { break };
            let id = self.live.remove(at);
            if let Some(t) = threads.get_mut(&id) {
                if !t.settings.is_empty() {
                    t.picks = t.current_picks();
                }
                // Dropping the session kills the process; nothing is reported back.
                t.session = None;
                t.ready = false;
                t.supports_steering = false;
                t.settings.clear();
            }
        }
    }

    // ── Saving ──────────────────────────────────────────────────────────────

    /// Write threads to disk shortly; a burst of streamed chunks costs one write.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.saving, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(800)).await;
            let Ok(Some((writer, plan))) = this.update(cx, |s, _| {
                s.saving = false;
                s.save_plan()
            }) else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = store::write(&writer, &plan) {
                        eprintln!("chat: couldn't save threads: {e}");
                    }
                })
                .await;
        })
        .detach();
    }
    /// What to write now, with the connection to write it on. Threads put
    /// away a while are let go of here, once what they hold is in the plan.
    fn save_plan(&mut self) -> Option<(std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>, store::Plan)> {
        let store = self.store.as_mut()?;
        let mut plan = store.plan(&mut self.projects, &self.settings.agents);
        plan.tasks = self.tasks.clone();
        let writer = store.writer();
        self.unload_put_away(&plan.untouched());
        // A new thread has its id from its first save.
        self.remember_place();
        Some((writer, plan))
    }
    /// Note the project and thread on show in settings, for the next launch
    /// to open on. Written only when it changed.
    fn remember_place(&mut self) {
        let place = crate::settings::LastOpen { project: self.current_project().key(), thread: self.current_thread().and_then(|t| t.stored) };
        if self.settings.last_open.as_ref() != Some(&place) {
            self.settings.last_open = Some(place);
            let _ = self.settings.save();
        }
    }
    fn save_now(&mut self) {
        if let Some((writer, plan)) = self.save_plan()
            && let Err(e) = store::write(&writer, &plan)
        {
            eprintln!("chat: couldn't save threads: {e}");
        }
    }
    /// Let go of the blocks of saved threads nobody's looking at: not on
    /// show, not the one a project goes back to, with no agent running. Only
    /// those with nothing new to write, so a read can't race the write. They're
    /// read back in when next opened.
    fn unload_put_away(&mut self, saved: &HashSet<i64>) {
        let showing = self.current_thread().map(|t| t.id);
        let kept: HashSet<usize> = self.views.values().filter_map(|v| v.thread).chain(showing).collect();
        for t in self.projects.iter_mut().flat_map(|p| &mut p.threads) {
            if t.stored.is_some_and(|id| saved.contains(&id)) && !t.unloaded && t.session.is_none() && !t.is_active() && !kept.contains(&t.id) {
                t.blocks = Vec::new();
                t.saved = Vec::new();
                t.unloaded = true;
            }
        }
    }
    fn on_event(&mut self, id: usize, event: Event, cx: &mut Context<Self>) {
        self.remote_changed(id);
        let row = self.thread_at(id).and_then(|(p, i)| self.projects[p].threads[i].stored);
        // Showing in a window with focus: the main one's chat, or a thread's own.
        let seen = self.window_active && self.current_thread().is_some_and(|t| t.id == id)
            || row.is_some_and(|row| self.popout_threads().any(|(r, read)| read && r == row));
        let current = self.current_thread().is_some_and(|t| t.id == id);
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        // A connection that fails before it opens usually means the agent isn't installed or signed in.
        let failed_to_open = matches!(&event, Event::Closed(Some(_))) && !thread.ready;
        if let Event::RateLimit(limits) = &event {
            if let Some(store) = &mut self.store {
                store.note_limits(self.settings.agents.get(thread.agent).map_or("", |a| a.name.as_str()), limits);
            }
            let known = self.limits.entry(thread.agent).or_default();
            for limit in limits {
                known.insert(limit.window.clone(), limit.clone());
            }
        }
        let was_busy = thread.state.busy();
        let was_waiting = thread.state == ThreadState::Waiting;
        let blocks_before = thread.blocks.len();
        if current && matches!(event, Event::Ask { .. }) {
            self.focus_ask = true;
        }
        let asking = match &event {
            Event::Permission { title, .. } => Some(format!("Needs permission: {title}")),
            Event::Ask { message, questions, .. } => Some(
                Some(message.as_str())
                    .filter(|m| !m.trim().is_empty())
                    .or_else(|| questions.first().and_then(|q| q.prompt.as_deref().or(q.title.as_deref())))
                    .map_or("Has a question for you".into(), |m| format!("Asks: {m}")),
            ),
            _ => None,
        };
        // A fresh session with nothing to put back opens on the agent's own
        // defaults. One that saves picks as its defaults won't keep them, so
        // note them first, for projects that never picked.
        if let Event::Ready { settings, .. } = &event
            && thread.session_id.is_none()
            && thread.picks.is_empty()
            && let Some(spec) = self.settings.agents.get(thread.agent)
            && spec.saves_picks()
            && !self.settings.base_picks.contains_key(&spec.name)
        {
            let base = model_and_effort(settings);
            if !base.is_empty() {
                self.settings.base_picks.insert(spec.name.clone(), base);
                let _ = self.settings.save();
            }
        }
        thread.apply(event);
        // An agent that turns out not to be signed in gets its sign-in started for the person.
        let sign_in = thread.blocks.iter().skip(blocks_before).find_map(|b| match b {
            Block::SignIn { command: Some(command), .. } => Some(command.clone()),
            _ => None,
        });
        // Kept so the thread can be ranked while its session is stopped.
        if let Some(mode) = thread.settings.iter().find(|s| s.role == agent::Role::Mode) {
            thread.last_mode = Some(mode.current.clone());
        }
        let turn_over = was_busy && !thread.state.busy();
        let needs_person = !was_waiting && thread.state == ThreadState::Waiting;
        // A turn that finishes out of sight waits to be read.
        let ended = was_busy && matches!(thread.state, ThreadState::Done | ThreadState::Failed);
        if ended && !seen {
            thread.unread = true;
        }
        // Out of sight, a finished turn or a question for the user is worth a notification.
        let note = (!seen && self.settings.notifications != Some(false))
            .then(|| asking.or_else(|| ended.then(|| thread.ending_summary())))
            .flatten()
            .map(|body| (thread.title.to_string(), body));
        if let Some((title, body)) = note {
            let project = self.projects.iter().find(|p| p.threads.iter().any(|t| t.id == id));
            crate::notify::post(id, &title, project.map_or("", |p| p.name.as_str()), &body);
        }
        // A mission waiting on turns counts this one; an empty mailbox may get one.
        if ended {
            self.mission_turn_ended(cx);
        }
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        if failed_to_open && let Some(problem) = &mut thread.problem {
            let name = self.settings.agents.get(thread.agent).map_or("the agent", |a| a.name.as_str());
            problem.push_str(&format!("\nCheck that {name} is installed and signed in, then send your message again."));
        }
        // Follow new output only while pinned, so scrolling back to read isn't
        // undone by the next chunk, nor by a drag on the scrollbar.
        if current && self.follow && self.holding_transcript.is_none() {
            self.transcript.scroll_to_bottom();
        }
        if turn_over {
            self.on_turn_end(id, cx);
        }
        if let Some(command) = sign_in.filter(|_| current) {
            self.start_sign_in(&command, cx);
        }
        if needs_person {
            self.on_needs_person(id);
        }
        self.save_soon(cx);
        cx.notify();
        // A new build may be waiting on this turn to restart into.
        self.restart_when_idle(cx);
    }
    /// Switch the current thread to another agent. A blank thread just changes
    /// hands; a started one is handed off: the new agent opens a fresh session
    /// and gets a digest of the conversation with the next message. Not while
    /// a turn runs, since the old agent is still at work.
    fn set_agent(&mut self, agent: usize, cx: &mut Context<Self>) {
        self.settings.agent = agent;
        if let Some(name) = self.settings.agents.get(agent).map(|a| a.name.clone()) {
            let key = self.picks_key(self.project);
            self.settings.project_agents.insert(key, name);
        }
        let _ = self.settings.save();
        let (project, index) = (self.project, self.thread);
        let picks = self.starting_picks(project, agent);
        let to = self.settings.agents.get(agent).map(|a| a.name.clone());
        let from = self.current_thread().and_then(|t| self.settings.agents.get(t.agent)).map(|a| a.name.clone());
        let Some(thread) = self.current_thread_mut() else { return cx.notify() };
        if thread.agent == agent || thread.unloaded || thread.is_active() {
            return cx.notify();
        }
        if thread.blocks.is_empty() {
            thread.agent = agent;
            // The old agent's session and choices mean nothing to the new one:
            // reconnecting would try to resume that session and carry over its
            // model (Claude's "default", which Codex then runs with).
            thread.session_id = None;
            thread.settings.clear();
            thread.picks = picks;
        } else {
            let (Some(from), Some(to)) = (from, to) else { return cx.notify() };
            thread.hand_off(agent, &from, &to, picks);
            self.save_soon(cx);
        }
        self.connect(project, index, cx);
        cx.notify();
    }
    /// Change a session setting (model, effort, mode) on the live session.
    fn set_setting(&mut self, setting: String, choice: String, cx: &mut Context<Self>) {
        if let Some(thread) = self.current_thread_mut() {
            // Show the pick at once; the agent's reply settles what it really is.
            if let Some(s) = thread.settings.iter_mut().find(|s| s.id == setting) {
                s.current = choice.clone();
            }
            thread.send(Command::Set { setting, choice });
        }
        self.remember_picks();
        self.save_soon(cx);
        cx.notify();
    }
    /// Where a project's picks are filed in settings.
    fn picks_key(&self, project: usize) -> PathBuf {
        PathBuf::from(self.projects[project].key())
    }
    /// The agent a new thread in `project` starts with: the one last picked
    /// there, else the one its latest thread used, else the last picked anywhere.
    fn starting_agent(&self, project: usize) -> usize {
        let agents = &self.settings.agents;
        self.settings
            .project_agents
            .get(&self.picks_key(project))
            .and_then(|name| agents.iter().position(|a| &a.name == name))
            .or_else(|| {
                self.projects[project]
                    .threads
                    .iter()
                    .filter(|t| !t.is_blank() && t.agent < agents.len())
                    .max_by_key(|t| t.active_at.or(t.created_at))
                    .map(|t| t.agent)
            })
            .unwrap_or(self.settings.agent)
    }
    /// The model and effort a new thread in `project` starts on: those last
    /// picked there, else what the agent began on before any pick, if it keeps
    /// picks as its default. Nothing means the agent's own default.
    fn starting_picks(&self, project: usize, agent: usize) -> Vec<(String, String)> {
        let Some(name) = self.settings.agents.get(agent).map(|a| &a.name) else { return Vec::new() };
        self.settings
            .project_picks
            .get(&self.picks_key(project))
            .and_then(|by_agent| by_agent.get(name))
            .or_else(|| self.settings.base_picks.get(name))
            .cloned()
            .unwrap_or_default()
    }
    /// Note the current thread's model and effort as its project's, so the
    /// next thread there starts on them, and only there.
    fn remember_picks(&mut self) {
        let key = self.picks_key(self.project);
        let Some(thread) = self.current_thread() else { return };
        let Some(name) = self.settings.agents.get(thread.agent).map(|a| a.name.clone()) else { return };
        let picks = model_and_effort(&thread.settings);
        if picks.is_empty() {
            return;
        }
        self.settings.project_picks.entry(key).or_default().insert(name, picks);
        let _ = self.settings.save();
    }
    /// Answer permission request `id` of the thread with in-memory id `thread`.
    fn answer(&mut self, thread: usize, id: u64, answer: Option<(String, String)>, cx: &mut Context<Self>) {
        let Some((project, at)) = self.thread_at(thread) else { return };
        self.answer_at(project, at, id, answer, cx);
    }
    /// Answer permission request `id` of the thread at `project`, `thread`,
    /// if it's still waiting: ids count again in every session, so an old
    /// one may share it.
    fn answer_at(&mut self, project: usize, thread: usize, id: u64, answer: Option<(String, String)>, cx: &mut Context<Self>) {
        let Some(thread) = self.projects.get_mut(project).and_then(|p| p.threads.get_mut(thread)) else {
            return;
        };
        let Some(waiting) = thread.blocks.iter_mut().find_map(|b| match b {
            Block::Permission(p) if p.id == id && p.chosen.is_none() => Some(p),
            _ => None,
        }) else {
            return;
        };
        waiting.chosen = Some(answer.as_ref().map_or("Dismissed".into(), |(_, name)| name.clone()));
        thread.send(Command::Answer { id, answer: answer.map(|(id, _)| id) });
        if !thread.awaiting_user() && thread.state == ThreadState::Waiting {
            thread.state = ThreadState::Running;
        }
        cx.notify();
    }
    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(thread) = self.current_thread() {
            thread.send(Command::Cancel);
        }
        if let Some(row) = self.current_thread().and_then(|t| t.stored) {
            self.pause_children(row);
        }
        cx.notify();
    }
    /// Send the composer's text, either steering the active turn or queueing a
    /// follow-up according to the saved preference.
    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).content().trimmed();
        let title = composer_view::replace_file_mentions(&draft, composer_view::Mentions::Names);
        let shown = composer_view::replace_file_mentions(&draft, composer_view::Mentions::Chips);
        let text = composer_view::replace_file_mentions(&draft, composer_view::Mentions::Paths);
        let (project, index) = (self.project, self.thread);
        let mode = self.settings.follow_up_mode;
        let Some(thread) = self.current_thread() else {
            return;
        };
        // Nothing typed on a cut-off thread: pick it back up.
        let (shown, text) = if text.is_empty() && thread.interrupted() {
            ("Continue".to_string(), "Continue where you left off.".to_string())
        } else {
            (shown, text)
        };
        // The app's own commands: what they stand for goes to the agent, what
        // was typed stays in the transcript.
        // (An agent's own command of the same name is left to the agent.)
        let ours = !thread.commands.iter().any(|(name, _)| name == crate::canvas::COMMAND);
        let text = ours.then(|| crate::canvas::expand_command(&text)).flatten().unwrap_or(text);
        if text.is_empty() {
            return;
        }
        if thread.session.is_none() {
            self.connect(project, index, cx);
        }
        let thread = &mut self.projects[project].threads[index];
        if thread.blocks.is_empty() {
            thread.title = title.lines().next().unwrap_or_default().to_string().into();
        }
        let (id, row) = (thread.id, thread.stored);
        thread.submit(shown, text, mode == FollowUpMode::Steer);
        if let Some(row) = row {
            self.resume_children(row, cx);
        }
        self.quote_marks.retain(|m| m.thread != id);
        self.clear_composer = true;
        self.clear_browser_notes(cx);
        self.active = 0;
        self.follow = true;
        self.transcript.scroll_to_bottom();
        self.save_soon(cx);
        cx.notify();
    }

    // ── Tabs and panels ─────────────────────────────────────────────────────

    /// Focus the tab showing `kind`, opening one beside the chat if needed.
    fn open(&mut self, kind: TabKind, cx: &mut Context<Self>) {
        if let TabKind::Terminal(cwd) = &kind && !self.terminals.contains_key(cwd) {
            let view = terminal::TerminalView::new(cwd.clone(), cx).map_err(|e| SharedString::from(e.to_string()));
            self.terminals.insert(cwd.clone(), view);
        }
        if let TabKind::File(path) = &kind {
            // Already in a window of its own: bring that forward instead.
            if self.in_popout(path) {
                return self.open_detached(path.clone(), cx);
            }
            self.load_file(path.clone(), cx);
        }
        // A diff's file goes to its server too, so its lines can be looked up.
        if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
            let path = path.clone();
            self.lsp_open(&path, cx);
        }
        // Show a change at once; the refresh below brings everything else up to date.
        if let TabKind::GitDiff(path, staged) = &kind
            && !self.git_diffs.contains_key(&(path.clone(), *staged))
        {
            self.load_git_diff(path.clone(), *staged, cx);
        }
        self.active = match self.tabs.iter().position(|t| t.kind == kind) {
            Some(i) => i,
            // A terminal starts pinned, at the end of the fixed run after the chat.
            None if matches!(kind, TabKind::Terminal(_)) => {
                let at = self.tabs.iter().take_while(|t| t.fixed()).count();
                self.tabs.insert(at, Tab { id: self.next_tab, kind, pinned: true });
                self.next_tab += 1;
                at
            }
            None => {
                self.tabs.push(Tab { id: self.next_tab, kind, pinned: false });
                self.next_tab += 1;
                self.tabs.len() - 1
            }
        };
        self.refresh_git(cx);
        self.focus_terminal(cx);
        // Opened from a detached file (a jump to a definition, say): the tab is
        // in the main window, so show that.
        if let Some(main) = self.main_window.filter(|main| self.pointer_window.is_some_and(|w| w != *main)) {
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, _| window.activate_window());
            });
        }
        cx.notify();
    }
    /// Read a file to show, as lines or as a picture, with its Git marks.
    fn load_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(media) = media::kind(&path) {
            // Kept so the file counts as open, but never read as text.
            self.files.insert(path.clone(), Err("This file isn't text.".into()));
            self.open_media(path, media, cx);
        } else {
            // Not read again while its editor holds it: that may not be saved.
            if !self.edits.contains_key(&path) {
                self.files.insert(path.clone(), read_lines(&path));
            }
            self.load_file_git(path, cx);
        }
    }
    /// Drop what was read for `path` once neither a tab nor a window shows it,
    /// and let its server forget it.
    fn forget_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let shown = |p: &PathBuf| p == path;
        if self.in_popout(path) {
            return;
        }
        if !self.tabs.iter().any(|t| matches!(&t.kind, TabKind::File(p) if shown(p))) {
            // Saved first: saving reads the file back in.
            self.let_go_of_edit(path, cx);
            self.edits.remove(path);
            self.files.remove(path);
            self.media.remove(path);
            self.file_git.remove(path);
            self.hunks_open.remove(path);
        }
        if !self.tabs.iter().any(|t| matches!(&t.kind, TabKind::File(p) | TabKind::Diff(p) | TabKind::GitDiff(p, _) if shown(p))) {
            self.lsp_close(path, cx);
        }
    }
    /// Read an open file's gutter marks and blame off the main thread.
    pub(super) fn load_file_git(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let read = path.clone();
            let info = cx.background_executor().spawn(async move { crate::git::file_info(&read) }).await;
            let _ = this.update(cx, |s, cx| {
                // The tab may have closed meanwhile.
                if !s.files.contains_key(&path) {
                    return;
                }
                // Changes still there stay open; the rest close.
                if let Some(open) = s.hunks_open.get_mut(&path) {
                    let hunks = info.as_ref().map(|i| i.hunks.as_slice()).unwrap_or_default();
                    open.retain(|start| hunks.iter().any(|h| h.new.start == *start && !h.old.is_empty()));
                }
                match info {
                    Some(info) => s.file_git.insert(path, Rc::new(info)),
                    None => s.file_git.remove(&path),
                };
                cx.notify();
            });
        })
        .detach();
    }
    /// Open `path` in a tab and, given 1-based `lines`, scroll them into view
    /// and light them up for a moment.
    pub(super) fn open_at(&mut self, path: PathBuf, lines: Option<(usize, usize)>, cx: &mut Context<Self>) {
        self.open(TabKind::File(path.clone()), cx);
        let Some((first, last)) = lines else { return };
        let Some(Ok(file)) = self.files.get(&path) else { return };
        let Some(end) = file.lines.len().checked_sub(1) else { return };
        let first = first.saturating_sub(1).min(end);
        let last = last.saturating_sub(1).clamp(first, end);
        self.reveal_line(&path, first, cx);
        self.flash = Some(Flash { path, rows: first..=last, at: std::time::Instant::now() });
        cx.notify();
    }
    /// Take back the current thread's last message and what came after it: the
    /// message goes into the composer to edit, and sending it runs from there.
    fn edit_last_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (project, index) = (self.project, self.thread);
        let Some(name) = self.current_thread().and_then(|t| self.settings.agents.get(t.agent)).map(|a| a.name.clone()) else { return };
        let Some(text) = self.current_thread_mut().and_then(|t| t.rewind_last_prompt(&name)) else { return };
        // The old session still holds the dropped turns; the next message opens a fresh one.
        self.connect(project, index, cx);
        self.composer.update(cx, |c, cx| {
            c.set_value(&text, window, cx);
            c.focus(window, cx);
        });
        self.follow = true;
        self.save_soon(cx);
        cx.notify();
    }
    /// Open the project's terminal and type the agent's sign-in command into it.
    fn start_sign_in(&mut self, command: &str, cx: &mut Context<Self>) {
        let cwd = self.current_project().roots().into_iter().next().unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())));
        self.open(TabKind::Terminal(cwd.clone()), cx);
        if let Some(Ok(terminal)) = self.terminals.get(&cwd) {
            terminal.update(cx, |t, cx| t.type_text(&format!("{command}\n"), cx));
        }
    }
    fn focus_terminal(&self, cx: &mut Context<Self>) {
        if let TabKind::Terminal(cwd) = &self.tabs[self.active].kind
            && let Some(Ok(terminal)) = self.terminals.get(cwd)
        {
            terminal.update(cx, |s, cx| {
                s.request_focus = true;
                cx.notify();
            });
        }
    }
    /// Open a terminal: straight away in a single-folder project, otherwise
    /// asking which folder to start it in.
    fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.current_project().roots();
        if roots.len() < 2 {
            let cwd = roots.into_iter().next().unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())));
            return self.open(TabKind::Terminal(cwd), cx);
        }
        let weak = cx.weak_entity();
        let build: popover::Builder = Rc::new(move |cx: &App| {
            let Some(w) = weak.upgrade() else { return Vec::new() };
            let s = w.read(cx);
            let mut entries = vec![crate::menu::Entry::Label("Open terminal in".into())];
            for root in s.current_project().roots() {
                let running = s.terminals.get(&root).is_some_and(|t| t.is_ok());
                let mut item = crate::menu::Item::new(crate::model::folder_name(&root)).icon(gpui_component::IconName::Folder);
                if running {
                    item = item.detail("running");
                }
                let weak = weak.clone();
                entries.push(crate::menu::Entry::Item(item.on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| s.open(TabKind::Terminal(root.clone()), cx));
                })));
            }
            entries
        });
        self.open_popover(TERMINAL_BUTTON, Point::default(), Corner::TopRight, 240., None, build, window, cx);
    }
    fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.get(index).is_none_or(Tab::fixed) {
            return;
        }
        if let TabKind::File(path) = &self.tabs[index].kind
            && !self.in_popout(path)
            && self.needs_asking(path)
            && let Some(main) = self.main_window
        {
            let id = self.tabs[index].id;
            return self.ask_unsaved(path.clone(), main, move |s, cx| {
                if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                    s.close(i, cx);
                }
            }, cx);
        }
        if let TabKind::Terminal(cwd) = &self.tabs[index].kind {
            self.terminals.remove(cwd);
        }
        if let TabKind::Browser(id) = &self.tabs[index].kind {
            self.browsers.remove(id);
        }
        let kind = self.tabs.remove(index).kind;
        if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
            self.forget_file(path, cx);
        }
        if self.active >= index {
            self.active = self.active.saturating_sub(1);
        }
        cx.notify();
    }
    /// Close every tab but the one at `index` (and those that stay put), and show it.
    pub(super) fn close_others(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(keep) = self.tabs.get(index).map(|t| t.id) else { return };
        for i in (0..self.tabs.len()).rev() {
            if self.tabs[i].id != keep {
                self.close(i, cx);
            }
        }
        if let Some(i) = self.tabs.iter().position(|t| t.id == keep) {
            self.active = i;
        }
        self.focus_terminal(cx);
        cx.notify();
    }
    /// Pin or unpin the tab at `index`. Pinned tabs gather right after the chat,
    /// so cycling through tabs goes in the order they're shown.
    pub(super) fn toggle_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.get(index).is_none_or(|t| t.kind == TabKind::Chat) {
            return;
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let mut tab = self.tabs.remove(index);
        tab.pinned = !tab.pinned;
        // Pinning joins the end of the fixed run; unpinning leads the rest.
        let at = self.tabs.iter().take_while(|t| t.fixed()).count();
        self.tabs.insert(at, tab);
        if let Some(i) = active.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.active = i;
        }
        cx.notify();
    }
    fn cycle(&mut self, step: isize, cx: &mut Context<Self>) {
        let n = self.tabs.len() as isize;
        self.active = (self.active as isize + step).rem_euclid(n) as usize;
        self.focus_terminal(cx);
        cx.notify();
    }
    fn show_side(&mut self, side: Side, cx: &mut Context<Self>) {
        // Picking the page that's already showing folds the panel away.
        self.side_open = !(self.side_open && self.side == side);
        self.side = side;
        cx.notify();
    }
    fn toggle_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_path_buf());
            // Read again on every open, so new files show up.
            // A folder git ignores passes that on to what's inside.
            let ignored = path
                .parent()
                .and_then(|parent| self.listings.get(parent))
                .and_then(|entries| entries.iter().find(|e| e.path == path))
                .is_some_and(|e| e.ignored);
            self.listings.insert(path.to_path_buf(), list(path, ignored));
        }
        cx.notify();
    }

    /// Take up what the rows said about the drag's last move. A closed
    /// folder rested on opens after a moment, as in Finder.
    pub(super) fn take_file_drop_probe(&mut self, cx: &mut Context<Self>) {
        let next = self.file_drop_probe.borrow_mut().take().map(|(target, over)| FileDrop { target, over });
        if next == self.file_drop {
            return;
        }
        let over = next.as_ref().and_then(|d| d.over.clone()).filter(|f| !self.expanded.contains(f));
        let changed = self.file_drop.as_ref().and_then(|d| d.over.as_ref()) != next.as_ref().and_then(|d| d.over.as_ref());
        self.file_drop = next;
        if let Some(folder) = over.filter(|_| changed) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SPRING_DELAY).await;
                let _ = this.update(cx, |s, cx| {
                    let resting = s.file_drop.as_ref().is_some_and(|d| d.over.as_ref() == Some(&folder));
                    if resting && cx.has_active_drag() && !s.expanded.contains(&folder) {
                        s.toggle_folder(&folder, cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Copy what was dropped from Finder into `dir`, off the main thread, then
    /// show it: the folder opens and the listings are read again.
    pub(super) fn drop_files(&mut self, paths: Vec<PathBuf>, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Dragged from the Files page and let go on it: moved, not copied.
        if self.moving_files(&paths) {
            for path in paths {
                self.move_file(path, dir.clone(), window, cx);
            }
            return;
        }
        if paths.is_empty() || !dir.is_dir() {
            return;
        }
        let point = window.mouse_position();
        cx.spawn(async move |this, cx| {
            let copied = cx
                .background_executor()
                .spawn({
                    let dir = dir.clone();
                    async move { paths.iter().map(|p| crate::copy::copy_into(p, &dir)).collect::<Vec<_>>() }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.show_in_tree(&dir);
                s.refresh_listings(cx);
                let failed: Vec<String> = copied.into_iter().filter_map(Result::err).map(|e| e.to_string()).collect();
                match failed.as_slice() {
                    [] => {}
                    [one] => s.notice(format!("Couldn't copy: {one}"), point, cx),
                    many => s.notice(format!("Couldn't copy {} items: {}", many.len(), many[0]), point, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Read the Files page's showing folders again: the project's roots and the
    /// folders open beneath them, so files made, deleted or checked out show.
    pub(super) fn refresh_listings(&mut self, cx: &mut Context<Self>) {
        let roots = self.current_project().roots();
        let showing: Vec<(PathBuf, bool)> = self
            .listings
            .keys()
            .filter(|dir| roots.contains(dir) || (self.expanded.contains(*dir) && roots.iter().any(|r| dir.starts_with(r))))
            .map(|dir| {
                // A folder git ignores passes that on to what's inside.
                let ignored = dir
                    .parent()
                    .and_then(|parent| self.listings.get(parent))
                    .and_then(|entries| entries.iter().find(|e| &e.path == dir))
                    .is_some_and(|e| e.ignored);
                (dir.clone(), ignored)
            })
            .collect();
        if showing.is_empty() {
            return;
        }
        self.listings_revision += 1;
        let revision = self.listings_revision;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move { showing.into_iter().map(|(dir, ignored)| { let entries = list(&dir, ignored); (dir, entries) }).collect::<Vec<_>>() })
                .await;
            let _ = this.update(cx, |s, cx| {
                // A later read has started: it knows better.
                if s.listings_revision != revision {
                    return;
                }
                let mut changed = false;
                for (dir, entries) in read {
                    // A folder gone since lists as empty; its parent drops it.
                    if s.listings.get(&dir) != Some(&entries) {
                        s.listings.insert(dir, entries);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ── Popovers (as in Gitflow) ────────────────────────────────────────────

    /// Open a menu at its trigger: below it, or above when `corner` is a bottom one.
    #[allow(clippy::too_many_arguments)]
    fn open_popover(
        &mut self,
        anchor: &'static str,
        fallback: Point<Pixels>,
        corner: Corner,
        width: f32,
        search: Option<&str>,
        build: popover::Builder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup_window = Some(window.window_handle());
        let menu = cx.new(|cx| Menu::new(build, search, px(width), window, cx).without_chrome());
        menu.update(cx, |m, cx| m.focus(window, cx));
        cx.subscribe_in(&menu, window, |s, menu, _: &DismissEvent, window, cx| {
            // Only the menu still showing runs back into its trigger.
            let showing = s.popup.as_ref() == Some(menu);
            s.popup = None;
            if let Some(bounds) = s.popup_settled.take().filter(|_| showing) {
                s.popup_closing = Some(bubble::Closing {
                    from: s.popup_from,
                    bounds,
                    at: Instant::now(),
                    look: Self::bubble_look(cx),
                    window: window.window_handle(),
                });
            }
            s.dismissed = s.popup_anchor.take().map(|a| (a, Instant::now()));
            // Back to where the menu was opened from.
            if let Some(editor) = s.menu_editor.take() {
                // A file's code: the caret stays in it.
                editor.update(cx, |i, cx| i.focus(window, cx));
            } else if s.prefs_window == Some(window.window_handle()) {
                s.prefs_focus.focus(window);
            } else if s.main_window.is_some_and(|main| main != window.window_handle()) {
                // A detached file's window: back to its code.
                s.focus.focus(window);
            } else if s.renaming.is_some() || s.creating.is_some() {
                // The menu's item has just put the caret in the name field.
            } else if s.dismissed.is_some_and(|(a, _)| a == lsp::LOCATIONS) {
                // Back to the code the list was opened from.
                s.focus.focus(window);
            } else {
                s.composer.update(cx, |c, cx| c.focus(window, cx));
            }
            cx.notify();
        })
        .detach();
        self.popup_anchor = Some(anchor);
        self.popup_corner = corner;
        let here = window.window_handle();
        let painted_here = self.anchor_windows.borrow().get(anchor) == Some(&here);
        self.popup_position = self
            .anchors
            .borrow()
            .get(anchor)
            .filter(|_| painted_here)
            .map(|b| match corner {
                Corner::TopLeft => b.bottom_left() + point(px(0.), px(4.)),
                Corner::TopRight => b.bottom_right() + point(px(0.), px(4.)),
                Corner::BottomLeft => b.origin - point(px(0.), px(4.)),
                Corner::BottomRight => b.top_right() - point(px(0.), px(4.)),
            })
            .unwrap_or(fallback);
        // The drop grows from the trigger's edge that faces the menu.
        self.popup_from = self
            .anchors
            .borrow()
            .get(anchor)
            .filter(|_| painted_here)
            .map(|b| match corner {
                Corner::TopLeft | Corner::TopRight => point(b.center().x, b.bottom() - px(4.)),
                Corner::BottomLeft | Corner::BottomRight => point(b.center().x, b.top() + px(4.)),
            })
            .unwrap_or(fallback);
        self.popup_opened = Instant::now();
        self.popup_settled.set(None);
        self.popup_closing = None;
        self.popup = Some(menu);
        cx.notify();
    }

    fn bubble_look(cx: &App) -> bubble::Look {
        let colors = palette(cx);
        bubble::Look { surface: rgb(colors.popover).into(), border: rgb(colors.popover_border).into(), dark: colors.dark }
    }
}

/// Instruction files agents conventionally read: the project's own, then the
/// ones in your home folder that Claude Code and Codex read for every project.
fn instruction_files(root: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let project = root.into_iter().flat_map(|r| {
        ["AGENTS.md", "CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"].map(|name| (r.join(name), "project"))
    });
    let global = home.into_iter().flat_map(|h| {
        [(h.join(".claude/CLAUDE.md"), "global · Claude"), (h.join(".codex/AGENTS.md"), "global · Codex")]
    });
    project.chain(global).filter(|(path, _)| path.is_file()).collect()
}

/// A folder's entries: folders first, then files, each by name.
/// A folder's entries, folders first. With `ignored`, the folder is itself
/// ignored, and so is everything in it.
fn list(dir: &Path, ignored: bool) -> Vec<Entry> {
    // What a gitignore-aware walk one level down keeps; the rest git ignores.
    // It reads every `.gitignore` from the repository's root down, the
    // repository's own excludes and the user's global ones.
    let kept: HashSet<PathBuf> = if ignored {
        HashSet::new()
    } else {
        ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).build().flatten().map(|e| e.into_path()).collect()
    };
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let dir = e.file_type().is_ok_and(|t| t.is_dir());
            (!SKIPPED.contains(&name.as_str())).then(|| Entry {
                // A folder git keeps can still hold only what it ignores.
                ignored: ignored || !kept.contains(&path) || (dir && holds_only_ignored(&path)),
                dir,
                path,
                name: name.into(),
            })
        })
        .collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    entries
}

/// Whether a folder has something in it, but no file anywhere beneath it that
/// git doesn't ignore. The walk skips ignored folders, and stops at the first
/// file it keeps, so it stays short either way.
fn holds_only_ignored(dir: &Path) -> bool {
    let has_any = std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some());
    has_any
        && !ignore::WalkBuilder::new(dir)
            .hidden(false)
            .filter_entry(|e| !SKIPPED.contains(&e.file_name().to_string_lossy().as_ref()))
            .build()
            .flatten()
            .any(|e| e.file_type().is_some_and(|t| !t.is_dir()))
}

/// Rows of a file lit after a link jumped to them, fading out from `at`.
pub struct Flash {
    pub path: PathBuf,
    pub rows: std::ops::RangeInclusive<usize>,
    pub at: std::time::Instant,
}
impl Flash {
    const HOLD: f32 = 0.7;
    const FADE: f32 = 0.8;
    /// How lit the rows are now, from 1 down to 0.
    pub fn strength(&self) -> f32 {
        let t = self.at.elapsed().as_secs_f32();
        (1. - (t - Self::HOLD).max(0.) / Self::FADE).clamp(0., 1.)
    }
}

/// An open file's text, as its editor holds it, and its lines as shown
/// (tabs expanded), which positions from language servers are laid onto.
pub struct FileView {
    /// What language servers count positions in.
    pub text: String,
    pub lines: Vec<SharedString>,
}

fn read_lines(path: &Path) -> Result<Rc<FileView>, SharedString> {
    let size = std::fs::metadata(path).map_err(|e| SharedString::from(e.to_string()))?.len();
    if size > MAX_FILE {
        return Err("This file is too large to show here.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|_| SharedString::from("This file isn't text."))?;
    Ok(Rc::new(FileView::from_text(text)))
}

impl Workspace {
    /// The field a project's new name is typed in, floating by the project.
    fn rename_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        ui::col()
            .id("rename-project")
            .occlude()
            .w(px(240.))
            .p_2()
            .gap_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|s, _, window, cx| s.finish_rename(false, window, cx)))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.finish_rename(false, window, cx);
                }
            }))
            .child(ui::label(colors, "Rename project").px_1())
            .child(gpui_component::Sizable::small(gpui_component::input::Input::new(&self.rename_input)))
            .child(ui::label(colors, "↵ to save · esc to cancel").px_1().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)))
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::resizable::{h_resizable, resizable_panel};
        self.main_window.get_or_insert(window.window_handle());
        if self.main_window == Some(window.window_handle()) {
            self.sync_browsers(cx);
        }
        // Tabs are kept for the next launch as they change.
        self.note_tabs(cx);
        // The file showing gets its editor in this window.
        if let Some(TabKind::File(path)) = self.tabs.get(self.active).map(|t| t.kind.clone()) {
            self.ensure_editor(&path, window, cx);
        }
        // AppKit can strand the keys on the bare window after a page lets them go.
        browser::reclaim_keys(window);
        // With nothing focused, keys would stop at the window root; the workspace takes them instead.
        if window.focused(cx).is_none() {
            self.focus.focus(window);
        }
        self.prepare_ask_inputs(window, cx);
        if std::mem::take(&mut self.focus_ask) {
            // Not while a message is being typed: the card can wait for a click or Tab.
            let typing = self.composer.read(cx).is_focused(window) && !self.composer.read(cx).value().trim().is_empty();
            if !typing && let Some((thread, ask)) = self.waiting_ask().map(|(t, a)| (t, a.id)) {
                self.ask_cursor = Some((thread, ask, 0, 0));
                self.ask_cursor_start(window, cx);
            }
        }
        if std::mem::take(&mut self.clear_composer) {
            self.composer.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.restore_draft) {
            let draft = self.draft_owner.and_then(|o| self.drafts.remove(&o)).unwrap_or_default();
            self.composer.update(cx, |s, cx| s.set_content(draft, cx));
        }
        if std::mem::take(&mut self.restore_project_inputs) {
            let id = self.current_project().id;
            let (commit, search) = self.project_inputs.remove(&id).unwrap_or_default();
            self.commit_message.update(cx, |s, cx| s.set_value(commit, window, cx));
            self.thread_search.update(cx, |s, cx| s.set_value(search, window, cx));
        }
        if let Some(message) = self.restore_commit_message.take() {
            if self.commit_message.read(cx).value().trim().is_empty() {
                self.commit_message.update(cx, |s, cx| s.set_value(message, window, cx));
            }
        }
        if let Some((folder, message)) = self.written_commit_message.take() {
            if self.git_tree().as_deref() == Some(folder.as_path()) {
                self.commit_message.update(cx, |s, cx| s.set_value(message, window, cx));
            }
        }
        if let Some(committed) = self.clear_commit_message.take() {
            if self.commit_message.read(cx).value().as_ref() == committed {
                self.commit_message.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        // Instruction files are looked for once per project.
        let root = self.current_project().path.clone();
        if !self.instructions.contains_key(&root) {
            self.instructions.insert(root.clone(), instruction_files(root.as_deref()));
        }
        // The Files page lists the project root as soon as it is first shown.
        if let Some(root) = self.current_project().path.clone()
            && !self.listings.contains_key(&root)
        {
            self.listings.insert(root.clone(), list(&root, false));
        }
        let colors = palette(cx);
        let center = ui::col()
            .size_full()
            .min_w_0()
            .child(self.tabs_view(window, cx))
            .child(div().flex_1().min_h_0().child(self.content(window, cx)));
        let body = if self.side_open {
            h_resizable("side-panels")
                .with_state(&self.side_panels)
                .child(resizable_panel().size_range(px(420.)..Pixels::MAX).child(center))
                .child(
                    resizable_panel()
                        .size(px(300.))
                        .size_range(px(240.)..px(480.))
                        .child(self.side_view(cx)),
                )
                .into_any_element()
        } else {
            center.into_any_element()
        };
        let main = if self.dashboard_open() {
            self.dashboard_view(cx)
        } else if self.threads_open {
            h_resizable("thread-panels")
                .with_state(&self.thread_panels)
                .child(
                    resizable_panel()
                        .size(px(260.))
                        .size_range(px(200.)..px(400.))
                        .child(self.threads_view(cx)),
                )
                .child(resizable_panel().size_range(px(480.)..Pixels::MAX).child(body))
                .into_any_element()
        } else {
            body
        };
        ui::col()
            .relative()
            .size_full()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.text))
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::ui_size()))
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::add_project))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::add_to_chat))
            .on_action(cx.listener(|s, _: &ToggleThreads, _, cx| {
                s.threads_open = !s.threads_open;
                cx.notify();
            }))
            .on_action(cx.listener(|s, _: &ToggleSide, _, cx| {
                s.side_open = !s.side_open;
                cx.notify();
            }))
            .on_action(cx.listener(|s, _: &CloseTab, _, cx| s.close(s.active, cx)))
            .on_action(cx.listener(|s, _: &Save, _, cx| {
                if let Some(TabKind::File(path)) = s.tabs.get(s.active).map(|t| t.kind.clone()) {
                    s.save_edit(&path, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &NextTab, _, cx| s.cycle(1, cx)))
            .on_action(cx.listener(|s, _: &PreviousTab, _, cx| s.cycle(-1, cx)))
            .on_action(cx.listener(|s, _: &ShowContext, _, cx| s.show_side(Side::Context, cx)))
            .on_action(cx.listener(|s, _: &ShowChanges, _, cx| s.show_side(Side::Changes, cx)))
            .on_action(cx.listener(|s, _: &ShowFiles, _, cx| s.show_side(Side::Files, cx)))
            .on_action(cx.listener(|s, _: &OpenTerminal, window, cx| s.open_terminal(window, cx)))
            .on_action(cx.listener(|s, _: &OpenBrowser, window, cx| {
                s.open_browser(None, window, cx);
            }))
            .on_action(cx.listener(Self::open_prefs))
            .on_action(cx.listener(|s, _: &GoToDefinition, window, cx| s.go_to_definition(window, cx)))
            .on_action(cx.listener(|s, _: &FindReferences, window, cx| s.find_references(window, cx)))
            .on_action(cx.listener(|s, _: &GoBack, _, cx| s.go_back(cx)))
            .on_action(cx.listener(|s, _: &GoForward, _, cx| s.go_forward(cx)))
            .on_action(cx.listener(|s, _: &AskUp, window, cx| s.ask_step(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskDown, window, cx| s.ask_step(true, window, cx)))
            .on_action(cx.listener(|s, _: &AskNext, window, cx| s.ask_jump(true, window, cx)))
            .on_action(cx.listener(|s, _: &AskPrevious, window, cx| s.ask_jump(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskPick, window, cx| s.ask_pick(window, cx)))
            .on_action(cx.listener(|s, _: &AskSubmit, window, cx| s.ask_finish(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskSkip, window, cx| s.ask_finish(true, window, cx)))
            .on_action(cx.listener(|s, _: &Find, window, cx| s.find(window, cx)))
            .on_action(cx.listener(|s, _: &FindInThread, window, cx| s.open_thread_find(window, cx)))
            .on_action(cx.listener(|s, _: &FindNext, _, cx| s.thread_find_step(true, cx)))
            .on_action(cx.listener(|s, _: &FindPrevious, _, cx| s.thread_find_step(false, cx)))
            .on_action(cx.listener(|s, _: &CloseFind, window, cx| s.close_thread_find(window, cx)))
            .on_action(cx.listener(|s, _: &FindInFiles, window, cx| s.open_file_find(window, cx)))
            .on_action(cx.listener(|s, _: &CloseFileFind, window, cx| s.close_file_find(window, cx)))
            .on_action(cx.listener(|s, _: &OpenFound, _, cx| s.open_found(cx)))
            .on_action(cx.listener(|s, _: &FoundUp, _, cx| s.file_find_step(-1, cx)))
            .on_action(cx.listener(|s, _: &FoundDown, _, cx| s.file_find_step(1, cx)))
            .on_action(cx.listener(|s, _: &SearchProject, window, cx| s.open_project_search(window, cx)))
            .on_action(cx.listener(|s, _: &OpenLauncher, window, cx| s.open_launcher(window, cx)))
            .on_action(cx.listener(|s, _: &CloseLauncher, window, cx| s.close_launcher(window, cx)))
            .on_action(cx.listener(|s, _: &LauncherUp, _, cx| s.launcher_step(-1, cx)))
            .on_action(cx.listener(|s, _: &LauncherDown, _, cx| s.launcher_step(1, cx)))
            .on_action(cx.listener(|s, _: &LauncherPick, window, cx| s.launcher_pick(None, window, cx)))
            .on_action(cx.listener(|s, _: &GoToSymbol, window, cx| s.open_launcher_with("#", window, cx)))
            .on_action(cx.listener(|s, _: &GoToSymbolInFile, window, cx| s.open_launcher_with("@", window, cx)))
            .on_mouse_move(cx.listener(|s, _: &MouseMoveEvent, window, _| s.pointer_window = Some(window.window_handle())))
            // Letting go of ⌘ takes the link away from the word under the pointer.
            .on_modifiers_changed(cx.listener(|s, e: &ModifiersChangedEvent, _, cx| s.lsp_modifiers(e.modifiers.platform, cx)))
            // A click is the natural way to get the keys back, so it always does.
            .capture_any_mouse_down(|_, window, _| browser::reclaim_keys(window))
            // Escape interrupts the agent, as the transcript says it will.
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                let key = e.keystroke.key.as_str();
                // ⌘ C copies the transcript's selection once a click there took focus from the composer.
                if key == "c" && e.keystroke.modifiers.secondary() && s.focus.is_focused(window) {
                    // What's selected in a hover card comes first: it was selected last.
                    let card = s.servers.card_selection.borrow().text().filter(|_| s.servers.hover.is_some());
                    if let Some(text) = card.or_else(|| s.code_text_selected()).or_else(|| s.selection.borrow().text()) {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    return;
                }
                // Typing or pasting with nothing else taking keys starts the message in the composer.
                let m = e.keystroke.modifiers;
                // ⌘ ⌫ on the Files page sends the row last clicked to the Trash.
                if key == "backspace" && m.platform && !(m.control || m.alt || m.shift) && s.files_focus.is_focused(window) {
                    if let Some(path) = s.file_selected.clone() {
                        cx.stop_propagation();
                        s.confirm_trash(path, window, cx);
                    }
                    return;
                }
                let typing_here = (s.focus.is_focused(window) || s.files_focus.is_focused(window)) && matches!(s.tabs[s.active].kind, TabKind::Chat);
                if typing_here && key == "v" && m.platform && !(m.control || m.alt || m.function || m.shift) {
                    cx.stop_propagation();
                    s.composer.update(cx, |c, cx| c.focus(window, cx));
                    // The composer's own paste, so it behaves as if it had been focused.
                    window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
                    return;
                }
                if typing_here
                    && !(m.platform || m.control || m.function)
                    && let Some(text) = e.keystroke.key_char.as_ref().filter(|t| !t.chars().any(char::is_control))
                {
                    let text = text.clone();
                    cx.stop_propagation();
                    s.composer.update(cx, |c, cx| {
                        c.focus(window, cx);
                        c.insert(text, window, cx);
                    });
                    return;
                }
                if key != "escape" {
                    return;
                }
                // In an editor, Escape lets go of what's marked, a step at a
                // time, and never stops the agent.
                if s.editor_focused(window, cx) {
                    if s.servers.hover.as_ref().is_some_and(|h| h.text.is_some()) {
                        s.close_card(cx);
                    } else if s.line_selection.take().is_some() || s.symbol.take().is_some() {
                        cx.notify();
                    } else if let Some(edit) = s.edits.values().find(|e| e.input.read(cx).focus_handle(cx).is_focused(window)) {
                        edit.input.update(cx, |input, cx| input.unselect(window, cx));
                    }
                    return;
                }
                if s.servers.hover.as_ref().is_some_and(|h| h.text.is_some()) {
                    s.close_card(cx);
                } else if s.remote.open {
                    s.close_remote(cx);
                } else if s.effort_open {
                    s.close_effort(cx);
                } else if s.usage_open() {
                    s.close_usage(cx);
                } else if s.dashboard_open() {
                    s.close_dashboard(cx);
                } else if s.line_selection.is_some() {
                    s.line_selection = None;
                    cx.notify();
                } else if !s.code_text.borrow().is_empty() {
                    s.code_text.borrow_mut().clear();
                    cx.notify();
                } else if s.symbol.is_some() {
                    s.symbol = None;
                    cx.notify();
                } else if !s.selection.borrow().is_empty() {
                    s.selection.borrow_mut().clear();
                    cx.notify();
                } else if s.popup.is_none() && s.current_thread().is_some_and(|t| t.state.busy()) {
                    s.stop(cx);
                }
            }))
            .child(self.title(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.rail(cx))
                    .child(div().flex_1().min_w_0().child(main)),
            )
            .child(self.status(cx))
            .when_some(self.effort_open.then(|| self.effort_view(cx)).flatten(), |root, view| {
                let at = self.anchors.borrow().get("effort").map(|b| b.top_right() - point(px(0.), px(6.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomRight)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(view),
                    )
                    .with_priority(2),
                )
            })
            .when(self.remote.open, |root| {
                let at = self.anchors.borrow().get(remote::ANCHOR).map(|b| b.bottom_right() + point(px(6.), px(0.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomLeft)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(self.remote_view(cx)),
                    )
                    .with_priority(2),
                )
            })
            .when_some(self.working_view(cx), |root, view| {
                let at = self.anchors.borrow().get(working::ANCHOR).map(|b| b.top_right() + point(px(8.), px(-6.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomRight)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(view),
                    )
                    .with_priority(2),
                )
            })
            .when_some(self.usage_open().then(|| self.usage_view(cx)).flatten(), |root, view| {
                let at = self.anchors.borrow().get("usage").map(|b| b.top_right() - point(px(0.), px(6.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomRight)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(view),
                    )
                    .with_priority(2),
                )
            })
            .when_some(self.creating.is_some().then(|| self.create_view(cx)), |root, view| {
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .position(self.create_position)
                            .snap_to_window_with_margin(px(8.))
                            .child(view),
                    )
                    .with_priority(2),
                )
            })
            .when_some(self.renaming.is_some().then(|| self.rename_view(cx)), |root, view| {
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .position(self.rename_position)
                            .snap_to_window_with_margin(px(8.))
                            .child(view),
                    )
                    .with_priority(3),
                )
            })
            .when_some(self.new_project_view(cx), |root, view| root.child(view))
            // A comment on code shows where it was asked for: by the pointer, or,
            // asked from a detached window, above the composer.
            .when_some(self.comment.as_ref().filter(|c| !c.in_transcript()), |root, pending| {
                let viewport = window.viewport_size();
                let (corner, at) = match pending.at() {
                    Some(at) => (Corner::TopLeft, at + point(px(4.), px(12.))),
                    None => (Corner::BottomLeft, point((viewport.width - px(340.)) / 2., viewport.height - px(130.))),
                };
                root.child(
                    deferred(anchored().anchor(corner).position(at).snap_to_window_with_margin(px(8.)).child(self.comment_box(pending, cx)))
                        .with_priority(3),
                )
            })
            .when(self.launcher.open, |root| root.child(deferred(self.launcher_view(window, cx)).with_priority(4)))
            .when_some(self.mission_overlay(cx), |root, card| root.child(card))
            .when_some(self.toast_view(cx), |root, toast| root.child(toast))
            .when_some(self.confetti_overlay(), |root, burst| root.child(burst))
            .children(self.window_overlays(window.window_handle(), cx))
    }
}

#[cfg(test)]
mod listing_tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
    use super::list;
    use std::path::Path;

    fn ignored(entries: &[super::Entry], name: &str) -> bool {
        entries.iter().find(|e| e.name.as_ref() == name).unwrap_or_else(|| panic!("{name} isn't listed")).ignored
    }

    #[test]
    fn marks_what_git_ignores() {
        let dir = std::env::temp_dir().join(format!("chat-ignored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in [
            (".gitignore", "build/\n*.log\n"),
            ("main.rs", ""),
            ("debug.log", ""),
            ("build/out.txt", ""),
            ("nested/.gitignore", "secret.txt\n"),
            ("nested/secret.txt", ""),
            ("nested/kept.txt", ""),
            ("cache/.gitignore", "*\n"),
            ("cache/blob.bin", ""),
            ("logs/today.log", ""),
        ] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);

        let top = list(&dir, false);
        assert!(!ignored(&top, "main.rs") && !ignored(&top, ".gitignore") && !ignored(&top, "nested"));
        assert!(ignored(&top, "debug.log") && ignored(&top, "build"));
        // Folders git keeps, but whose every file it ignores, fade too.
        assert!(ignored(&top, "cache") && ignored(&top, "logs"));
        // Nested rules count in their own folder.
        let nested = list(&dir.join("nested"), false);
        assert!(ignored(&nested, "secret.txt") && !ignored(&nested, "kept.txt"));
        // Inside an ignored folder, everything is.
        assert!(ignored(&list(&dir.join("build"), true), "out.txt"));
        // Outside a repository nothing is ignored.
        let loose = std::env::temp_dir().join(format!("chat-loose-{}", std::process::id()));
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::write(loose.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(loose.join("x.log"), "").unwrap();
        assert!(!ignored(&list(Path::new(&loose), false), "x.log"));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&loose).unwrap();
    }
}

/// The model and effort among a session's settings, as picks.
fn model_and_effort(settings: &[Setting]) -> Vec<(String, String)> {
    settings.iter().filter(|s| matches!(s.role, Role::Model | Role::Effort)).map(|s| (s.id.clone(), s.current.clone())).collect()
}
