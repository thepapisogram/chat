//! Working on Chat in Chat: when one of the projects is Chat's own repository,
//! a button on the rail builds and installs it, then restarts into the new build.
use super::*;
use crate::git;
use gpui_component::IconName;
use std::process::{Command, Stdio};
use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

/// The build hasn't said how far it has got.
const NO_PROGRESS: u8 = u8::MAX;

/// Chat's own repository, as its `origin` remote names it (SSH or HTTPS).
const ORIGINS: &[&str] = &["github.com:blackmann/chat", "github.com/blackmann/chat"];

/// Whether `folder` is a checkout of Chat itself.
fn is_own_repo(folder: &Path) -> bool {
    let Ok(out) = Command::new("git").arg("-C").arg(folder).args(["remote", "-v"]).output() else { return false };
    if !out.status.success() {
        return false;
    }
    // Any remote counts, so a fork (or `upstream` beside it) is still Chat.
    let remotes = String::from_utf8_lossy(&out.stdout);
    let is_chat = remotes.lines().filter_map(|l| l.split_whitespace().nth(1)).any(|url| {
        let url = url.trim_end_matches('/');
        let url = url.strip_suffix(".git").unwrap_or(url);
        ORIGINS.iter().any(|o| url.ends_with(o)) || url.ends_with("/chat") && folder.join("Cargo.toml").is_file()
    });
    is_chat && folder.join("scripts/install-app.sh").is_file()
}

/// Where the install script puts the app, as it decides it.
#[cfg(target_os = "macos")]
fn installed_app() -> PathBuf {
    std::env::var_os("CHAT_INSTALL_DIR").map_or_else(|| PathBuf::from("/Applications"), PathBuf::from).join("Chat.app")
}

/// Where the install script puts the binary on Linux, as it decides it.
#[cfg(not(target_os = "macos"))]
fn installed_app() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    std::env::var_os("CHAT_INSTALL_DIR").map(PathBuf::from).or_else(|| data.map(|d| d.join("chat"))).unwrap_or_default().join("chat")
}

/// The command that opens the installed build, run once this one has gone.
#[cfg(target_os = "macos")]
const OPEN: &str = "open";
#[cfg(not(target_os = "macos"))]
const OPEN: &str = "setsid";

/// The commit this build was made from, if it was made in a Git checkout.
const BUILT_FROM: &str = env!("CHAT_COMMIT");

/// How far Chat's repository has moved past this build: commits checked out
/// since it was made, and commits a fetch found on the remote not yet pulled.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Update {
    pub(super) new: usize,
    pub(super) upstream: usize,
}

/// Count the commits `range` covers, if Git can.
fn count(repo: &Path, range: &str) -> Option<usize> {
    let out = Command::new("git").arg("-C").arg(repo).args(["rev-list", "--count", range]).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().parse().ok()).flatten()
}

/// Where `repo` stands against this build.
fn update_in(repo: &Path) -> Update {
    let upstream = count(repo, "HEAD..@{u}").unwrap_or(0);
    if BUILT_FROM.is_empty() {
        return Update { new: 0, upstream };
    }
    let head = Command::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD"]).output().ok();
    let head = head.filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let new = match head {
        Some(head) if head == BUILT_FROM => 0,
        // A commit this checkout doesn't have (built elsewhere, or rebased
        // away) still differs: one new build to install.
        Some(_) => count(repo, &format!("{BUILT_FROM}..HEAD")).filter(|n| *n > 0).unwrap_or(1),
        None => 0,
    };
    Update { new, upstream }
}

/// The share of the build done, from the `Building [===>  ] 123/456` line Cargo
/// draws. It counts compile units, not time, so it's an estimate.
fn progress(line: &str) -> Option<u8> {
    let (_, rest) = line.split_once("] ")?;
    let (done, rest) = rest.split_once('/')?;
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let (done, total) = (done.trim().parse::<u64>().ok()?, total.parse::<u64>().ok()?);
    (total > 0).then(|| (done * 100 / total).min(100) as u8)
}

/// Whether the checkout differs from this build: a commit it wasn't made
/// from, or edits to tracked files. A build made outside Git can't be compared, so it's rebuilt.
fn needs_build(repo: &Path) -> bool {
    if BUILT_FROM.is_empty() || update_in(repo).new > 0 {
        return true;
    }
    let status = Command::new("git").arg("-C").arg(repo).args(["status", "--porcelain", "--untracked-files=no"]).output();
    status.map_or(true, |o| !o.status.success() || !o.stdout.is_empty())
}

/// The script's output, cut to its last lines: errors come at the end.
fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.trim_end().lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

impl Workspace {
    /// Look for Chat's own repository among the projects, off the main thread.
    pub(super) fn find_own_repo(&mut self, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self.projects.iter().filter_map(|p| p.path.clone()).collect();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { folders.into_iter().find(|f| is_own_repo(f)) }).await;
            let _ = this.update(cx, |s, cx| {
                s.own_repo = found;
                s.check_for_update(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Work out how far Chat's repository has moved past this build, fetching
    /// its remote first when that's due (as the Changes page does for the
    /// repository it shows). Called as Git changes and now and then besides.
    pub(super) fn check_for_update(&mut self, cx: &mut Context<Self>) {
        const FETCH_EVERY: Duration = Duration::from_secs(180);
        let Some(repo) = self.own_repo.clone() else { return };
        if self.update_checking {
            return;
        }
        let fetch = self.window_active && self.git_fetched.get(&repo).is_none_or(|at| at.elapsed() >= FETCH_EVERY);
        if fetch {
            self.git_fetched.insert(repo.clone(), std::time::Instant::now());
        }
        self.update_checking = true;
        cx.spawn(async move |this, cx| {
            let update = cx
                .background_executor()
                .spawn(async move {
                    if fetch {
                        let _ = git::fetch_quietly(&repo);
                    }
                    update_in(&repo)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.update_checking = false;
                if s.update != update {
                    s.update = update;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Build and install Chat from its repository, then quit and open the new
    /// build: at once when no turn is running, else when the last one ends.
    pub(super) fn install_and_restart(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.own_repo.clone() else { return };
        if self.installing {
            return;
        }
        // A build already waiting on turns: a second click stops waiting.
        if self.restart_pending {
            return self.restart(cx);
        }
        self.installing = true;
        self.install_percent = None;
        cx.notify();
        let percent = Arc::new(AtomicU8::new(NO_PROGRESS));
        let seen = percent.clone();
        cx.spawn({
            let percent = percent.clone();
            async move |this, cx| {
                // Show the build's progress while it runs.
                loop {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    let now = percent.load(Ordering::Relaxed);
                    if this.update(cx, |s, cx| {
                        if !s.installing {
                            return false;
                        }
                        let now = (now != NO_PROGRESS).then_some(now);
                        if s.install_percent != now {
                            s.install_percent = now;
                            cx.notify();
                        }
                        true
                    }).unwrap_or(false) == false {
                        break;
                    }
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let built = cx
                .background_executor()
                .spawn(async move {
                    // Bring in what the remote has, when that can't clash with local work,
                    // then build only if the checkout has moved past this build.
                    let _ = git::fetch_quietly(&repo);
                    if count(&repo, "HEAD..@{u}").unwrap_or(0) > 0 {
                        let _ = Command::new("git").arg("-C").arg(&repo).args(["pull", "--ff-only", "--quiet"]).stdin(Stdio::null()).output();
                    }
                    if !needs_build(&repo) {
                        return Ok(false);
                    }
                    let mut cmd = Command::new(repo.join("scripts/install-app.sh"));
                    cmd.current_dir(&repo).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
                    // Cargo draws its progress bar only on a terminal: ask for it anyway.
                    cmd.env("CARGO_TERM_PROGRESS_WHEN", "always").env("CARGO_TERM_PROGRESS_WIDTH", "80");
                    // cargo lives on the shell's PATH, not the bare one an app from the Dock starts with.
                    if let Some(path) = crate::agent::shell_path() {
                        cmd.env("PATH", path);
                    }
                    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
                    let out = child.stdout.take();
                    let log = std::thread::spawn(move || {
                        let mut text = String::new();
                        if let Some(mut out) = out {
                            let _ = std::io::Read::read_to_string(&mut out, &mut text);
                        }
                        text
                    });
                    // The bar redraws its line with \r: read in lines split on either.
                    let mut errors = String::new();
                    if let Some(mut err) = child.stderr.take() {
                        let (mut buf, mut line) = ([0u8; 4096], Vec::new());
                        while let Ok(n) = std::io::Read::read(&mut err, &mut buf) {
                            if n == 0 {
                                break;
                            }
                            for &b in &buf[..n] {
                                if b == b'\r' || b == b'\n' {
                                    let text = String::from_utf8_lossy(&line).into_owned();
                                    if let Some(p) = progress(&text) {
                                        seen.store(p, Ordering::Relaxed);
                                    } else if !text.trim().is_empty() {
                                        errors.push_str(&text);
                                        errors.push('\n');
                                    }
                                    line.clear();
                                } else {
                                    line.push(b);
                                }
                            }
                        }
                    }
                    let status = child.wait().map_err(|e| e.to_string())?;
                    let stdout = log.join().unwrap_or_default();
                    if status.success() { Ok(true) } else { Err(tail(&format!("{stdout}{errors}"), 6)) }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.installing = false;
                cx.notify();
                let built = match built {
                    Ok(built) => built,
                    Err(e) => {
                        s.show_toast("Couldn't install Chat", Some(e.into()), None, cx);
                        return;
                    }
                };
                if !built {
                    s.show_toast("Chat is up to date", Some("Nothing has changed since this build.".into()), None, cx);
                    s.check_for_update(cx);
                    return;
                }
                // Restarting would cut short the turns still running: wait for the last one.
                if s.any_thread_busy() {
                    s.restart_pending = true;
                    s.show_toast("Installed the new build", Some("Chat restarts once the last turn ends.".into()), None, cx);
                    return;
                }
                s.restart(cx);
            });
        })
        .detach();
    }

    fn any_thread_busy(&self) -> bool {
        self.projects.iter().flat_map(|p| &p.threads).any(|t| t.state.busy())
    }

    /// The restart a build left waiting on running turns, once none is left.
    pub(super) fn restart_when_idle(&mut self, cx: &mut Context<Self>) {
        if self.restart_pending && !self.any_thread_busy() {
            self.restart(cx);
        }
    }

    /// Quit and open the installed build.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.restart_pending = false;
        cx.notify();
        // Edits left for ⌘ S would be lost: keep this build running for them.
        if self.edits.keys().any(|p| self.needs_asking(p)) {
            self.show_toast(
                "Installed the new build",
                Some("Save or close your unsaved files, then quit and reopen Chat to use it.".into()),
                None,
                cx,
            );
            return;
        }
        self.save_all_edits(cx);
        // Open the new build once this one has gone.
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; $3 \"$2\"";
        let reopen = Command::new("sh")
            .args(["-c", script, "sh", &std::process::id().to_string()])
            .arg(installed_app())
            .arg(OPEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match reopen {
            Ok(waiting) => {
                // Quitting stops what the app started: not this.
                crate::reap::spare(waiting.id());
                cx.quit()
            }
            Err(e) => self.show_toast("Installed, but couldn't restart", Some(e.to_string().into()), None, cx),
        }
    }

    /// The rail's button for it, when a project is Chat's own repository.
    pub(super) fn install_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.own_repo.as_ref()?;
        let colors = palette(cx);
        let cap = super::chrome::Cap::Top;
        if self.installing {
            // The loader turns while the build runs.
            let tip = match self.install_percent {
                Some(p) => format!("{p}% Building and installing…"),
                None => "Building and installing…".to_string(),
            };
            let button = div().with_animation("install-spin", Animation::new(Duration::from_secs(1)).repeat(), move |d, t| {
                let glyph = gpui_component::Icon::new(IconName::LoaderCircle).rotate(percentage(t));
                let tip = tip.clone();
                d.child(
                    super::chrome::rail_button(colors, "install-restart", glyph, true, 0, None, cap)
                        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx)),
                )
            });
            return Some(button.into_any_element());
        }
        let Update { new, upstream } = self.update;
        let commits = |n: usize| format!("{n} commit{}", if n == 1 { "" } else { "s" });
        let (lit, count, tip) = if self.restart_pending {
            (true, 0, "Installed: restarts once the last turn ends. Click to restart now".to_string())
        } else {
            let mut tip = match new {
                0 => "Build, install and restart Chat".to_string(),
                n => format!("{} since this build: build, install and restart Chat", commits(n)),
            };
            if upstream > 0 {
                tip += &format!("\n{} on the remote to pull first", commits(upstream));
            }
            (new > 0, new + upstream, tip)
        };
        let button = super::chrome::rail_button(colors, "install-restart", IconName::ArrowDown, lit, count, None, cap)
            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
            .on_click(cx.listener(|s, _, _, cx| s.install_and_restart(cx)));
        Some(button.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::{progress, tail};

    #[test]
    fn reads_cargos_progress_bar() {
        assert_eq!(progress("    Building [=====>      ] 150/600: gpui, zed"), Some(25));
        assert_eq!(progress("   Compiling gpui v0.2.2"), None);
        assert_eq!(progress("    Building [==] 0/0"), None);
    }

    #[test]
    fn keeps_the_last_lines() {
        assert_eq!(tail("a\nb\nc\nd\n", 2), "c\nd");
        assert_eq!(tail("only", 6), "only");
    }
}
