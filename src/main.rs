// The non-UI half lives in crates/core; re-exported here so `crate::agent`
// and friends keep resolving across the app.
use chat_core::{
    agent, canvas, copy, editors, git, git_watch, graph, icons, lsp, missions, model, notify, pasteboard, project_icon, rank, reap, remote,
    settings, stats, store, task, thread_tool, worktree_tool,
};
use chat_widgets::{menu, theme};
mod workspace;
use gpui::*;
use gpui_component::{Root, TitleBar};
use workspace::*;

/// The app's keys, shared with the tests that drive it.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-b", ToggleThreads, None),
        KeyBinding::new("cmd-alt-b", ToggleSide, None),
        KeyBinding::new("cmd-n", NewThread, None),
        KeyBinding::new("cmd-shift-n", NewWindow, None),
        KeyBinding::new("cmd-o", AddProject, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-shift-[", PreviousTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("cmd-1", ShowContext, None),
        KeyBinding::new("cmd-2", ShowChanges, None),
        KeyBinding::new("cmd-3", ShowFiles, None),
        KeyBinding::new("ctrl-`", OpenTerminal, None),
        KeyBinding::new("cmd-shift-t", OpenTerminal, None),
        KeyBinding::new("cmd-shift-b", OpenBrowser, None),
        KeyBinding::new("enter", Submit, Some("Composer > Input")),
        KeyBinding::new(
            "shift-enter",
            gpui_component::input::Enter { secondary: false },
            Some("Composer > Input"),
        ),
        // A waiting question card: choose, move between questions, send or skip.
        KeyBinding::new("up", AskUp, Some("Ask")),
        KeyBinding::new("down", AskDown, Some("Ask")),
        KeyBinding::new("space", AskPick, Some("Ask")),
        KeyBinding::new("enter", AskPick, Some("Ask")),
        KeyBinding::new("tab", AskNext, Some("Ask")),
        KeyBinding::new("shift-tab", AskPrevious, Some("Ask")),
        KeyBinding::new("cmd-enter", AskSubmit, Some("Ask")),
        KeyBinding::new("escape", AskSkip, Some("Ask")),
        KeyBinding::new("cmd-,", OpenPreferences, None),
        KeyBinding::new("cmd-l", AddToChat, None),
        KeyBinding::new("f12", GoToDefinition, None),
        KeyBinding::new("shift-f12", FindReferences, None),
        KeyBinding::new("ctrl--", GoBack, None),
        KeyBinding::new("ctrl-shift--", GoForward, None),
        KeyBinding::new("cmd-q", Quit, None),
        // Find in the thread, or in the file showing: over the composer too,
        // where the input would take ⌘ F.
        KeyBinding::new("cmd-f", Find, None),
        KeyBinding::new("cmd-f", Find, Some("Composer > Input")),
        KeyBinding::new("cmd-f", Find, Some("ThreadFind > Input")),
        KeyBinding::new("enter", FindNext, Some("ThreadFind > Input")),
        KeyBinding::new("shift-enter", FindPrevious, Some("ThreadFind > Input")),
        KeyBinding::new("cmd-g", FindNext, None),
        KeyBinding::new("cmd-shift-g", FindPrevious, None),
        KeyBinding::new("escape", CloseFind, Some("ThreadFind > Input")),
        // Find a file by name, on the Files page.
        KeyBinding::new("cmd-shift-o", FindInFiles, None),
        KeyBinding::new("enter", OpenFound, Some("FileFind > Input")),
        KeyBinding::new("up", FoundUp, Some("FileFind > Input")),
        KeyBinding::new("down", FoundDown, Some("FileFind > Input")),
        KeyBinding::new("escape", CloseFileFind, Some("FileFind > Input")),
        // Search across the project's files, in a tab of its own.
        KeyBinding::new("cmd-shift-f", SearchProject, None),
        KeyBinding::new("cmd-shift-f", SearchProject, Some("Composer > Input")),
        KeyBinding::new("alt-cmd-c", SearchCase, Some("ProjectSearch")),
        KeyBinding::new("alt-cmd-w", SearchWord, Some("ProjectSearch")),
        KeyBinding::new("alt-cmd-x", SearchRegex, Some("ProjectSearch")),
        KeyBinding::new("alt-cmd-r", SearchReplace, Some("ProjectSearch")),
        KeyBinding::new("alt-cmd-f", SearchFilters, Some("ProjectSearch")),
        KeyBinding::new("up", SearchUp, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("down", SearchDown, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("enter", SearchPick, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("enter", SearchReplaceAll, Some("ProjectSearchReplace > Input")),
        KeyBinding::new("cmd-enter", SearchReplaceAll, Some("ProjectSearch")),
        // The ⌘ K panel: tabs, threads, projects and commands in one list.
        KeyBinding::new("cmd-k", OpenLauncher, None),
        KeyBinding::new("cmd-t", GoToSymbol, None),
        KeyBinding::new("cmd-r", GoToSymbolInFile, None),
        KeyBinding::new("enter", LauncherPick, Some("Launcher > Input")),
        KeyBinding::new("up", LauncherUp, Some("Launcher > Input")),
        KeyBinding::new("down", LauncherDown, Some("Launcher > Input")),
        KeyBinding::new("escape", CloseLauncher, Some("Launcher > Input")),
    ]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(worktree_tool::FLAG) {
        worktree_tool::serve(&args[1..]);
        return;
    }
    // The login shell's PATH takes a moment; find it before anything needs it.
    chat_core::agent::warm_shell_path();
    let app = Application::new().with_assets(icons::Assets);
    // Files opened with Chat from Finder (its Open With menu, or dropped on
    // the Dock icon) arrive here, before the app is up when they launched it.
    let (opened, mut to_open) = futures::channel::mpsc::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = opened.unbounded_send(urls);
    });
    app.run(move |cx| {
        gpui_component::init(cx);
        theme::init(cx);
        cx.bind_keys(key_bindings());
        // After the app's keys: a context-free binding ties with the deepest
        // context, and the later one wins, so the terminal's ⌘ F must come last.
        workspace::init_terminal_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        // Nothing the app started outlives it: agents, what they ran, language
        // servers, shells. Signals that end it get the same treatment.
        reap::on_signals();
        cx.on_app_quit(|_| {
            worktree_tool::cleanup();
            reap::all();
            async {}
        })
        .detach();
        cx.set_menus(vec![
            Menu {
                name: "Chat".into(),
                items: vec![
                    MenuItem::action("Preferences…", OpenPreferences),
                    MenuItem::separator(),
                    MenuItem::action("Quit Chat", Quit),
                ],
            },
            Menu {
                name: "File".into(),
                items: vec![
                    MenuItem::action("New Thread", NewThread),
                    MenuItem::action("New Window", NewWindow),
                    MenuItem::action("Add Project…", AddProject),
                    MenuItem::action("Open Terminal", OpenTerminal),
                    MenuItem::action("Open Browser", OpenBrowser),
                    MenuItem::separator(),
                    MenuItem::action("Save", Save),
                    MenuItem::action("Close Tab", CloseTab),
                ],
            },
            Menu {
                name: "View".into(),
                items: vec![
                    MenuItem::action("Context", ShowContext),
                    MenuItem::action("Changes", ShowChanges),
                    MenuItem::action("Files", ShowFiles),
                    MenuItem::separator(),
                    MenuItem::action("Toggle Threads", ToggleThreads),
                    MenuItem::action("Toggle Side Panel", ToggleSide),
                    MenuItem::separator(),
                    MenuItem::action("Next Tab", NextTab),
                    MenuItem::action("Previous Tab", PreviousTab),
                ],
            },
        ]);
        let workspace = open_main_window(cx);
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(urls) = to_open.next().await {
                let paths: Vec<_> = urls.iter().filter_map(|u| file_path(u)).collect();
                let _ = cx.update(|cx| {
                    for path in paths {
                        if path.is_dir() {
                            // `chat .` from a terminal: open the folder as a project.
                            let _ = workspace.update(cx, |s, cx| s.open_folder(path, cx));
                        } else if path.is_file() {
                            let _ = workspace.update(cx, |s, cx| s.open_detached(path, cx));
                        }
                    }
                    cx.activate(true);
                });
            }
        })
        .detach();
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

/// The main window, around the workspace it returns.
fn open_main_window(cx: &mut App) -> WeakEntity<Workspace> {
    let workspace = std::rc::Rc::new(std::cell::RefCell::new(WeakEntity::new_invalid()));
    let made = workspace.clone();
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitleBar::title_bar_options()),
                // Draw our own title bar on Linux rather than get a second one from the window manager.
                window_decorations: if cfg!(target_os = "linux") { Some(gpui::WindowDecorations::Client) } else { None },
                app_id: Some("chat".into()),
                window_min_size: Some(size(px(980.), px(600.))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Chat");
                theme::sync(window, cx);
                window.observe_window_appearance(theme::sync).detach();
                let view = cx.new(|cx| Workspace::new(window, cx));
                *made.borrow_mut() = view.downgrade();
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .expect("Could not open Chat window");
    workspace.borrow().clone()
}

/// The path in a `file://` URL, its escapes undone.
fn file_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // Past any host (`localhost`, usually none), at the path's first slash.
    let rest = &rest[rest.find('/')?..];
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(a), Some(b)) = (bytes.get(i + 1).and_then(|&b| hex(b)), bytes.get(i + 2).and_then(|&b| hex(b)))
        {
            out.push((a * 16 + b) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(out).into())
}

#[cfg(test)]
mod open_url_tests {
    #[test]
    fn reads_file_urls() {
        assert_eq!(super::file_path("file:///Users/me/a%20b/main.rs"), Some("/Users/me/a b/main.rs".into()));
        assert_eq!(super::file_path("file://localhost/tmp/x%C3%A9.txt"), Some("/tmp/xé.txt".into()));
        assert_eq!(super::file_path("https://example.com/x"), None);
    }
}
