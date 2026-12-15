//! The transcript's blocks: messages, thoughts, tool calls, subagents,
//! permissions and questions, and the links in them.
use super::ui::*;
use super::*;
use super::chat::COLUMN;
use crate::{
    agent::{Answer, Kind, QuestionKind, Status},
    icons::Glyph,
    model::{Ask, AskOutcome, Permission, Subagent, ToolCall},
};
use gpui_component::{Icon, IconName, scroll::ScrollableElement, input::Input, tooltip::Tooltip};

/// How much of a tool's output an opened tool call shows: the end, where results are.
const TOOL_OUTPUT_LINES: usize = 200;

/// The file a link points at, and the 1-based lines it names, if any:
/// `file://` URLs and paths, absolute or relative to `root`, ending in
/// `:12`, `:12:3`, `:12-20`, `#L12` or `#L12-L20`.
fn link_path(url: &str, root: Option<&Path>) -> Option<(PathBuf, Option<(usize, usize)>)> {
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let (raw, anchor) = match raw.split_once('#') {
        Some((p, a)) => (p, Some(a)),
        None => (raw, None),
    };
    let raw = raw.split('?').next().unwrap_or(raw);
    let mut raw = percent_decode(raw);
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        raw = format!("{home}/{rest}");
    }
    if raw.is_empty() || raw.contains("://") {
        return None;
    }
    let resolve = |p: &str| -> PathBuf {
        let p = Path::new(p);
        match root {
            Some(root) if p.is_relative() => root.join(p),
            _ => p.to_path_buf(),
        }
    };
    let mut lines = anchor.and_then(anchor_lines);
    // A trailing `:line`, `:line:col` or `:line-line`, unless it's the file's name.
    let mut candidate = raw.as_str();
    let mut suffix = Vec::new();
    for _ in 0..2 {
        if resolve(candidate).exists() {
            break;
        }
        match candidate.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => {
                suffix.insert(0, tail);
                candidate = head;
            }
            _ => break,
        }
    }
    if lines.is_none()
        && let Some(first) = suffix.first()
    {
        lines = line_range(first);
    }
    Some((resolve(candidate), lines))
}

/// `12` or `12-20` as a range of lines.
fn line_range(s: &str) -> Option<(usize, usize)> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let a: usize = a.parse().ok().filter(|&n| n > 0)?;
    let b = b.parse::<usize>().unwrap_or(a).max(a);
    Some((a, b))
}

/// GitHub's `L12` or `L12-L20` anchors.
fn anchor_lines(anchor: &str) -> Option<(usize, usize)> {
    let a = anchor.strip_prefix('L')?;
    line_range(&a.replace("-L", "-"))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// When something happened, as briefly as it can be told from now: the time of
/// day today, then "Yesterday", then the date.
fn clock(at_ms: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{Datelike, TimeZone};
    let Some(at) = chrono::Local.timestamp_millis_opt(at_ms).single() else { return String::new() };
    let time = at.format("%-I:%M %p");
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        time.to_string()
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        format!("{} · {time}", at.format("%b %-d"))
    } else {
        format!("{} · {time}", at.format("%b %-d, %Y"))
    }
}

/// How long something took: `42s`, `3m 05s`, `1h 12m`.
fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A quiet line of metadata under a message or turn.
fn meta(colors: Palette, text: String) -> Div {
    div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child(text)
}

/// Agent thought updates often arrive as short lines separated by blank lines.
/// Empty lines are spacing, not another selectable update.
fn thought_lines(text: &str) -> Vec<SharedString> {
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| SharedString::from(line.to_string()))
        .collect::<Vec<_>>();
    if lines.is_empty() { vec![SharedString::default()] } else { lines }
}

/// Thinking and tool calls: what the activity setting folds or hides. Edits
/// that carry a diff are results, so they stay.
fn is_activity(block: &Block) -> bool {
    match block {
        Block::Thought(_) => true,
        // A subagent is work handed off, not a step: it stays in view.
        Block::Tool(tool) => tool.diffs.is_empty() && tool.subagent.is_none(),
        _ => false,
    }
}

/// Each run of consecutive activity blocks, as `start..end`.
fn activity_runs(blocks: &[Block]) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    for (i, block) in blocks.iter().enumerate() {
        match (is_activity(block), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                runs.push(s..i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        runs.push(s..blocks.len());
    }
    runs
}

/// A choice's mark: a round one for pick-one, a square one for pick-any.
fn mark(colors: Palette, square: bool, on: bool) -> Div {
    div()
        .size(px(13.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(if square { px(3.) } else { px(7.) })
        .border_1()
        .border_color(rgb(if on { colors.blue } else { colors.quiet }))
        .when(on, |s| s.bg(rgb(colors.blue)))
        .when(on && square, |s| s.child(icon(IconName::Check).size(px(10.)).text_color(rgb(colors.primary_text))))
        .when(on && !square, |s| s.child(div().size(px(5.)).rounded(px(3.)).bg(rgb(colors.primary_text))))
}

/// "Question: answer", the question muted.
fn span_pair(colors: Palette, name: &str, answer: &str) -> Div {
    row()
        .items_start()
        .gap_1()
        .child(div().flex_shrink_0().text_color(rgb(colors.muted)).child(format!("{name}:")))
        .child(div().flex_1().min_w_0().child(answer.to_string()))
}

/// One line for a run of activity, in the order things first happened:
/// "Ran 5 commands, read 4 files", "Read md.rs, ran 8 commands, 1 failed".
fn activity_summary(blocks: &[Block]) -> String {
    #[derive(PartialEq)]
    enum Part {
        Thought,
        Tool(Kind),
    }
    let mut parts: Vec<(Part, usize)> = Vec::new();
    let mut read: Option<String> = None;
    let mut failed = 0;
    for block in blocks {
        let part = match block {
            Block::Thought(_) => Part::Thought,
            Block::Tool(tool) => {
                if tool.status == Status::Failed {
                    failed += 1;
                }
                match tool.kind {
                    Kind::Think => Part::Thought,
                    Kind::Read => {
                        read = tool.locations.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
                        Part::Tool(Kind::Read)
                    }
                    Kind::Search | Kind::Execute | Kind::Fetch => Part::Tool(tool.kind),
                    _ => Part::Tool(Kind::Other),
                }
            }
            _ => continue,
        };
        match parts.iter_mut().find(|(p, _)| *p == part) {
            Some((_, n)) => *n += 1,
            None => parts.push((part, 1)),
        }
    }
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut words: Vec<String> = parts
        .into_iter()
        .map(|(part, n)| match part {
            Part::Thought => "thought".to_string(),
            Part::Tool(Kind::Read) => match (n, &read) {
                (1, Some(name)) => format!("read {name}"),
                _ => format!("read {}", count(n, "file", "files")),
            },
            Part::Tool(Kind::Search) => format!("ran {}", count(n, "search", "searches")),
            Part::Tool(Kind::Execute) => format!("ran {}", count(n, "command", "commands")),
            Part::Tool(Kind::Fetch) => format!("fetched {}", count(n, "page", "pages")),
            Part::Tool(_) => format!("used {}", count(n, "tool", "tools")),
        })
        .collect();
    if failed > 0 {
        words.push(format!("{failed} failed"));
    }
    let mut line = words.join(", ");
    if let Some(first) = line.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    line
}

/// What a subagent was sent to do, as its call names it.
fn subagent_title(tool: &ToolCall) -> String {
    if tool.title.trim().is_empty() { "Subagent".to_string() } else { tool.title.clone() }
}

/// A subagent's state: a spinner while it works, a mark once it's done.
pub(super) fn subagent_mark(colors: Palette, status: Status) -> AnyElement {
    match status {
        Status::Running => spinner(colors).into_any_element(),
        Status::Failed => icon(IconName::CircleX).size(px(13.)).text_color(rgb(colors.red)).into_any_element(),
        Status::Done => icon(Glyph::Subagent).size(px(13.)).text_color(rgb(colors.blue)).into_any_element(),
        Status::Pending => icon(Glyph::Subagent).size(px(13.)).text_color(rgb(colors.quiet)).into_any_element(),
    }
}

/// The key a subagent's open tool calls and folds are kept under, apart from
/// any thread's: a thread's key is its small id, this one has the top bit set.
pub(super) fn subagent_scope(thread: usize, id: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (thread, id).hash(&mut hasher);
    (hasher.finish() as usize) | (1 << (usize::BITS - 1))
}

/// How big an image a tool returned is drawn when its call is opened.
const TOOL_IMAGE: (f32, f32) = (180., 120.);

/// A tool's output without the lines that are just an image, `![alt](<path>)`
/// or `![alt](path)` to a file here, and those images' paths in order.
fn output_images(output: &str) -> (String, Vec<std::path::PathBuf>) {
    let mut pictures = Vec::new();
    let mut rest = Vec::new();
    for line in output.lines() {
        match image_line(line.trim()) {
            Some(path) => pictures.push(path),
            None => rest.push(line),
        }
    }
    if pictures.is_empty() {
        return (output.to_string(), pictures);
    }
    // Drop the blank lines left around where the images were.
    let text = rest.join("\n");
    let mut text = text.trim().to_string();
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    (text, pictures)
}

fn image_line(line: &str) -> Option<std::path::PathBuf> {
    let rest = line.strip_prefix("![")?;
    let (_, target) = rest.split_once("](")?;
    let target = target.strip_suffix(')')?;
    let target = target.strip_prefix('<').and_then(|t| t.strip_suffix('>')).unwrap_or(target);
    let target = target.strip_prefix("file://").unwrap_or(target);
    let path = std::path::PathBuf::from(target);
    (path.is_absolute() && path.is_file()).then_some(path)
}

impl Workspace {
    /// What you sent, rendered as Markdown with mentions as chips, as it looked when typed.
    #[allow(clippy::too_many_arguments)]
    fn user_block(&self, colors: Palette, thread: usize, block: usize, message: &crate::model::Message, editable: bool, now: chrono::DateTime<chrono::Local>, on_link: &md::OnLink, cx: &mut Context<Self>) -> Div {
        let bubble = div()
            .px_3()
            .py(px(9.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.panel))
            .child(md::render(
                SharedString::from(format!("user-{thread}-{block}")),
                &message.text,
                md::Breaks::Hard,
                colors,
                mono(),
                px(crate::theme::mono_size()),
                Some((self.selection.clone(), block)),
                Some(on_link.clone()),
            ));
        col()
            .mt_2()
            .gap_1()
            .when_some(self.sender_row(colors, thread, block, &message.from, cx), |s, from| s.child(from))
            .child(bubble)
            .child(
                row()
                    .gap(px(8.))
                    .items_center()
                    .when_some(message.at, |s, at| s.child(meta(colors, clock(at, now)).px_1()))
                    .when(editable, |s| {
                        s.child(
                            div()
                                .id(SharedString::from(format!("edit-prompt-{thread}-{block}")))
                                .debug_selector(|| "edit-prompt".into())
                                .px(px(5.))
                                .rounded(px(4.))
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.quiet))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .tooltip(|window, cx| Tooltip::new("Take this back, edit it and send it again").build(window, cx))
                                .on_click(cx.listener(|s, _, window, cx| s.edit_last_prompt(window, cx)))
                                .child("Edit"),
                        )
                    }),
            )
    }

    /// Who sent a message the person didn't: another thread, with a way back
    /// to it, or Chat itself (a hand-off's results).
    fn sender_row(&self, colors: Palette, thread: usize, block: usize, from: &crate::model::Sender, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        use crate::model::Sender;
        let line = row()
            .id(SharedString::from(format!("from-{thread}-{block}")))
            .debug_selector(|| "from-thread".into())
            .px_1()
            .gap(px(6.))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.quiet));
        match from {
            Sender::Person => None,
            Sender::Chat => Some(line.child("From Chat: your hand-offs' results")),
            Sender::Thread { id, title } => {
                let row_id = *id;
                Some(
                    line.child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("From thread \u{201c}{title}\u{201d}")))
                        .child(
                            div()
                                .id(SharedString::from(format!("open-sender-{thread}-{block}")))
                                .debug_selector(|| "open-sender".into())
                                .flex_shrink_0()
                                .px(px(5.))
                                .rounded(px(4.))
                                .text_color(rgb(colors.muted))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .on_click(cx.listener(move |s, _, _, cx| s.open_thread_row(row_id, cx)))
                                .child("Open thread"),
                        ),
                )
            }
        }
    }

    pub(super) fn queued_block(&self, colors: Palette, n: usize, text: &SharedString) -> Div {
        col()
            .mt_2()
            .px_3()
            .py(px(9.))
            .gap_1()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.panel))
            .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("Queued"))
            .child(md::render(SharedString::from(format!("queued-{n}")), text, md::Breaks::Hard, colors, mono(), px(crate::theme::mono_size()), None, None))
    }

    /// Thought progress stays one row tall. Each short vertical marker stands
    /// for one update; hovering a marker makes its update the persistent one.
    fn thought_block(&self, colors: Palette, thread: usize, block: usize, text: &str, cx: &mut Context<Self>) -> Div {
        let lines = thought_lines(text);
        let key = (thread, block);
        let selected = self
            .thought_selection
            .get(&key)
            .copied()
            .unwrap_or(lines.len() - 1)
            .min(lines.len() - 1);
        let mut markers = row().h(px(16.)).gap(px(2.)).flex_shrink_0();
        for i in 0..lines.len() {
            markers = markers.child(
                row()
                    .id(SharedString::from(format!("thought-{thread}-{block}-{i}")))
                    .w(px(5.))
                    .h_full()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .w(px(2.))
                            .h_full()
                            .rounded_full()
                            .bg(rgb(if i == selected { colors.muted } else { colors.border })),
                    )
                    .on_mouse_move(cx.listener(move |s, _, _, cx| {
                        if s.thought_selection.get(&key).copied() != Some(i) {
                            s.thought_selection.insert(key, i);
                            cx.notify();
                        }
                    })),
            );
        }
        let open = self.open_thoughts.contains(&key);
        let group = SharedString::from(format!("thought-row-{thread}-{block}"));
        let line = row()
            .id(SharedString::from(format!("thought-line-{thread}-{block}")))
            .group(group.clone())
            .h(px(25.))
            .gap(px(8.))
            .items_center()
            .cursor_pointer()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(markers)
            .child(if open {
                one_line("Thought", 19.).flex_1().min_w_0()
            } else {
                one_line(lines[selected].clone(), 19.).flex_1().min_w_0()
            })
            // The chevron shows on hover, and stays while the thought is open.
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(rgb(colors.quiet))),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                if !s.open_thoughts.remove(&key) {
                    s.open_thoughts.insert(key);
                }
                cx.notify();
            }));
        if !open {
            return div().child(line);
        }
        // Opened: every line of the thought, wrapped, hung off a thread that
        // drops from the markers and curls into the last line.
        let size = crate::theme::scaled_ui(12.5);
        let thread = rgb(colors.border);
        let count = lines.len();
        let mut body = col()
            .mt(px(-4.))
            .mb_2()
            .ml(px(2.))
            .text_size(px(size))
            .line_height(relative(1.5))
            .text_color(rgb(colors.muted));
        for (i, text) in lines.into_iter().enumerate() {
            let top = if i == 0 { 4. } else { 0. };
            let last = i + 1 == count;
            let rule = div().absolute().left_0().top_0().w(px(12.)).border_l_1().border_color(thread);
            body = body.child(
                div()
                    .relative()
                    .pl(px(18.))
                    .pt(px(top))
                    .when(!last, |s| s.pb(px(4.)))
                    .child(if last {
                        // The curl lands level with the middle of the line's first row.
                        rule.h(px(top + size * 0.75)).border_b_1().rounded_bl(px(10.))
                    } else {
                        rule.bottom_0()
                    })
                    .child(text),
            );
        }
        col().child(line).child(body)
    }

    /// A file path as a mono name and a quiet folder, relative to the project:
    /// as wide as it needs, up to `max`, past which it ends in an ellipsis.
    fn path_label(&self, window: &Window, colors: Palette, path: &Path, max: Pixels) -> Div {
        let relative = self.current_project().relative(path).to_string_lossy().into_owned();
        let (name, dir) = split_path(&relative);
        let shown = if dir.is_empty() { name.to_string() } else { format!("{name}  {dir}") };
        let width = (text_width_in(window, &shown, crate::theme::mono_size(), mono()) + px(2.)).min(max);
        let dir = (!dir.is_empty()).then(|| (SharedString::from(dir.to_string()), Hsla::from(rgb(colors.quiet))));
        line_with_detail(name.to_string(), dir, 18.).w(width).flex_shrink_0().mono_font().text_size(px(crate::theme::mono_size()))
    }

    /// One line per tool call: what ran, on what, and how it went. A call that
    /// edited files gets a line per file instead, each opening its diff.
    fn tool_block(&self, window: &Window, colors: Palette, thread: usize, index: usize, tool: &ToolCall, cx: &mut Context<Self>) -> Div {
        let (glyph, verb): (Icon, _) = match tool.kind {
            Kind::Think => (Glyph::Brain.into(), "Thought"),
            Kind::Read => (Glyph::FileText.into(), "Read"),
            Kind::Search => (IconName::Search.into(), "Searched"),
            Kind::Execute => (Glyph::Terminal.into(), "Ran"),
            Kind::Edit => (Glyph::Pencil.into(), "Edited"),
            Kind::Delete => (IconName::Delete.into(), "Deleted"),
            Kind::Move => (Glyph::FileText.into(), "Moved"),
            Kind::Fetch => (IconName::Globe.into(), "Fetched"),
            Kind::Other => (Glyph::Plug.into(), "Used"),
        };
        let mark = |glyph: Icon| match tool.status {
            Status::Running => spinner(colors).into_any_element(),
            Status::Failed => icon(IconName::CircleX).size(px(13.)).text_color(rgb(colors.red)).into_any_element(),
            Status::Pending => icon(glyph).size(px(13.)).text_color(rgb(colors.quiet)).into_any_element(),
            Status::Done => icon(glyph)
                .size(px(13.))
                .text_color(rgb(if tool.kind == Kind::Edit { colors.amber } else { colors.quiet }))
                .into_any_element(),
        };
        if let Some(sub) = &tool.subagent {
            return self.subagent_line(colors, index, tool, sub, cx);
        }
        if !tool.diffs.is_empty() {
            let mut lines = col();
            for (i, diff) in tool.diffs.iter().enumerate() {
                let (adds, dels) = crate::model::count(diff.old.as_deref().unwrap_or(""), &diff.new);
                let path = diff.path.clone();
                lines = lines.child(
                    row()
                        .id(("edit", index * 1000 + i))
                        .h(px(28.))
                        .mx(px(-8.))
                        .px_2()
                        .gap(px(7.))
                        .rounded(px(5.))
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child(mark(Glyph::Pencil.into()))
                        .child(div().text_color(rgb(colors.muted)).child(match (tool.status, diff.old.is_some()) {
                            (Status::Pending, _) => "Wants to edit",
                            (Status::Failed, _) => "Didn't edit",
                            (_, false) => "Created",
                            _ => "Edited",
                        }))
                        .child(self.path_label(window, colors, &diff.path, px(COLUMN - 240.)))
                        .child(stat(colors, adds as u32, dels as u32))
                        .on_mouse_down(MouseButton::Right, {
                            let path = path.clone();
                            cx.listener(move |s, e: &MouseDownEvent, window, cx| s.diff_menu(path.clone(), e.position, window, cx))
                        })
                        .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Diff(path.clone()), cx))),
                );
            }
            return lines;
        }
        // Command output and the like: its last line says how the call went.
        // Images it returned are drawn, not shown as their markdown.
        let (output, pictures) = output_images(&tool.output);
        let output = output.trim_end();
        let detail = match output.lines().last().map(str::trim).filter(|l| !l.is_empty()) {
            Some(last) => last.to_string(),
            None if pictures.len() == 1 => "1 image".to_string(),
            None if !pictures.is_empty() => format!("{} images", pictures.len()),
            None => String::new(),
        };
        let key = (thread, index);
        let open = self.open_tools.contains(&key);
        // Thoughts are prose; everything else names a command, file or query.
        let prose = tool.kind == Kind::Think;
        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(26.))
            .mx(px(-8.))
            .px_2()
            .gap(px(7.))
            .rounded(px(5.))
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .when(open, |s| s.bg(rgb(colors.hover)))
            .child(mark(glyph))
            .child(div().flex_shrink_0().child(verb))
            .child(
                line_with_detail(
                    tool.title.clone(),
                    (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .text_color(rgb(colors.text))
                .when(!prose, |s| s.mono_font().text_size(px(crate::theme::mono_size()))),
            )
            // The chevron shows on hover, and stays while the call is open.
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(rgb(colors.quiet))),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                if !s.open_tools.remove(&key) {
                    s.open_tools.insert(key);
                }
                cx.notify();
            }));
        if !open {
            return div().child(line);
        }
        // Opened: the whole command, wrapped, and what it printed.
        let mut lines = output.lines().map(super::syntax::expand_tabs).collect::<Vec<_>>();
        let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
        lines.drain(..hidden);
        col().child(line).child(
            col()
                .mt_1()
                .mb_2()
                .ml(px(20.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .overflow_hidden()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .line_height(relative(1.5))
                        .when(!prose, |s| s.mono_font().text_size(px(crate::theme::mono_size())))
                        .child(tool.title.clone()),
                )
                .when(!lines.is_empty(), |s| {
                    s.child(
                        div()
                            .id(("tool-output", index))
                            .max_h(px(260.))
                            .overflow_scroll()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .mono_font()
                            .text_size(px(crate::theme::mono_size()))
                            .line_height(relative(1.5))
                            .text_color(rgb(colors.muted))
                            .when(hidden > 0, |s| {
                                s.child(div().text_color(rgb(colors.quiet)).child(format!("… {hidden} earlier lines")))
                            })
                            .children(lines.into_iter().map(|l| div().whitespace_nowrap().min_h(px(4.)).child(l))),
                    )
                })
                .when(!pictures.is_empty(), |s| {
                    s.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .children(pictures.into_iter().enumerate().map(|(n, path)| {
                                let open = path.clone();
                                div()
                                    .id(("tool-image", index * 100 + n))
                                    .w(px(TOOL_IMAGE.0))
                                    .h(px(TOOL_IMAGE.1))
                                    .rounded(px(5.))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(rgb(colors.border))
                                    .bg(rgb(colors.background))
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(colors.quiet)))
                                    .tooltip({
                                        let tip = super::tilde(&path);
                                        move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                    })
                                    .child(img(path).size_full().object_fit(ObjectFit::Contain))
                                    .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(open.clone()), cx)))
                            })),
                    )
                }),
        )
    }

    /// A subagent in the transcript: its task and how far it got, opening its
    /// own transcript in a tab.
    fn subagent_line(&self, colors: Palette, index: usize, tool: &ToolCall, sub: &Subagent, cx: &mut Context<Self>) -> Div {
        let steps = crate::model::tools(&sub.blocks).len();
        let detail = match steps {
            0 => String::new(),
            1 => "1 step".to_string(),
            n => format!("{n} steps"),
        };
        let id = tool.id.clone();
        let group = SharedString::from(format!("subagent-{index}"));
        div().child(
            row()
                .id(("subagent", index))
                .group(group.clone())
                .h(px(26.))
                .mx(px(-8.))
                .px_2()
                .gap(px(7.))
                .rounded(px(5.))
                .text_size(px(crate::theme::scaled_ui(12.5)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .child(subagent_mark(colors, if tool.working() { Status::Running } else { tool.status }))
                .child(div().flex_shrink_0().child(sub.kind.clone().unwrap_or_else(|| "Subagent".into())))
                .child(
                    line_with_detail(
                        subagent_title(tool),
                        (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                        18.,
                    )
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(colors.text)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .opacity(0.)
                        .group_hover(group, |s| s.opacity(1.))
                        .child(icon(IconName::ExternalLink).size(px(12.)).text_color(rgb(colors.quiet))),
                )
                .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Subagent(id.clone()), cx))),
        )
    }

    /// A subagent's own transcript, in its tab: what it was asked, then what it
    /// said and did.
    pub(super) fn subagent_view(&self, id: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let found = self.current_thread().and_then(|t| crate::model::find_subagent(&t.blocks, id).map(|tool| (t, tool)));
        let Some((thread, tool)) = found else {
            return empty(colors, Glyph::Subagent, "Subagent not found", "It belongs to another thread, or that thread is gone.").into_any_element();
        };
        let Some(sub) = tool.subagent.as_ref() else { unreachable!() };
        let scope = subagent_scope(thread.id, id);
        let running = tool.working();
        let available = self.subagent_scroll.bounds().size.width;
        let on_link = self.link_opener(cx);
        let mut list = col().px_5().pt_4().pb_5().gap(px(6.)).map(|s| {
            if available > px(0.) { s.w(available.min(px(COLUMN))) } else { s.w_full().max_w(px(COLUMN)) }
        });
        let status = match tool.status {
            _ if running => "Working",
            Status::Failed => "Failed",
            _ => "Done",
        };
        list = list.child(
            row()
                .gap_2()
                .pb_1()
                .child(subagent_mark(colors, if running { Status::Running } else { tool.status }))
                .child(div().flex_1().min_w_0().text_size(px(crate::theme::scaled_ui(15.))).font_weight(FontWeight::MEDIUM).child(subagent_title(tool)))
                .child(meta(colors, match &sub.kind {
                    Some(kind) => format!("{kind} · {status}"),
                    None => status.to_string(),
                })),
        );
        if let Some(prompt) = sub.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
            list = list.child(
                div()
                    .mb_2()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .bg(rgb(colors.panel))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .text_color(rgb(colors.muted))
                    .child(md::render(
                        SharedString::from(format!("subagent-prompt-{scope}")),
                        prompt.trim(),
                        md::Breaks::Hard,
                        colors,
                        mono(),
                        px(crate::theme::mono_size()),
                        None,
                        Some(on_link.clone()),
                    )),
            );
        }
        list = list.children(self.block_rows(window, colors, scope, &sub.blocks, running, false, cx));
        if running {
            list = list.child(
                row()
                    .h(px(28.))
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .text_color(rgb(colors.muted))
                    .child(spinner(colors))
                    .child("Working…"),
            );
        } else if sub.blocks.is_empty() {
            list = list.child(meta(colors, "It left nothing to show.".to_string()));
        }
        // What it handed back to the agent that started it.
        let result = tool.output.trim();
        if !running && !result.is_empty() {
            list = list
                .child(row().pt_3().child(meta(colors, "Returned".to_string())))
                .child(div().py(px(5.)).child(md::render(
                    SharedString::from(format!("subagent-result-{scope}")),
                    result,
                    md::Breaks::Hard,
                    colors,
                    mono(),
                    px(crate::theme::mono_size()),
                    None,
                    Some(on_link),
                )));
        }
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id(SharedString::from(format!("subagent-{scope}")))
                    .size_full()
                    .overflow_y_scroll().map(own_axis)
                    .track_scroll(&self.subagent_scroll)
                    .child(list.mx_auto()),
            )
            .vertical_scrollbar(&self.subagent_scroll)
            .into_any_element()
    }

    /// An agent that isn't signed in: what is wrong, and the command that fixes
    /// it in a code block, so it can be copied.
    fn sign_in_block(&self, colors: Palette, thread: usize, index: usize, agent: &str, command: Option<&str>) -> Div {
        let steps = match command {
            Some(_) => "Run this in a terminal (⌃ `), finish signing in in your browser, then send your message again.",
            None => "Sign in with its own command-line tool, then send your message again.",
        };
        row()
            .items_start()
            .py(px(4.))
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(row().h(px(19.)).child(icon(IconName::Info).size(px(13.)).text_color(rgb(colors.quiet))))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(div().line_height(relative(1.5)).child(format!("{agent} isn't signed in. {steps}")))
                    .children(command.map(|command| {
                        md::render(
                            SharedString::from(format!("sign-in-{thread}-{index}")),
                            &format!("```sh\n{command}\n```"),
                            md::Breaks::Hard,
                            colors,
                            mono(),
                            px(crate::theme::mono_size()),
                            Some((self.selection.clone(), index)),
                            None,
                        )
                    })),
            )
    }

    /// A run of thinking and tool calls folded into one line; clicking it
    /// shows them in place.
    fn summary_line(&self, colors: Palette, thread: usize, start: usize, line: String, cx: &mut Context<Self>) -> Div {
        let key = (thread, start);
        let open = self.open_summaries.contains(&key);
        div().child(
            row()
                .id(SharedString::from(format!("summary-{thread}-{start}")))
                .h(px(26.))
                .gap(px(4.))
                .text_size(px(crate::theme::scaled_ui(13.)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(colors.text)))
                .child(div().whitespace_nowrap().child(line))
                .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).flex_shrink_0())
                .on_click(cx.listener(move |s, _, _, cx| {
                    if !s.open_summaries.remove(&key) {
                        s.open_summaries.insert(key);
                    }
                    cx.notify();
                })),
        )
    }

    /// The agent asking before it acts: the question and one button per answer.
    fn permission_block(&self, colors: Palette, scope: usize, permission: &Permission, cx: &mut Context<Self>) -> Div {
        let id = permission.id;
        let mut actions = row().gap_2();
        for (i, Answer { id: answer, name, allow }) in permission.answers.iter().enumerate() {
            let (answer, name, allow) = (answer.clone(), name.clone(), *allow);
            actions = actions.child(
                row()
                    .id(SharedString::from(format!("answer-{id}-{i}")))
                    .when(allow && i == 0, |s| s.debug_selector(move || format!("permission-allow-{scope}")))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(5.))
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .cursor_pointer()
                    .map(|s| {
                        // The first way to say yes is the one to reach for.
                        if allow && i == 0 {
                            s.bg(rgb(colors.blue))
                                .text_color(rgb(colors.primary_text))
                                .font_weight(FontWeight::MEDIUM)
                                .hover(|s| s.opacity(0.9))
                        } else {
                            s.border_1().border_color(rgb(colors.border)).hover(|s| s.bg(rgb(colors.hover)))
                        }
                    })
                    .child(name.clone())
                    .on_click(cx.listener(move |s, _, _, cx| s.answer(scope, id, Some((answer.clone(), name.clone())), cx))),
            );
        }
        let waiting = permission.chosen.is_none();
        card(colors)
            .my_1()
            .when(waiting, |s| s.border_color(rgb(colors.blue)))
            .child(
                row()
                    .min_h(px(40.))
                    .pl_3()
                    .pr_2()
                    .py(px(6.))
                    .gap_2()
                    .child(icon(Glyph::ShieldCheck).text_color(rgb(if waiting { colors.blue } else { colors.quiet })))
                    .child(div().flex_1().min_w_0().truncate().when(!waiting, |s| s.text_color(rgb(colors.muted))).child(permission.title.clone()))
                    .map(|s| match &permission.chosen {
                        None => s.child(actions),
                        Some(chosen) => s.child(label(colors, chosen.clone()).pr_1()),
                    }),
            )
    }

    /// The agent's questions: one-of and many-of choices, yes or no, and
    /// typed answers, sent together. Once settled, the answers given.
    fn ask_block(&self, window: &Window, colors: Palette, thread: usize, ask: &Ask, cx: &mut Context<Self>) -> Div {
        let id = ask.id;
        // Only the first waiting card takes keys; the cursor shows while it has them.
        let keyed = self.waiting_ask().is_some_and(|(t, a)| t == thread && a.id == id);
        let cursor = self
            .ask_position()
            .filter(|_| keyed && self.ask_focus.is_focused(window))
            .map(|(_, _, q, c)| (q, c));
        let small = px(crate::theme::scaled_ui(12.5));
        let header = row()
            .items_start()
            .gap_2()
            .child(row().h(px(20.)).child(icon(Glyph::Message).text_color(rgb(if ask.outcome.is_none() { colors.blue } else { colors.quiet }))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.5))
                    .when(ask.outcome.is_some(), |s| s.text_color(rgb(colors.muted)))
                    .child(ask.message.clone()),
            );
        let mut body = col().px_3().py(px(8.)).gap(px(10.)).child(header);
        match &ask.outcome {
            Some(AskOutcome::Answered(answers)) if !answers.is_empty() => {
                let mut list = col().pl(px(22.)).gap(px(2.)).text_size(small);
                for (name, answer) in answers {
                    list = list.child(
                        div()
                            .line_height(relative(1.5))
                            .child(span_pair(colors, name, answer)),
                    );
                }
                return card(colors).my_1().child(body.child(list));
            }
            Some(outcome) => {
                let said = match outcome {
                    AskOutcome::Answered(_) => "Sent with no answers",
                    AskOutcome::Skipped => "Skipped",
                    AskOutcome::Dismissed => "Dismissed",
                };
                return card(colors).my_1().child(body.child(label(colors, said).pl(px(22.))));
            }
            None => {}
        }
        let several = ask.questions.len() > 1;
        for (qi, q) in ask.questions.iter().enumerate() {
            let field = q.field.clone();
            let picked = ask.picks.get(&q.field).cloned().unwrap_or_default();
            let mut section = col().pl(px(22.)).gap(px(4.));
            let mut heading = row().gap_1().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted));
            if let Some(title) = &q.title {
                heading = heading.child(div().font_weight(FontWeight::MEDIUM).child(title.clone()));
            }
            if q.required {
                heading = heading.child(div().text_color(rgb(colors.quiet)).child("required"));
            }
            section = section.child(heading);
            let choice_kind = matches!(q.kind, QuestionKind::Single(_) | QuestionKind::Multi(_) | QuestionKind::Yes);
            if let Some(prompt) = &q.prompt
                && choice_kind
                && (several || q.title.is_none())
            {
                section = section.child(div().line_height(relative(1.5)).child(prompt.clone()));
            }
            match &q.kind {
                QuestionKind::Single(choices) | QuestionKind::Multi(choices) => {
                    let multi = matches!(q.kind, QuestionKind::Multi(_));
                    for (n, choice) in choices.iter().enumerate() {
                        let on = picked.contains(&choice.value);
                        let here = cursor == Some((qi, n));
                        let (field, value) = (field.clone(), choice.value.clone());
                        section = section.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{n}", q.field)))
                                .items_start()
                                .gap_2()
                                .px_2()
                                .py(px(5.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(row().h(px(19.)).child(mark(colors, multi, on)))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .line_height(relative(1.5))
                                        .child(choice.label.clone())
                                        .when_some(choice.description.clone(), |s, d| {
                                            s.child(div().text_size(small).text_color(rgb(colors.muted)).child(d))
                                        }),
                                )
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(thread, id, field.clone(), value.clone(), cx)
                                })),
                        );
                    }
                }
                QuestionKind::Yes => {
                    let mut buttons = row().gap_2();
                    for (n, (value, name)) in [("true", "Yes"), ("false", "No")].into_iter().enumerate() {
                        let on = picked.iter().any(|p| p == value);
                        let here = cursor == Some((qi, n));
                        let field = field.clone();
                        buttons = buttons.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{value}", q.field)))
                                .h(px(26.))
                                .px(px(10.))
                                .gap_1()
                                .rounded(px(5.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .text_size(small)
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(mark(colors, false, on))
                                .child(name)
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(thread, id, field.clone(), value.into(), cx)
                                })),
                        );
                    }
                    section = section.child(buttons);
                }
                QuestionKind::Text | QuestionKind::Number { .. } => {
                    if let Some(input) = self.ask_inputs.get(&(thread, id, q.field.clone())) {
                        section = section.child(
                            div()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .child(Input::new(input).appearance(false).p_0()),
                        );
                    }
                }
            }
            body = body.child(section);
        }
        if let Some(error) = self.ask_errors.get(&(thread, id)) {
            body = body.child(div().pl(px(22.)).text_size(small).text_color(rgb(colors.red)).child(error.clone()));
        }
        let button = |name: &'static str, primary: bool| {
            row()
                .id(SharedString::from(format!("ask-{thread}-{id}-{name}")))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(small)
                .cursor_pointer()
                .map(|s| {
                    if primary {
                        s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).font_weight(FontWeight::MEDIUM).hover(|s| s.opacity(0.9))
                    } else {
                        s.border_1().border_color(rgb(colors.border)).hover(|s| s.bg(rgb(colors.hover)))
                    }
                })
                .child(name)
        };
        body = body.child(
            row()
                .pl(px(22.))
                .gap_2()
                .child(button("Submit", true).on_click(cx.listener(move |s, _, _, cx| s.reply(thread, id, false, cx))))
                .child(button("Skip", false).on_click(cx.listener(move |s, _, _, cx| s.reply(thread, id, true, cx))))
                .when(keyed, |s| {
                    s.child(div().flex_1()).child(label(colors, "↑↓ choose · Space pick · Tab next · ⌘↩ send · Esc skip").text_color(rgb(colors.quiet)))
                }),
        );
        card(colors)
            .my_1()
            .border_color(rgb(colors.blue))
            .when(keyed, |s| s.key_context("Ask").track_focus(&self.ask_focus))
            .child(body)
    }

    /// Clicking a link in the transcript: web links go to the browser, paths to
    /// the project's files (agents link them as `src/x.rs`, `src/x.rs:12` or
    /// `file:///…`, or just write them), opened in a tab beside the chat.
    /// ⌘-click shows the path in Finder instead.
    pub(super) fn link_opener(&self, cx: &mut Context<Self>) -> md::OnLink {
        let root = self.current_project().path.clone();
        let this = cx.entity().downgrade();
        std::rc::Rc::new(move |url: &str, window: &mut Window, cx: &mut App| {
            if md::is_web(url) {
                return cx.open_url(url);
            }
            match link_path(url, root.as_deref()) {
                Some((path, _)) if window.modifiers().platform && path.exists() => cx.reveal_path(&path),
                Some((path, lines)) if path.is_file() => {
                    this.update(cx, |s, cx| s.open_at(path, lines, cx)).ok();
                }
                Some((path, _)) if path.exists() => cx.reveal_path(&path),
                // Some other app's scheme, such as `vscode://` or `zed://`.
                _ if url.contains("://") => cx.open_url(url),
                _ => {}
            }
        })
    }

    /// A transcript's blocks, one row each, with runs of activity folded as
    /// the settings say. `scope` keys what's open or picked in them: a thread's
    /// id, or a subagent's. `live` keeps the last run open while work goes on;
    /// `selectable` ties the text into the transcript's selection.
    pub(super) fn block_rows(&self, window: &Window, colors: Palette, scope: usize, blocks: &[Block], live: bool, selectable: bool, cx: &mut Context<Self>) -> Vec<Div> {
        let on_link = self.link_opener(cx);
        let now = chrono::Local::now();
        self.row_plan(scope, blocks, live)
            .into_iter()
            .map(|row| self.render_row(window, colors, scope, blocks, row, selectable, now, &on_link, cx))
            .collect()
    }

    /// The rows `blocks` show as, without drawing any: cheap enough to work
    /// out on every frame, so a long thread draws only the rows in view.
    pub(super) fn row_plan(&self, scope: usize, blocks: &[Block], live: bool) -> Vec<Row> {
        row_plan(blocks, live, self.settings.activity, |start| self.open_summaries.contains(&(scope, start)))
    }

    /// One row of a transcript, as `row_plan` laid it out.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_row(
        &self,
        window: &Window,
        colors: Palette,
        scope: usize,
        blocks: &[Block],
        at: Row,
        selectable: bool,
        now: chrono::DateTime<chrono::Local>,
        on_link: &md::OnLink,
        cx: &mut Context<Self>,
    ) -> Div {
        let i = match at {
            Row::Summary(start, end) => return self.summary_line(colors, scope, start, activity_summary(&blocks[start..end]), cx),
            Row::Block(i) => i,
        };
        match &blocks[i] {
            Block::User(message) => {
                // Only the person's latest message, and only while the thread is quiet, can be taken back.
                let editable = self.current_thread().is_some_and(|t| t.id == scope && !t.is_active() && t.queued.is_empty())
                    && blocks.iter().rposition(|b| matches!(b, Block::User(m) if matches!(m.from, crate::model::Sender::Person))) == Some(i);
                self.user_block(colors, scope, i, message, editable, now, on_link, cx)
            }
            Block::TurnEnded { at, worked_ms } => {
                row().h(px(22.)).child(meta(colors, format!("Worked for {} · {}", duration(*worked_ms), clock(*at, now))))
            }
            Block::Text(text) => div().py(px(5.)).child(md::render(
                SharedString::from(format!("md-{}-{i}", scope)),
                text.trim(),
                md::Breaks::Hard,
                colors,
                mono(),
                px(crate::theme::mono_size()),
                selectable.then(|| (self.selection.clone(), i)),
                Some(on_link.clone()),
            )),
            Block::Thought(text) => self.thought_block(colors, scope, i, text, cx),
            Block::Tool(tool) => self.tool_block(window, colors, scope, i, tool, cx),
            Block::Permission(permission) => self.permission_block(colors, scope, permission, cx),
            Block::Ask(ask) => self.ask_block(window, colors, scope, ask, cx),
            Block::Notice(text) => row()
                .items_start()
                .py(px(4.))
                .gap_2()
                .text_size(px(crate::theme::scaled_ui(12.5)))
                .text_color(rgb(colors.muted))
                .child(row().h(px(19.)).child(icon(IconName::Info).size(px(13.)).text_color(rgb(colors.quiet))))
                .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(text.clone())),
            Block::SignIn { agent, command } => self.sign_in_block(colors, scope, i, agent, command.as_deref()),
            Block::Handoff { from, to, at, .. } => row()
                .py(px(6.))
                .gap_2()
                .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
                .child(meta(colors, format!("Handed off from {from} to {to} · {}", clock(*at, now))))
                .child(div().flex_1().h(px(1.)).bg(rgb(colors.border))),
        }
    }
}

/// One row of a transcript: a block, or the line a folded run of activity
/// (`start..end`) shows as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Block(usize),
    Summary(usize, usize),
}

impl Row {
    /// The first block the row shows.
    pub(super) fn block(self) -> usize {
        match self {
            Row::Block(i) | Row::Summary(i, _) => i,
        }
    }
}

/// The rows `blocks` show as: runs of thinking and tool calls fold away once
/// something follows them (the run the agent is still in stays live, when
/// `live`), into a summary line, followed by the run when `open` says the line
/// at its start was opened. Hidden, they're left out.
fn row_plan(blocks: &[Block], live: bool, mode: ActivityMode, open: impl Fn(usize) -> bool) -> Vec<Row> {
    let mut folds: HashMap<usize, usize> = HashMap::new();
    if mode != ActivityMode::Visible {
        for run in activity_runs(blocks) {
            if run.end < blocks.len() || !live || mode == ActivityMode::Hidden {
                folds.insert(run.start, run.end);
            }
        }
    }
    let mut rows = Vec::with_capacity(blocks.len());
    let mut i = 0;
    while i < blocks.len() {
        if let Some(&end) = folds.get(&i) {
            if mode == ActivityMode::Hidden {
                i = end;
                continue;
            }
            rows.push(Row::Summary(i, end));
            if !open(i) {
                i = end;
                continue;
            }
        }
        rows.push(Row::Block(i));
        i += 1;
    }
    rows
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_output_images_are_drawn_not_listed() {
        let dir = std::env::temp_dir().join(format!("chat-tool-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a b")).unwrap();
        let (one, two) = (dir.join("a b/one.jpg"), dir.join("two.png"));
        std::fs::write(&one, b"x").unwrap();
        std::fs::write(&two, b"x").unwrap();
        let output = format!(
            "Read /tmp/b.jpg\n\n\n![image](<{}>)\n\n![shot]({})\n![gone](/nowhere/x.png)",
            one.display(),
            two.display()
        );
        let (text, pictures) = super::output_images(&output);
        assert_eq!(pictures, [one, two]);
        assert_eq!(text, "Read /tmp/b.jpg\n\n![gone](/nowhere/x.png)", "one that isn't there stays as text");
        assert_eq!(super::output_images("plain").0, "plain");
        let _ = std::fs::remove_dir_all(dir);
    }

    use super::{activity_runs, activity_summary, thought_lines};
    use crate::{agent::{Kind, Status}, model::{Block, ToolCall}};

    fn tool(kind: Kind, status: Status, file: Option<&str>) -> Block {
        Block::Tool(ToolCall {
            id: String::new(),
            title: "t".into(),
            kind,
            status,
            diffs: vec![],
            output: String::new(),
            locations: file.map(|f| vec![f.into()]).unwrap_or_default(),
            subagent: None,
        })
    }

    #[test]
    fn rows_fold_runs_of_activity() {
        use super::{Row, row_plan};
        use crate::settings::ActivityMode;
        let blocks = vec![
            Block::Text("Looking".into()),
            Block::Thought("Planning".into()),
            tool(Kind::Read, Status::Done, None),
            Block::Text("Found it".into()),
            tool(Kind::Execute, Status::Done, None),
        ];
        let shut = |_| false;
        assert_eq!(row_plan(&blocks, true, ActivityMode::Summary, shut), [Row::Block(0), Row::Summary(1, 3), Row::Block(3), Row::Block(4)], "the live run stays open");
        assert_eq!(row_plan(&blocks, false, ActivityMode::Summary, shut), [Row::Block(0), Row::Summary(1, 3), Row::Block(3), Row::Summary(4, 5)]);
        assert_eq!(
            row_plan(&blocks, false, ActivityMode::Summary, |start| start == 1),
            [Row::Block(0), Row::Summary(1, 3), Row::Block(1), Row::Block(2), Row::Block(3), Row::Summary(4, 5)],
            "an opened summary shows its run below it"
        );
        assert_eq!(row_plan(&blocks, true, ActivityMode::Hidden, shut), [Row::Block(0), Row::Block(3)]);
        assert_eq!(row_plan(&blocks, false, ActivityMode::Visible, shut).len(), 5);
    }

    #[test]
    fn activity_runs_split_at_prose() {
        let blocks = vec![
            Block::Thought("Planning".into()),
            tool(Kind::Read, Status::Done, None),
            Block::Text("Found it".into()),
            tool(Kind::Execute, Status::Done, None),
        ];
        assert_eq!(activity_runs(&blocks), [0..2, 3..4]);
    }

    #[test]
    fn summaries_read_like_a_sentence() {
        let run = vec![
            tool(Kind::Execute, Status::Done, None),
            tool(Kind::Read, Status::Done, Some("/a/b.rs")),
            tool(Kind::Read, Status::Done, Some("/a/c.rs")),
            tool(Kind::Execute, Status::Failed, None),
        ];
        assert_eq!(activity_summary(&run), "Ran 2 commands, read 2 files, 1 failed");
        assert_eq!(activity_summary(&run[1..2]), "Read b.rs");
        assert_eq!(activity_summary(&[Block::Thought("x".into())]), "Thought");
    }
    use std::path::Path;

    #[test]
    fn file_links_resolve_against_the_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let md = root.join("src/workspace/md.rs");
        for (url, lines) in [
            ("src/workspace/md.rs", None),
            ("src/workspace/md.rs:12", Some((12, 12))),
            ("src/workspace/md.rs:12:4", Some((12, 12))),
            ("src/workspace/md.rs:12-20", Some((12, 20))),
            ("src/workspace/md.rs#L12", Some((12, 12))),
            ("src/workspace/md.rs#L12-L20", Some((12, 20))),
        ] {
            assert_eq!(super::link_path(url, Some(root)), Some((md.clone(), lines)), "{url}");
        }
        let file_url = format!("file://{}#L3", md.display());
        assert_eq!(super::link_path(&file_url, None), Some((md.clone(), Some((3, 3)))));
        assert_eq!(super::link_path("/tmp/a%20b.txt", None), Some((std::path::PathBuf::from("/tmp/a b.txt"), None)));
        assert_eq!(super::link_path("zed://file", Some(root)), None);
    }

    #[test]
    fn durations_read_briefly() {
        assert_eq!(super::duration(42_900), "42s");
        assert_eq!(super::duration(185_000), "3m 05s");
        assert_eq!(super::duration(4_320_000), "1h 12m");
    }

    #[test]
    fn thought_updates_ignore_spacing_lines() {
        let lines = thought_lines("Planning\n\n  Designing  \n\r\nRefining\n");
        assert_eq!(lines, ["Planning", "Designing", "Refining"]);
    }
}
