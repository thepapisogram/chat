//! App-specific glyphs (Lucide, ISC license) layered over GPUI Component's icon set.
use gpui::{AssetSource, Result, SharedString};
use gpui_component::IconNamed;
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    Message,
    Compose,
    Branch,
    /// A checkout of a repository besides its main one.
    Worktree,
    Terminal,
    FileDiff,
    FileCode,
    FileText,
    Files,
    Stop,
    Play,
    ShieldCheck,
    Sparkle,
    /// A message written for you: a speech bubble with a spark.
    MessageSparkle,
    Gauge,
    CircleDashed,
    CircleDot,
    Pin,
    Link,
    /// A commit, for links pinned to one.
    Commit,
    Pencil,
    Plug,
    Brain,
    RotateCcw,
    FolderPlus,
    /// Agent marks, from Zed's icon set; drawn filled rather than stroked.
    FileJson,
    FileImage,
    Braces,
    FileTerminal,
    FileSliders,
    FileLock,
    FileArchive,
    Archive,
    FileAudio,
    FileVideo,
    FileSpreadsheet,
    FileType,
    FileKey,
    Database,
    Package,
    /// Language servers.
    Zap,
    /// Missions, in the status bar.
    Mail,
    /// A mission streak.
    Flame,
    Columns,
    Rows,
    Claude,
    OpenAi,
    Gemini,
    /// Remote devices, on the rail.
    Smartphone,
    /// The commit graph.
    Graph,
    Tag,
    /// A web page, in the browser tab.
    Globe,
    /// Picking part of a page to annotate.
    Crosshair,
    /// A web app's prototype.
    Laptop,
    FolderTree,
    /// A subagent: a robot at its laptop, at work on what it was handed.
    Subagent,
    /// Settings: a wheel with spokes and teeth.
    Settings,
    /// Project search's toggles: whole words, regex, and the file filters.
    WholeWord,
    Regex,
    Filter,
    /// Symbol kinds, in ⌘K's symbol search.
    SquareFunction,
    Variable,
    Pi,
    List,
    Diamond,
    TypeParam,
    /// Folding every file of the search results.
    ChevronsDownUp,
}

const PREFIX: &str = "app-icons/";

impl Glyph {
    #[cfg(test)]
    pub const ALL: [Glyph; 67] = [
        Self::Message,
        Self::Compose,
        Self::Branch,
        Self::Worktree,
        Self::Terminal,
        Self::FileDiff,
        Self::FileCode,
        Self::FileText,
        Self::Files,
        Self::Stop,
        Self::Play,
        Self::ShieldCheck,
        Self::Sparkle,
        Self::MessageSparkle,
        Self::Gauge,
        Self::CircleDashed,
        Self::CircleDot,
        Self::Pin,
        Self::Link,
        Self::Commit,
        Self::Pencil,
        Self::Plug,
        Self::Brain,
        Self::RotateCcw,
        Self::FolderPlus,
        Self::FileJson,
        Self::FileImage,
        Self::Braces,
        Self::FileTerminal,
        Self::FileSliders,
        Self::FileLock,
        Self::FileArchive,
        Self::Archive,
        Self::FileAudio,
        Self::FileVideo,
        Self::FileSpreadsheet,
        Self::FileType,
        Self::FileKey,
        Self::Database,
        Self::Package,
        Self::Zap,
        Self::Mail,
        Self::Flame,
        Self::Columns,
        Self::Rows,
        Self::Claude,
        Self::OpenAi,
        Self::Gemini,
        Self::Smartphone,
        Self::Graph,
        Self::Tag,
        Self::Globe,
        Self::Crosshair,
        Self::Laptop,
        Self::FolderTree,
        Self::Subagent,
        Self::Settings,
        Self::WholeWord,
        Self::Regex,
        Self::Filter,
        Self::SquareFunction,
        Self::Variable,
        Self::Pi,
        Self::List,
        Self::Diamond,
        Self::TypeParam,
        Self::ChevronsDownUp,
    ];
    fn file(self) -> &'static str {
        match self {
            Self::Message => "message.svg",
            Self::Compose => "square-pen.svg",
            Self::Branch => "git-branch.svg",
            Self::Worktree => "git-fork.svg",
            Self::Terminal => "terminal.svg",
            Self::FileDiff => "file-diff.svg",
            Self::FileCode => "file-code.svg",
            Self::FileText => "file-text.svg",
            Self::Files => "files.svg",
            Self::Stop => "stop.svg",
            Self::Play => "play.svg",
            Self::ShieldCheck => "shield-check.svg",
            Self::Sparkle => "sparkle.svg",
            Self::MessageSparkle => "message-sparkle.svg",
            Self::Gauge => "gauge.svg",
            Self::CircleDashed => "circle-dashed.svg",
            Self::CircleDot => "circle-dot.svg",
            Self::Pin => "pin.svg",
            Self::Link => "link.svg",
            Self::Commit => "git-commit.svg",
            Self::Pencil => "pencil.svg",
            Self::Plug => "plug.svg",
            Self::Brain => "brain.svg",
            Self::RotateCcw => "rotate-ccw.svg",
            Self::FolderPlus => "folder-plus.svg",
            Self::FileJson => "file-json.svg",
            Self::FileImage => "file-image.svg",
            Self::Braces => "braces.svg",
            Self::FileTerminal => "file-terminal.svg",
            Self::FileSliders => "file-sliders.svg",
            Self::FileLock => "file-lock.svg",
            Self::FileArchive => "file-archive.svg",
            Self::Archive => "archive.svg",
            Self::FileAudio => "file-audio.svg",
            Self::FileVideo => "file-video.svg",
            Self::FileSpreadsheet => "file-spreadsheet.svg",
            Self::FileType => "file-type.svg",
            Self::FileKey => "file-key.svg",
            Self::Database => "database.svg",
            Self::Package => "package.svg",
            Self::Zap => "zap.svg",
            Self::Mail => "mail.svg",
            Self::Flame => "flame.svg",
            Self::Columns => "columns-2.svg",
            Self::Rows => "rows-2.svg",
            Self::Claude => "claude.svg",
            Self::OpenAi => "openai.svg",
            Self::Gemini => "gemini.svg",
            Self::Smartphone => "smartphone.svg",
            Self::Graph => "git-graph.svg",
            Self::Tag => "tag.svg",
            Self::Globe => "globe.svg",
            Self::Crosshair => "crosshair.svg",
            Self::Laptop => "laptop.svg",
            Self::FolderTree => "folder-tree.svg",
            Self::Subagent => "subagent.svg",
            Self::Settings => "settings.svg",
            Self::WholeWord => "whole-word.svg",
            Self::Regex => "regex.svg",
            Self::Filter => "list-filter.svg",
            Self::SquareFunction => "square-function.svg",
            Self::Variable => "variable.svg",
            Self::Pi => "pi.svg",
            Self::List => "list.svg",
            Self::Diamond => "diamond.svg",
            Self::TypeParam => "type.svg",
            Self::ChevronsDownUp => "chevrons-down-up.svg",
        }
    }
}

impl IconNamed for Glyph {
    fn path(self) -> SharedString {
        format!("{PREFIX}{}", self.file()).into()
    }
}

fn svg(file: &str) -> Option<&'static str> {
    Some(match file {
        "message.svg" => {
            r#"<path d="M2.992 16.342a2 2 0 0 1 .094 1.167l-1.065 3.29a1 1 0 0 0 1.236 1.168l3.413-.998a2 2 0 0 1 1.099.092a10 10 0 1 0-4.777-4.719"/>"#
        }
        "square-pen.svg" => {
            r#"<path d="M12 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"/><path d="M18.375 2.625a1 1 0 0 1 3 3l-9.013 9.014a2 2 0 0 1-.853.505l-2.873.84a.5.5 0 0 1-.62-.62l.84-2.873a2 2 0 0 1 .506-.852z"/>"#
        }
        "git-branch.svg" => {
            r#"<line x1="6" x2="6" y1="3" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/>"#
        }
        "settings.svg" => {
            r#"<circle cx="12" cy="12" r="7.333"/><path d="M8.333 5.649L12 12"/><path d="M8.333 18.352L12 12"/><path d="M19.333 12L12 12"/><path d="M12 2.333L12 4.667"/><path d="M3.628 7.167L5.649 8.333"/><path d="M2.333 12L4.667 12"/><path d="M21.667 12L19.333 12"/><path d="M3.628 16.833L5.649 15.667"/><path d="M12 21.667L12 19.333"/><path d="M16.833 20.372L15.667 18.351"/><path d="M7.167 20.372L8.333 18.351"/><path d="M20.372 16.833L18.351 15.667"/><path d="M20.372 7.167L18.351 8.333"/><path d="M16.833 3.628L15.667 5.649"/><path d="M7.167 3.628L8.333 5.649"/>"#
        }
        "subagent.svg" => {
            r#"<rect x="5" y="3.2" width="10.5" height="7.8" rx="2.6"/><path d="M3.6 7.5H5"/><path d="M15.5 7.5h1.4"/><path d="M8.6 8h.01"/><path d="M12.4 8h.01"/><path d="M3 18c1.5-2.5 4-4 7.3-4"/><path d="M7.5 20.5h11.1l1.7-5.2h-6.6L12 20.5"/>"#
        }
        "git-fork.svg" => {
            r#"<circle cx="12" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><circle cx="18" cy="6" r="3"/><path d="M18 9v2c0 .6-.4 1-1 1H7c-.6 0-1-.4-1-1V9"/><path d="M12 12v3"/>"#
        }
        "whole-word.svg" => {
            r#"<circle cx="7" cy="12" r="3"/><path d="M10 9v6"/><circle cx="17" cy="12" r="3"/><path d="M14 7v8"/><path d="M22 17v1c0 .5-.5 1-1 1H3c-.5 0-1-.5-1-1v-1"/>"#
        }
        "regex.svg" => {
            r#"<path d="M17 3v10"/><path d="m12.67 5.5 8.66 5"/><path d="m12.67 10.5 8.66-5"/><path d="M9 17a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v2a2 2 0 0 0 2 2h2a2 2 0 0 0 2-2v-2z"/>"#
        }
        "list-filter.svg" => r#"<path d="M3 6h18"/><path d="M7 12h10"/><path d="M10 18h4"/>"#,
        "chevrons-down-up.svg" => r#"<path d="m7 20 5-5 5 5"/><path d="m7 4 5 5 5-5"/>"#,
        "square-function.svg" => {
            r#"<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><path d="M9 17c2 0 2.8-1 2.8-2.8V10c0-2 1-3.3 3.2-3"/><path d="M9 11.2h5.7"/>"#
        }
        "variable.svg" => {
            r#"<path d="M8 21s-4-3-4-9 4-9 4-9"/><path d="M16 3s4 3 4 9-4 9-4 9"/><line x1="15" x2="9" y1="9" y2="15"/><line x1="9" x2="15" y1="9" y2="15"/>"#
        }
        "pi.svg" => {
            r#"<line x1="9" x2="9" y1="4" y2="20"/><path d="M4 7c0-1.7 1.3-3 3-3h13"/><path d="M18 20c-1.7 0-3-1.3-3-3V4"/>"#
        }
        "list.svg" => {
            r#"<path d="M3 12h.01"/><path d="M3 18h.01"/><path d="M3 6h.01"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M8 6h13"/>"#
        }
        "diamond.svg" => {
            r#"<path d="M2.7 10.3a2.41 2.41 0 0 0 0 3.41l7.59 7.59a2.41 2.41 0 0 0 3.41 0l7.59-7.59a2.41 2.41 0 0 0 0-3.41l-7.59-7.59a2.41 2.41 0 0 0-3.41 0Z"/>"#
        }
        "type.svg" => {
            r#"<polyline points="4 7 4 4 20 4 20 7"/><line x1="9" x2="15" y1="20" y2="20"/><line x1="12" x2="12" y1="4" y2="20"/>"#
        }
        "terminal.svg" => r#"<polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/>"#,
        "file-diff.svg" => {
            r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M9 10h6"/><path d="M12 13V7"/><path d="M9 17h6"/>"#
        }
        "file-code.svg" => {
            r#"<path d="M10 12.5 8 15l2 2.5"/><path d="m14 12.5 2 2.5-2 2.5"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7z"/>"#
        }
        "file-text.svg" => {
            r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/>"#
        }
        "files.svg" => {
            r#"<path d="M20 7h-3a2 2 0 0 1-2-2V2"/><path d="M9 18a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h7l4 4v10a2 2 0 0 1-2 2Z"/><path d="M3 7.6v12.8A1.6 1.6 0 0 0 4.6 22h9.8"/>"#
        }
        "stop.svg" => r#"<rect width="14" height="14" x="5" y="5" rx="2"/>"#,
        "play.svg" => r#"<path d="M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z"/>"#,
        "shield-check.svg" => {
            r#"<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="m9 12 2 2 4-4"/>"#
        }
        "sparkle.svg" => {
            r#"<path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z"/>"#
        }
        "message-sparkle.svg" => {
            r#"<path d="M11 17H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v6"/><path fill="currentColor" stroke-width="1" d="M18 13c.35 2.9 2.1 4.65 5 5c-2.9.35-4.65 2.1-5 5c-.35-2.9-2.1-4.65-5-5c2.9-.35 4.65-2.1 5-5z"/>"#
        }
        "gauge.svg" => r#"<path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>"#,
        "circle-dashed.svg" => {
            r#"<path d="M10.1 2.182a10 10 0 0 1 3.8 0"/><path d="M13.9 21.818a10 10 0 0 1-3.8 0"/><path d="M17.609 3.721a10 10 0 0 1 2.69 2.7"/><path d="M2.182 13.9a10 10 0 0 1 0-3.8"/><path d="M20.279 17.609a10 10 0 0 1-2.7 2.69"/><path d="M21.818 10.1a10 10 0 0 1 0 3.8"/><path d="M3.721 6.391a10 10 0 0 1 2.7-2.69"/><path d="M6.391 20.279a10 10 0 0 1-2.69-2.7"/>"#
        }
        "circle-dot.svg" => r#"<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="1"/>"#,
        "link.svg" => {
            r#"<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>"#
        }
        "git-commit.svg" => r#"<circle cx="12" cy="12" r="3"/><path d="M3 12h6"/><path d="M15 12h6"/>"#,
        "pin.svg" => {
            r#"<path d="M12 17v5"/><path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>"#
        }
        "pencil.svg" => {
            r#"<path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/><path d="m15 5 4 4"/>"#
        }
        "plug.svg" => {
            r#"<path d="M12 22v-5"/><path d="M9 8V2"/><path d="M15 8V2"/><path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"/>"#
        }
        "brain.svg" => {
            r#"<path d="M12 18V5"/><path d="M15 13a4.17 4.17 0 0 1-3-4 4.17 4.17 0 0 1-3 4"/><path d="M17.598 6.5A3 3 0 1 0 12 5a3 3 0 1 0-5.598 1.5"/><path d="M17.997 5.125a4 4 0 0 1 2.526 5.77"/><path d="M18 18a4 4 0 0 0 2-7.464"/><path d="M19.967 17.483A4 4 0 1 1 12 18a4 4 0 1 1-7.967-.517"/><path d="M6 18a4 4 0 0 1-2-7.464"/><path d="M6.003 5.125a4 4 0 0 0-2.526 5.77"/>"#
        }
        "rotate-ccw.svg" => r#"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>"#,
        "folder-plus.svg" => {
            r#"<path d="M12 10v6"/><path d="M9 13h6"/><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#
        }
        "file-json.svg" => {
            r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 12a1 1 0 0 0-1 1v1a1 1 0 0 1-1 1 1 1 0 0 1 1 1v1a1 1 0 0 0 1 1"/><path d="M14 18a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1 1 1 0 0 1-1-1v-1a1 1 0 0 0-1-1"/>"#
        }
        "file-image.svg" => {
            r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><circle cx="10" cy="12" r="2"/><path d="m20 17-1.296-1.296a2.41 2.41 0 0 0-3.408 0L9 22"/>"#
        }
        "braces.svg" => {
            r#"<path d="M8 3H7a2 2 0 0 0-2 2v5a2 2 0 0 1-2 2 2 2 0 0 1 2 2v5c0 1.1.9 2 2 2h1"/><path d="M16 21h1a2 2 0 0 0 2-2v-5c0-1.1.9-2 2-2a2 2 0 0 1-2-2V5a2 2 0 0 0-2-2h-1"/>"#
        }
        "file-terminal.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m8 16 2-2-2-2"/><path d="M12 18h4"/>"#,
        "file-sliders.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 12h8"/><path d="M10 11v2"/><path d="M8 17h8"/><path d="M14 16v2"/>"#,
        "file-lock.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><rect width="8" height="5" x="8" y="13" rx="1"/><path d="M10 13v-1.5a2 2 0 0 1 4 0V13"/>"#,
        "folder-tree.svg" => {
            r#"<path d="M20 10a1 1 0 0 0 1-1V6a1 1 0 0 0-1-1h-2.5a1 1 0 0 1-.8-.4l-.9-1.2A1 1 0 0 0 15 3h-2a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M20 21a1 1 0 0 0 1-1v-3a1 1 0 0 0-1-1h-2.9a1 1 0 0 1-.88-.55l-.42-.85a1 1 0 0 0-.92-.6H13a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M3 5a2 2 0 0 0 2 2h3"/><path d="M3 3v13a2 2 0 0 0 2 2h3"/>"#
        }
        "archive.svg" => r#"<rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8"/><path d="M10 12h4"/>"#,
        "file-archive.svg" => r#"<path d="M10 12v-1"/><path d="M10 18v-2"/><path d="M10 7V6"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M15.5 22H18a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v16a2 2 0 0 0 .274 1.01"/><circle cx="10" cy="20" r="2"/>"#,
        "file-audio.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><circle cx="10" cy="17" r="2"/><path d="M12 17v-6l3 1"/>"#,
        "file-video.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 11 5 3-5 3z"/>"#,
        "file-spreadsheet.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 13h2"/><path d="M14 13h2"/><path d="M8 17h2"/><path d="M14 17h2"/>"#,
        "file-type.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M9 13v-1h6v1"/><path d="M12 12v6"/><path d="M11 18h2"/>"#,
        "file-key.svg" => r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><circle cx="10" cy="16" r="2"/><path d="m16 10-4.5 4.5"/><path d="m15 11 1 1"/>"#,
        "globe.svg" => r#"<circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"/><path d="M2 12h20"/>"#,
        "crosshair.svg" => r#"<circle cx="12" cy="12" r="10"/><line x1="22" x2="18" y1="12" y2="12"/><line x1="6" x2="2" y1="12" y2="12"/><line x1="12" x2="12" y1="6" y2="2"/><line x1="12" x2="12" y1="22" y2="18"/>"#,
        "laptop.svg" => r#"<path d="M18 5a2 2 0 0 1 2 2v8.526a2 2 0 0 0 .212.897l1.068 2.127a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45l1.068-2.127A2 2 0 0 0 4 15.526V7a2 2 0 0 1 2-2z"/><path d="M20.054 15.987H3.946"/>"#,
        "database.svg" => r#"<ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5V19A9 3 0 0 0 21 19V5"/><path d="M3 12A9 3 0 0 0 21 12"/>"#,
        "mail.svg" => r#"<rect width="20" height="16" x="2" y="4" rx="2"/><path d="m22 7-8.97 5.7a1.94 1.94 0 0 1-2.06 0L2 7"/>"#,
        "flame.svg" => r#"<path d="M8.5 14.5A2.5 2.5 0 0 0 11 12c0-1.38-.5-2-1-3-1.072-2.143-.224-4.054 2-6 .5 2.5 2 4.9 4 6.5 2 1.6 3 3.5 3 5.5a7 7 0 1 1-14 0c0-1.153.433-2.294 1-3a2.5 2.5 0 0 0 2.5 2.5z"/>"#,
        "columns-2.svg" => r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/>"#,
        "git-graph.svg" => {
            r#"<circle cx="5" cy="6" r="3"/><path d="M5 9v6"/><circle cx="5" cy="18" r="3"/><path d="M12 3v18"/><circle cx="19" cy="6" r="3"/><path d="M16 15.7A9 9 0 0 0 19 9"/>"#
        }
        "tag.svg" => {
            r#"<path d="M12.586 2.586A2 2 0 0 0 11.172 2H4a2 2 0 0 0-2 2v7.172a2 2 0 0 0 .586 1.414l8.704 8.704a2.426 2.426 0 0 0 3.42 0l6.58-6.58a2.426 2.426 0 0 0 0-3.42z"/><circle cx="7.5" cy="7.5" r="1"/>"#
        }
        "smartphone.svg" => r#"<rect width="14" height="20" x="5" y="2" rx="2" ry="2"/><path d="M12 18h.01"/>"#,
        "rows-2.svg" => r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 12h18"/>"#,
        "zap.svg" => {
            r#"<path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/>"#
        }
        "package.svg" => r#"<path d="M11 21.73a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73z"/><path d="M12 22V12"/><path d="m3.3 7 7.703 4.734a2 2 0 0 0 1.994 0L20.7 7"/><path d="m7.5 4.27 9 5.15"/>"#,
        _ => return None,
    })
}

/// Whole SVG files, served as they are.
fn file(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "claude.svg" => include_bytes!("../../../assets/icons/ai_claude.svg"),
        "openai.svg" => include_bytes!("../../../assets/icons/ai_open_ai.svg"),
        "gemini.svg" => include_bytes!("../../../assets/icons/ai_gemini.svg"),
        _ => return None,
    })
}

/// Serves app glyphs, then falls back to GPUI Component's embedded icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = path.strip_prefix(PREFIX).and_then(file) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(body) = path.strip_prefix(PREFIX).and_then(svg) {
            return Ok(Some(Cow::Owned(
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
                )
                .into_bytes(),
            )));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_component_assets::Assets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_glyph_resolves() {
        for g in Glyph::ALL {
            assert!(Assets.load(&g.path()).unwrap().is_some(), "{g:?}");
        }
        assert!(Assets.load("icons/search.svg").unwrap().is_some());
    }
}
