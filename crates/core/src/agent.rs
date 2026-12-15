//! Talks to a coding agent over the Agent Client Protocol: one subprocess and one
//! session per thread. The protocol's types stop here; the rest of the app sees
//! only the plain commands and events below, so another transport could feed
//! the same model.
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, ErrorCode, LineDirection, UntypedMessage,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            CancelNotification, ClientCapabilities, ContentBlock, CreateElicitationRequest, CreateElicitationResponse,
            ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities, ElicitationContentValue,
            ElicitationFormCapabilities, ElicitationMode, ElicitationPropertySchema, MultiSelectItems, McpServer, McpServerStdio, Implementation, InitializeRequest, LoadSessionRequest, NewSessionRequest,
            PermissionOptionKind, PlanEntryStatus, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption,
            SessionConfigOptionCategory, SessionConfigSelectOptions, SessionModeState, SessionNotification,
            SessionUpdate, SetSessionConfigOptionRequest, SetSessionModeRequest, StopReason, TextContent, ImageContent,
            Meta, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
        },
    },
};
use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const CODEX_ACP_PACKAGE: &str = "@agentclientprotocol/codex-acp";
const GEMINI_PACKAGE: &str = "@google/gemini-cli";
const CLAUDE_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";

/// How to start an agent that speaks ACP on its stdio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}
impl AgentSpec {
    fn new(name: &str, command: &str, args: &[&str]) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }
    /// Claude Code and Codex, through their ACP adapters, and Gemini CLI, which speaks ACP itself.
    pub fn defaults() -> Vec<Self> {
        vec![
            Self::new("Claude Code", "npx", &["-y", CLAUDE_ACP_PACKAGE]),
            Self::new("Codex", "npx", &["-y", CODEX_ACP_PACKAGE]),
            Self::new("Gemini", "npx", &["-y", GEMINI_PACKAGE, "--acp"]),
        ]
    }

    /// Which known agent this is, by its name or the adapter it runs, for its icon.
    pub fn brand(&self) -> Option<crate::icons::Glyph> {
        let hay = std::iter::once(&self.name).chain(std::iter::once(&self.command)).chain(&self.args).map(|s| s.to_lowercase());
        for s in hay {
            if s.contains("claude") {
                return Some(crate::icons::Glyph::Claude);
            }
            if s.contains("codex") || s.contains("openai") {
                return Some(crate::icons::Glyph::OpenAi);
            }
            if s.contains("gemini") {
                return Some(crate::icons::Glyph::Gemini);
            }
        }
        None
    }

    /// The command that signs this agent in from a terminal, for the adapters
    /// Chat knows. Claude Code's adapter carries its own CLI; Codex has its own.
    fn sign_in(&self) -> Option<String> {
        if self.uses_claude_adapter() {
            Some(format!("npx -y {CLAUDE_ACP_PACKAGE} --cli auth login"))
        } else if self.uses_codex_adapter() {
            Some("npx -y @openai/codex login".into())
        } else if self.uses_gemini() {
            // Its first run asks how to sign in.
            Some(format!("npx -y {GEMINI_PACKAGE}"))
        } else {
            None
        }
    }

    pub(crate) fn uses_gemini(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new("gemini"))
            || self.args.iter().any(|arg| arg == GEMINI_PACKAGE || arg.strip_prefix(GEMINI_PACKAGE).is_some_and(|s| s.starts_with('@')))
    }

    /// An agent that needs signing in says only "Authentication required";
    /// that one is told apart so the thread can say what to do about it.
    fn failure(&self, error: agent_client_protocol::Error) -> Failure {
        if error.code == ErrorCode::AUTH_REQUIRED {
            Failure::SignedOut { agent: self.name.clone(), command: self.sign_in() }
        } else {
            Failure::Other(error.to_string())
        }
    }

    pub(crate) fn uses_claude_adapter(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new("claude-agent-acp"))
            || self.args.iter().any(|arg| {
                arg == CLAUDE_ACP_PACKAGE
                    || arg.strip_prefix(CLAUDE_ACP_PACKAGE).is_some_and(|suffix| suffix.starts_with('@'))
            })
    }

    /// Whether a pick made in one session becomes the agent's default for the
    /// next: Codex writes it to its config.
    pub fn saves_picks(&self) -> bool {
        self.uses_codex_adapter()
    }

    pub(crate) fn uses_codex_adapter(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new("codex-acp"))
            || self.args.iter().any(|arg| {
                arg == CODEX_ACP_PACKAGE
                    || arg.strip_prefix(CODEX_ACP_PACKAGE).is_some_and(|suffix| suffix.starts_with('@'))
            })
    }
}

/// What a session setting is for, so the composer knows where to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Mode,
    Model,
    Effort,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
}

/// A session setting with a fixed set of values: the model, the reasoning effort,
/// the permission mode. Changing one applies to the live session, mid-thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub current: String,
    pub choices: Vec<Choice>,
}
impl Setting {
    pub fn current_name(&self) -> &str {
        let Some(choice) = self.choices.iter().find(|c| c.id == self.current) else {
            return &self.current;
        };
        // Claude's "Default (recommended)" model row describes itself with the
        // model it runs, which is the name worth showing.
        match &choice.detail {
            Some(detail) if self.role == Role::Model && choice.id == "default" && !detail.is_empty() => detail,
            _ => &choice.name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Todo,
    Doing,
    Done,
}

/// A file as a tool call left it; `old` is `None` for a new file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
}

/// The parts of a tool call an update may change; `None` leaves a part as it was.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolPatch {
    pub title: Option<String>,
    pub kind: Option<Kind>,
    pub status: Option<Status>,
    pub diffs: Option<Vec<FileDiff>>,
    /// Text the tool produced, e.g. command output.
    pub output: Option<String>,
    /// Files the call read or touched.
    pub locations: Option<Vec<PathBuf>>,
    /// Set when the call starts a subagent (Claude's Agent or Task tool).
    pub subagent: Option<SubagentInput>,
}

/// What a subagent was asked to do, from the input of the call that started it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubagentInput {
    /// The kind of agent, e.g. `Explore`, when the call named one.
    pub kind: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub name: String,
    pub allow: bool,
}

/// One field of a form the agent asks the user to fill in, such as one of
/// Claude's questions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// The key its answer goes back under.
    pub field: String,
    /// A short label (Claude's question header).
    pub title: Option<String>,
    /// The question itself, or what to type.
    pub prompt: Option<String>,
    pub kind: QuestionKind,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum QuestionKind {
    /// Pick one.
    Single(Vec<Pick>),
    /// Pick any.
    Multi(Vec<Pick>),
    Text,
    Yes,
    Number { integer: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    /// What goes back when it's picked.
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

/// An answer to one field of a form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    Text(String),
    Picks(Vec<String>),
    Yes(bool),
    Integer(i64),
    Number(f64),
}

/// The fields of a form request the app can draw; `None` when one can't be,
/// since a form missing a field it requires can't be answered.
fn questions(mode: ElicitationMode) -> Option<Vec<Question>> {
    let ElicitationMode::Form(form) = mode else { return None };
    let required = form.requested_schema.required.unwrap_or_default();
    let mut questions = Vec::new();
    for (field, property) in form.requested_schema.properties {
        let choices = |options: Vec<agent_client_protocol::v1::schema::EnumOption>| {
            options.into_iter().map(|o| Pick { value: o.value, label: o.title, description: o.description }).collect()
        };
        let plain = |values: Vec<String>| values.into_iter().map(|v| Pick { value: v.clone(), label: v, description: None }).collect();
        let (title, prompt, kind) = match property {
            ElicitationPropertySchema::String(s) => {
                let kind = match (s.one_of, s.enum_values) {
                    (Some(options), _) => QuestionKind::Single(choices(options)),
                    (None, Some(values)) => QuestionKind::Single(plain(values)),
                    (None, None) => QuestionKind::Text,
                };
                (s.title, s.description, kind)
            }
            ElicitationPropertySchema::Array(a) => {
                let options = match a.items {
                    MultiSelectItems::Titled(t) => choices(t.options),
                    MultiSelectItems::String(s) => plain(s.values),
                    _ => return None,
                };
                (a.title, a.description, QuestionKind::Multi(options))
            }
            ElicitationPropertySchema::Boolean(b) => (b.title, b.description, QuestionKind::Yes),
            ElicitationPropertySchema::Number(n) => (n.title, n.description, QuestionKind::Number { integer: false }),
            ElicitationPropertySchema::Integer(n) => (n.title, n.description, QuestionKind::Number { integer: true }),
            _ if !required.contains(&field) => continue,
            _ => return None,
        };
        questions.push(Question { required: required.contains(&field), field, title, prompt, kind });
    }
    Some(questions)
}

/// What became of a thread's earlier conversation when its session opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// There was none: a new thread.
    New,
    /// The agent reopened the earlier session and remembers it.
    Kept,
    /// The agent couldn't reopen it, so this session starts without it.
    Lost,
}

/// One of a subscription's usage limits, as the agent last reported it.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimit {
    /// The window, as Claude names it: `five_hour`, `seven_day`, `seven_day_opus`, …
    pub window: String,
    pub status: LimitStatus,
    /// How much of the window is used, 0–100, when told.
    pub used: Option<f64>,
    /// When the window resets, in Unix seconds.
    pub resets_at: Option<i64>,
}

/// Tokens spent, split the way the API bills them. `input` leaves out the
/// cache's reads and writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
}

/// What one turn spent: in all, and by model when the agent says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnUsage {
    pub tokens: Tokens,
    pub models: Vec<(String, Tokens)>,
}

impl TurnUsage {
    /// Read a prompt response's `usage` and its `_meta.quota`, which Claude's
    /// and Codex's adapters fill with a `token_count` per model. The per-model
    /// counts include subagents, which `usage` leaves out, so they win when there.
    pub fn parse(usage: Option<&serde_json::Value>, meta: Option<&serde_json::Value>) -> Option<TurnUsage> {
        let n = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        let models: Vec<(String, Tokens)> = meta
            .and_then(|m| m.pointer("/quota/model_usage"))
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let model = m.get("model")?.as_str()?.to_string();
                let c = m.get("token_count")?;
                let tokens = Tokens {
                    input: n(c, "inputTokens"),
                    output: n(c, "outputTokens") + n(c, "reasoningOutputTokens"),
                    cache_read: n(c, "cachedInputTokens"),
                    cache_write: n(c, "cachedWriteTokens"),
                };
                (tokens.total() > 0).then_some((model, tokens))
            })
            .collect();
        let tokens = if models.is_empty() {
            let u = usage?;
            Tokens {
                input: n(u, "inputTokens"),
                output: n(u, "outputTokens") + n(u, "thoughtTokens"),
                cache_read: n(u, "cachedReadTokens"),
                cache_write: n(u, "cachedWriteTokens"),
            }
        } else {
            models.iter().fold(Tokens::default(), |mut t, (_, m)| {
                t.add(m);
                t
            })
        };
        (tokens.total() > 0).then_some(TurnUsage { tokens, models })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitStatus {
    Allowed,
    Warning,
    Rejected,
}

impl RateLimit {
    /// Read the Claude SDK's `SDKRateLimitInfo`: the limit it reports on,
    /// plus every window in `unifiedWindows`. The top-level `utilization` only
    /// comes once a warning threshold is passed; the windows carry it always.
    fn parse(info: &serde_json::Value) -> Vec<Self> {
        let status = |v: &serde_json::Value| match v.as_str()? {
            "allowed" => Some(LimitStatus::Allowed),
            "allowed_warning" => Some(LimitStatus::Warning),
            "rejected" => Some(LimitStatus::Rejected),
            _ => None,
        };
        // A fraction of the window, which can run past 1 when usage goes over the cap.
        let used = |v: &serde_json::Value| v.get("utilization").and_then(|u| u.as_f64()).map(|u| (u * 100.).max(0.));
        let resets_at = |v: &serde_json::Value| v.get("resetsAt").and_then(|r| r.as_f64()).map(|r| if r > 1e11 { r / 1000. } else { r } as i64);
        let top = info.get("status").and_then(status);
        let mut limits: Vec<Self> = Vec::new();
        if let (Some(status), Some(window)) = (top, info.get("rateLimitType").and_then(|w| w.as_str())) {
            limits.push(Self { window: window.to_string(), status, used: used(info), resets_at: resets_at(info) });
        }
        for (window, w) in info.get("unifiedWindows").and_then(|w| w.as_object()).into_iter().flatten() {
            match limits.iter_mut().find(|l| &l.window == window) {
                Some(l) => {
                    l.used = l.used.or(used(w));
                    l.resets_at = l.resets_at.or(resets_at(w));
                }
                None => limits.push(Self {
                    window: window.clone(),
                    status: w.get("status").and_then(status).unwrap_or(LimitStatus::Allowed),
                    used: used(w),
                    resets_at: resets_at(w),
                }),
            }
        }
        limits
    }

    /// Shorter windows first: the five-hour one, then the weekly ones, then overage.
    pub fn rank(&self) -> u8 {
        match self.window.as_str() {
            "five_hour" => 0,
            w if w.starts_with("seven_day") => 1,
            _ => 2,
        }
    }

    /// A short name for the status bar: `5h`, `Week`, `Opus week`, …
    pub fn short_name(&self) -> String {
        match self.window.as_str() {
            "five_hour" => "5h".into(),
            "seven_day" => "Week".into(),
            "overage" => "Extra".into(),
            w => match w.strip_prefix("seven_day_") {
                Some(model) => format!("{} week", capitalize(&model.replace('_', " "))),
                None => capitalize(&w.replace('_', " ")),
            },
        }
    }

    /// The full name, for a tooltip.
    pub fn long_name(&self) -> String {
        match self.window.as_str() {
            "five_hour" => "5-hour limit".into(),
            "seven_day" => "Weekly limit".into(),
            "overage" => "Extra usage".into(),
            _ => format!("{} limit", self.short_name().replace("week", "weekly")),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Why a turn or a connection failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The agent isn't signed in. `command` signs it in from a terminal, when Chat knows one.
    SignedOut { agent: String, command: Option<String> },
    Other(String),
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// The session is open and can take prompts. `session` is the agent's id
    /// for it, which reopens it later.
    Ready { agent: String, session: String, history: History, settings: Vec<Setting>, supports_steering: bool },
    Text(String),
    Thought(String),
    Tool { id: String, patch: ToolPatch },
    /// Something a subagent said or did, under the id of the tool call that started it.
    Sub { parent: String, event: Box<Event> },
    Plan(Vec<(Step, String)>),
    Settings(Vec<Setting>),
    /// Context window use, in tokens, and what the session has cost so far
    /// (amount and currency) when the agent says.
    Usage { used: u64, size: u64, cost: Option<(f64, String)> },
    /// Where one of the account's usage limits stands (Claude subscriptions).
    RateLimit(Vec<RateLimit>),
    /// The tokens the turn that's ending spent; sent just before `TurnEnded`.
    TurnUsage(TurnUsage),
    /// The slash commands the agent offers: name and description.
    Commands(Vec<(String, String)>),
    Title(String),
    /// The agent wants a decision before it goes on.
    Permission { id: u64, tool: String, title: String, answers: Vec<Answer> },
    /// The agent asks questions (a form) before it goes on.
    Ask { id: u64, message: String, questions: Vec<Question> },
    /// The turn is over; `Err` carries why it failed.
    TurnEnded(Result<Stop, Failure>),
    /// The steering request settled independently of the running turn.
    SteerEnded(Result<SteerOutcome, String>),
    /// The connection is gone, with the reason if it wasn't asked for.
    Closed(Option<Failure>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Finished,
    Cancelled,
    Refused,
    /// Ran out of tokens or turns.
    Limit,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum SteerOutcome {
    Injected,
    PromptRequired,
    StartedNewTurn,
    Failed,
}

#[derive(Debug)]
pub enum Command {
    Prompt(String),
    Steer(String),
    Cancel,
    Set { setting: String, choice: String },
    /// Answer a permission request; `None` dismisses it.
    Answer { id: u64, answer: Option<String> },
    /// Answer an `Ask`; `None` skips it, leaving every question unanswered.
    Reply { id: u64, replies: Option<Vec<(String, Reply)>> },
}

/// Set on an agent's process to the thread it works for. Whatever it starts
/// inherits it, even commands it detaches, so a dev server can be traced back
/// to the thread that launched it.
pub const THREAD_ENV: &str = "CHAT_THREAD";

/// Open a connection: returns the command and event ends, and the future that
/// drives it. Dropping that future kills the agent process. With `previous`,
/// the agent is asked to reopen that session rather than start a new one.
/// `thread`, when given, is set as [`THREAD_ENV`] for the agent.
#[allow(clippy::too_many_arguments)]
pub fn connect(
    spec: AgentSpec,
    cwd: PathBuf,
    extra: Vec<PathBuf>,
    previous: Option<String>,
    picks: Vec<(String, String)>,
    tool: Option<Vec<String>>,
    thread: Option<String>,
) -> (UnboundedSender<Command>, UnboundedReceiver<Event>, impl Future<Output = ()> + Send + 'static) {
    let (command_tx, command_rx) = unbounded();
    let (event_tx, event_rx) = unbounded();
    // Shared so a retry picks up whatever was queued for the first attempt;
    // nothing is read from it until the session is ready.
    let commands = Arc::new(futures::lock::Mutex::new(command_rx));
    let run = async move {
        let attempt = |stderr: Arc<Mutex<String>>| {
            run(spec.clone(), cwd.clone(), extra.clone(), previous.clone(), picks.clone(), tool.clone(), thread.clone(), commands.clone(), event_tx.clone(), stderr)
        };
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut result = attempt(stderr.clone()).await;
        // An install npx was cut off in leaves its cache unable to install
        // again; cleared, the agent starts the next time.
        if let Err(error) = &result
            && let Some(dir) = npx_cache_failure(error, &stderr).await
            && repair_npx_cache(dir).await
        {
            result = attempt(Arc::default()).await;
        }
        let _ = event_tx.unbounded_send(Event::Closed(result.err().map(|e| spec.failure(e))));
    };
    (command_tx, event_rx, run)
}

/// Ask an agent one thing in a session of its own and return its reply. It
/// is given no tools of Chat's and every permission it asks for is refused,
/// so it can only answer from the prompt. The agent stops once it has replied.
pub async fn ask_once(spec: AgentSpec, cwd: PathBuf, prompt: String) -> Result<String, String> {
    let (commands, mut events, run) = connect(spec, cwd, Vec::new(), None, Vec::new(), None, None);
    // Commands wait until the session is ready.
    let _ = commands.unbounded_send(Command::Prompt(prompt));
    let collect = async move {
        let mut reply = String::new();
        while let Some(event) = events.next().await {
            match event {
                Event::Text(text) => reply.push_str(&text),
                Event::Permission { id, .. } => {
                    let _ = commands.unbounded_send(Command::Answer { id, answer: None });
                }
                Event::Ask { id, .. } => {
                    let _ = commands.unbounded_send(Command::Reply { id, replies: None });
                }
                Event::TurnEnded(Ok(Stop::Finished)) => return Ok(reply),
                Event::TurnEnded(Ok(Stop::Refused)) => return Err("The agent declined".into()),
                Event::TurnEnded(Ok(Stop::Limit)) => return Err("The agent ran out of tokens".into()),
                Event::TurnEnded(Ok(Stop::Cancelled)) => return Err("Cancelled".into()),
                Event::TurnEnded(Err(failure)) | Event::Closed(Some(failure)) => return Err(failure_text(failure)),
                Event::Closed(None) => break,
                _ => {}
            }
        }
        Err("The agent stopped before replying".into())
    };
    // A reply drops the connection, which stops the agent; a connection that
    // ends first has queued why, for the collector to read.
    match futures::future::select(Box::pin(run), Box::pin(collect)).await {
        futures::future::Either::Left(((), collect)) => collect.await,
        futures::future::Either::Right((reply, _)) => reply,
    }
}

fn failure_text(failure: Failure) -> String {
    match failure {
        Failure::SignedOut { agent, command: Some(command) } => format!("{agent} isn't signed in. Run `{command}`"),
        Failure::SignedOut { agent, command: None } => format!("{agent} isn't signed in"),
        Failure::Other(message) => message,
    }
}

/// Added to the agent's system prompt: app-specific guidance such as keeping
/// plans in the Context panel (fed by the task-list tools, not a file),
/// drawing images inline, the browser tab and its tools, and preferring
/// ripgrep for searches.
const SESSION_PROMPT: &str = "You are running inside a chat app that shows your task list as the plan in its \
Context panel. When the user asks you to plan, make a plan, or create a plan, record it with your task-list tools \
(TodoWrite, or TaskCreate and TaskUpdate), one task per step, and keep their status current as you work. Do not \
write the plan to a Markdown or other file in the project unless the user explicitly asks for a file or document.

The chat draws images inline. To show the user an image file (a screenshot, a chart, a rendered design), write a \
Markdown image with its absolute path, such as ![chart](/abs/path/chart.png); PNG, JPEG, GIF, WebP, BMP and TIFF \
are drawn. Do this only when seeing the image helps the user, not for every image you touch.

The app has a browser tab beside the chat that the user sees too. Use the chat server's browser tools \
(browser_open, browser_reload, browser_screenshot, browser_console, browser_eval) to look at web work you're doing: \
open the dev server or the HTML file, reload after changes, and check screenshots and console errors before saying \
a change looks right. Don't rely on this browser alone: it is the first place to look, not the only one. When it \
can't do what the work needs (a page it won't load, an interaction or browser feature it lacks, a result you can't \
trust), use anything outside the chat app instead, such as another browser, a headless browser like Playwright, \
or command-line tools, and say what you used. The user may also send annotations: comments pinned to elements of a \
page, with the element's selector, markup, styles and a picture of it.

When the user asks for screens, mockups, a prototype or a design to look at (for example \"design the screens for a \
recipe app\"), make them on a prototyping canvas rather than as loose files: call canvas_create (or canvas_open to \
continue one); it returns the framework to follow. The canvas's HTML screens are the prototype, even for a \
native mobile app: go straight to them. Get a native look in the HTML itself, following the platform's \
conventions. Don't build and run a real app (Xcode, SwiftUI, Android Studio, Flutter, React Native) to screenshot \
in a simulator or copy onto the canvas, unless the user asks for one.

When you search files from the shell, prefer ripgrep (`rg`) over `grep`: it respects .gitignore, skips binaries \
and is faster on large trees. Fall back to `grep` only if `rg` is not installed.";

/// Session `_meta` for the agent. The Claude adapter appends
/// `systemPrompt.append` to Claude Code's own prompt on new, resumed and
/// loaded sessions alike.
fn session_meta(spec: &AgentSpec) -> Option<serde_json::Map<String, serde_json::Value>> {
    spec.uses_claude_adapter().then(|| {
        let mut meta = serde_json::Map::new();
        // With the thread tools' rules, which other agents get from the tool server's instructions.
        let prompt = format!("{SESSION_PROMPT}\n\n{}", crate::thread_tool::INSTRUCTIONS);
        meta.insert("systemPrompt".into(), serde_json::json!({ "append": prompt }));
        meta
    })
}

#[allow(clippy::too_many_arguments)]
async fn run(
    spec: AgentSpec,
    cwd: PathBuf,
    extra: Vec<PathBuf>,
    previous: Option<String>,
    picks: Vec<(String, String)>,
    tool: Option<Vec<String>>,
    thread: Option<String>,
    commands: Arc<futures::lock::Mutex<UnboundedReceiver<Command>>>,
    events: UnboundedSender<Event>,
    stderr: Arc<Mutex<String>>,
) -> Result<(), agent_client_protocol::Error> {
    // Found here rather than at spawn, so a missing command is named along with
    // where it was looked for instead of surfacing as a bare "os error 2".
    let (command, path) = find_command(&spec.command)
        .await
        .map_err(|message| agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message))?;
    let mut config = AcpAgentConfig::new(command).args(spec.args.iter().cloned());
    if let Some(path) = path {
        config = config.env("PATH", path);
    }
    if let Some(thread) = thread {
        config = config.env(THREAD_ENV, thread);
    }
    // Claude Code leaves its task-list tools out for newer models unless asked;
    // the adapter turns those tools into the plan shown in the Context panel.
    if spec.uses_claude_adapter() && std::env::var_os("CLAUDE_CODE_ENABLE_TODO_TOOLS").is_none() {
        config = config.env("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1");
    }
    // The adapter forwards CODEX_CONFIG with thread/resume. Restoring the model
    // through session/set_config_option happens after Codex checks the rollout.
    if previous.is_some() && spec.uses_codex_adapter() {
        let inherited = std::env::var_os("CODEX_CONFIG");
        if let Some(overrides) = codex_resume_config(inherited.as_deref(), &picks) {
            config = config.env("CODEX_CONFIG", overrides);
        }
    }
    // This app, started again as an MCP server, offers the agent its tools.
    let servers: Vec<McpServer> = tool
        .zip(std::env::current_exe().ok())
        .map(|(args, exe)| McpServer::Stdio(McpServerStdio::new("chat", exe).args(args)))
        .into_iter()
        .collect();
    let meta = session_meta(&spec);
    let log = std::env::var_os("CHAT_ACP_LOG").is_some();
    // Stderr is kept for telling why the agent didn't start: the error for a
    // process that died may or may not carry it.
    let agent = AcpAgent::new(config).with_debug(move |line, direction| {
        if matches!(direction, LineDirection::Stderr) {
            keep_tail(&mut stderr.lock().unwrap_or_else(|e| e.into_inner()), line);
        }
        if log {
            let arrow = match direction {
                LineDirection::Stdin => "→",
                LineDirection::Stdout => "←",
                LineDirection::Stderr => "!",
            };
            eprintln!("{arrow} {line}");
        }
    });
    // Permission requests wait here until the user answers.
    let waiting = Arc::new(Mutex::new(HashMap::new()));
    // And questions, likewise; both share one run of ids.
    let asking = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(0));
    // Loading a session replays it as updates; the transcript is already on
    // screen, so those are dropped until the load answers.
    let replaying = Arc::new(AtomicBool::new(false));
    Client
        .v1()
        .name("chat")
        .on_receive_notification(
            {
                let (events, replaying) = (events.clone(), replaying.clone());
                async move |notification: SessionNotification, _cx| {
                    if replaying.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if let Some(event) = translate(notification.update) {
                        let _ = events.unbounded_send(event);
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let (events, waiting, next_id) = (events.clone(), waiting.clone(), next_id.clone());
                async move |request: RequestPermissionRequest, responder, _cx| {
                    let id = next_id.fetch_add(1, Ordering::SeqCst) + 1;
                    waiting.lock().unwrap().insert(id, responder);
                    let _ = events.unbounded_send(Event::Permission {
                        id,
                        tool: request.tool_call.tool_call_id.to_string(),
                        title: request.tool_call.fields.title.clone().unwrap_or_else(|| "Allow this action?".into()),
                        answers: request
                            .options
                            .iter()
                            .map(|o| Answer {
                                id: o.option_id.to_string(),
                                name: o.name.clone(),
                                allow: matches!(o.kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways),
                            })
                            .collect(),
                    });
                    // The request also describes its tool call, sometimes for the first time.
                    let meta = request.tool_call.meta.as_ref();
                    let tool = Event::Tool { id: request.tool_call.tool_call_id.to_string(), patch: patch(request.tool_call.fields, meta) };
                    let _ = events.unbounded_send(match parent(meta) {
                        Some(parent) => Event::Sub { parent, event: Box::new(tool) },
                        None => tool,
                    });
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let (events, asking, next_id) = (events.clone(), asking.clone(), next_id.clone());
                async move |request: CreateElicitationRequest, responder, _cx| {
                    let Some(questions) = questions(request.mode) else {
                        // Only forms are advertised; anything else can't be shown.
                        let _ = responder.respond(CreateElicitationResponse::new(ElicitationAction::Decline));
                        return Ok(());
                    };
                    let id = next_id.fetch_add(1, Ordering::SeqCst) + 1;
                    asking.lock().unwrap().insert(id, responder);
                    let _ = events.unbounded_send(Event::Ask { id, message: request.message, questions });
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |connection: ConnectionTo<Agent>| {
            let ready = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_info(Implementation::new("chat", env!("CARGO_PKG_VERSION")))
                        // Forms are how the agent asks questions (Claude's AskUserQuestion).
                        .client_capabilities(
                            ClientCapabilities::new()
                                .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new())),
                        ),
                )
                .block_task()
                .await?;
            let capabilities = &ready.agent_capabilities;
            let images = capabilities.prompt_capabilities.image;
            // Reopen the earlier session where the agent can: resume reattaches
            // quietly, load replays it.
            let reopened = match previous.clone() {
                Some(id) if capabilities.session_capabilities.resume.is_some() => connection
                    .send_request(ResumeSessionRequest::new(id.clone(), cwd.clone()).additional_directories(extra.clone()).mcp_servers(servers.clone()).meta(meta.clone()))
                    .block_task()
                    .await
                    .ok()
                    .map(|r| (id, r.config_options, r.modes)),
                Some(id) if capabilities.load_session => {
                    replaying.store(true, Ordering::SeqCst);
                    let loaded = connection.send_request(LoadSessionRequest::new(id.clone(), cwd.clone()).additional_directories(extra.clone()).mcp_servers(servers.clone()).meta(meta.clone())).block_task().await;
                    replaying.store(false, Ordering::SeqCst);
                    loaded.ok().map(|r| (id, r.config_options, r.modes))
                }
                _ => None,
            };
            let (session_id, options, modes, history) = match reopened {
                Some((id, options, modes)) => (id.into(), options, modes, History::Kept),
                None => {
                    let session = connection.send_request(NewSessionRequest::new(cwd).additional_directories(extra).mcp_servers(servers).meta(meta)).block_task().await?;
                    let history = if previous.is_some() { History::Lost } else { History::New };
                    (session.session_id, session.config_options, session.modes, history)
                }
            };
            let mut offered = settings(options.unwrap_or_default(), modes);
            // The thread's mode is set before it's sent anything, so its first
            // turn can't run in the agent's own default. A mode filed under
            // MODE_PICK is one Chat chose for a thread an agent started: if
            // the agent doesn't take it, the thread doesn't run.
            let mode_at = offered.iter().position(|s| s.role == Role::Mode);
            let wanted = picks
                .iter()
                .find(|(id, _)| id == MODE_PICK)
                .map(|(_, v)| (v.clone(), true))
                .or_else(|| picks.iter().find(|(id, _)| Some(id) == mode_at.map(|at| &offered[at].id)).map(|(_, v)| (v.clone(), false)));
            if let Some((want, required)) = wanted {
                let refused = || agent_client_protocol::Error::new(ErrorCode::INVALID_PARAMS, format!("{} doesn't offer mode {want}, so Chat didn't start this thread.", spec.name));
                match mode_at.filter(|&at| offered[at].choices.iter().any(|c| c.id == want)) {
                    None if required => return Err(refused()),
                    None => {}
                    Some(at) if offered[at].current != want => {
                        let id = offered[at].id.clone();
                        let set = if id == LEGACY_MODE {
                            connection.send_request(SetSessionModeRequest::new(session_id.clone(), want.clone())).block_task().await.map(|_| offered[at].current = want.clone())
                        } else {
                            connection.send_request(SetSessionConfigOptionRequest::new(session_id.clone(), id, want.as_str())).block_task().await.map(|r| {
                                let legacy: Vec<Setting> = offered.iter().filter(|s| s.id == LEGACY_MODE).cloned().collect();
                                offered = settings(r.config_options, None);
                                offered.extend(legacy);
                            })
                        };
                        let took = offered.iter().any(|s| s.role == Role::Mode && s.current == want);
                        if required && (set.is_err() || !took) {
                            return Err(refused());
                        }
                    }
                    Some(_) => {}
                }
            }
            let _ = events.unbounded_send(Event::Ready {
                agent: ready.agent_info.map(|i| i.title.unwrap_or(i.name)).unwrap_or_else(|| spec.name.clone()),
                session: session_id.to_string(),
                history,
                settings: offered,
                supports_steering: ready.meta.as_ref()
                    .and_then(|meta| meta.get("steering"))
                    .and_then(|steering| steering["supported"].as_bool())
                    .unwrap_or(false),
            });
            let mut commands = commands.lock().await;
            // Long requests run as tasks so commands (cancel above all) keep flowing.
            while let Some(command) = commands.next().await {
                match command {
                    Command::Prompt(text) => {
                        let request = PromptRequest::new(session_id.clone(), prompt(text, images));
                        let response = connection.send_request(request);
                        let (events, spec) = (events.clone(), spec.clone());
                        connection.spawn(async move {
                            let result = response.block_task().await;
                            // A turn stopped by a usage limit says which, and when it lifts.
                            if let Err(e) = &result
                                && let Some(info) = e.data.as_ref().and_then(|d| d.get("rateLimit"))
                            {
                                let _ = events.unbounded_send(Event::RateLimit(RateLimit::parse(info)));
                            }
                            if let Ok(response) = &result {
                                let usage = response.usage.as_ref().and_then(|u| serde_json::to_value(u).ok());
                                let meta = response.meta.as_ref().map(|m| serde_json::Value::Object(m.clone()));
                                if let Some(spent) = TurnUsage::parse(usage.as_ref(), meta.as_ref()) {
                                    let _ = events.unbounded_send(Event::TurnUsage(spent));
                                }
                            }
                            let _ = events.unbounded_send(Event::TurnEnded(match result {
                                Ok(response) => Ok(match response.stop_reason {
                                    StopReason::EndTurn => Stop::Finished,
                                    StopReason::Cancelled => Stop::Cancelled,
                                    StopReason::Refusal => Stop::Refused,
                                    _ => Stop::Limit,
                                }),
                                Err(e) => Err(spec.failure(e)),
                            }));
                            Ok(())
                        })?;
                    }
                    Command::Steer(text) => {
                        let params = serde_json::json!({
                            "sessionId": session_id,
                            "prompt": prompt(text, images),
                            "_meta": { "steering": { "idleBehavior": "promptRequired" } },
                        });
                        let request = UntypedMessage::new("_session/steering", params)?;
                        let response = connection.send_request(request);
                        let events = events.clone();
                        connection.spawn(async move {
                            let result = response.block_task().await.map_err(|e| e.to_string())
                                .and_then(|value| serde_json::from_value(value).map_err(|e| e.to_string()));
                            let _ = events.unbounded_send(Event::SteerEnded(result));
                            Ok(())
                        })?;
                    }
                    Command::Cancel => {
                        // A cancelled turn must not leave permission requests hanging.
                        for (_, responder) in waiting.lock().unwrap().drain() {
                            let _ = responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                        }
                        for (_, responder) in asking.lock().unwrap().drain() {
                            let _ = responder.respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                        }
                        connection.send_notification(CancelNotification::new(session_id.clone()))?;
                    }
                    Command::Answer { id, answer } => {
                        if let Some(responder) = waiting.lock().unwrap().remove(&id) {
                            let _ = responder.respond(RequestPermissionResponse::new(match answer {
                                Some(option) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                                None => RequestPermissionOutcome::Cancelled,
                            }));
                        }
                    }
                    Command::Reply { id, replies } => {
                        if let Some(responder) = asking.lock().unwrap().remove(&id) {
                            let action = match replies {
                                Some(replies) => {
                                    let content: BTreeMap<String, ElicitationContentValue> = replies
                                        .into_iter()
                                        .map(|(field, reply)| {
                                            (field, match reply {
                                                Reply::Text(text) => ElicitationContentValue::String(text),
                                                Reply::Picks(picks) => ElicitationContentValue::StringArray(picks),
                                                Reply::Yes(yes) => ElicitationContentValue::Boolean(yes),
                                                Reply::Integer(n) => ElicitationContentValue::Integer(n),
                                                Reply::Number(n) => ElicitationContentValue::Number(n),
                                            })
                                        })
                                        .collect();
                                    ElicitationAction::Accept(ElicitationAcceptAction::new().content(content))
                                }
                                None => ElicitationAction::Decline,
                            };
                            let _ = responder.respond(CreateElicitationResponse::new(action));
                        }
                    }
                    Command::Set { setting, choice } => {
                        let (connection, events, session_id) = (connection.clone(), events.clone(), session_id.clone());
                        connection.clone().spawn(async move {
                            // Agents confirm the change by sending the settings back; a refusal changes nothing.
                            if setting == LEGACY_MODE {
                                let request = SetSessionModeRequest::new(session_id, choice);
                                let _ = connection.send_request(request).block_task().await;
                            } else {
                                let request = SetSessionConfigOptionRequest::new(session_id, setting, choice.as_str());
                                if let Ok(response) = connection.send_request(request).block_task().await {
                                    let _ = events.unbounded_send(Event::Settings(settings(response.config_options, None)));
                                }
                            }
                            Ok(())
                        })?;
                    }
                }
            }
            Ok(())
        })
        .await
}

const LEGACY_MODE: &str = "\0mode";
/// A pick for whichever setting is the agent's permission mode, for a thread
/// that hasn't met its agent yet and so can't know the setting's id.
pub const MODE_PICK: &str = LEGACY_MODE;

fn codex_resume_config(inherited: Option<&OsStr>, picks: &[(String, String)]) -> Option<String> {
    let (_, model) = picks.iter().find(|(id, value)| id == "model" && !value.is_empty())?;
    let mut config: serde_json::Map<String, serde_json::Value> = match inherited {
        Some(value) if !value.is_empty() => serde_json::from_str(value.to_str()?).ok()?,
        _ => serde_json::Map::new(),
    };
    config.insert("model".into(), model.as_str().into());
    if let Some((_, effort)) = picks.iter().find(|(id, value)| id == "reasoning_effort" && !value.is_empty()) {
        config.insert("model_reasoning_effort".into(), effort.as_str().into());
    }
    Some(serde_json::Value::Object(config).to_string())
}

fn settings(options: Vec<SessionConfigOption>, modes: Option<SessionModeState>) -> Vec<Setting> {
    let mut out: Vec<Setting> = options
        .into_iter()
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = option.kind else {
                return None;
            };
            let choices = match select.options {
                SessionConfigSelectOptions::Ungrouped(options) => options,
                SessionConfigSelectOptions::Grouped(groups) => groups.into_iter().flat_map(|g| g.options).collect(),
                _ => Vec::new(),
            };
            Some(Setting {
                id: option.id.to_string(),
                name: option.name,
                role: match option.category {
                    Some(SessionConfigOptionCategory::Mode) => Role::Mode,
                    Some(SessionConfigOptionCategory::Model) => Role::Model,
                    Some(SessionConfigOptionCategory::ThoughtLevel) => Role::Effort,
                    _ => Role::Other,
                },
                current: select.current_value.to_string(),
                choices: choices
                    .into_iter()
                    .map(|c| Choice { id: c.value.to_string(), name: c.name, detail: c.description })
                    .collect(),
            })
        })
        .collect();
    // Agents that predate config options still describe their modes separately.
    if let Some(modes) = modes
        && !out.iter().any(|s| s.role == Role::Mode)
    {
        out.insert(
            0,
            Setting {
                id: LEGACY_MODE.into(),
                name: "Mode".into(),
                role: Role::Mode,
                current: modes.current_mode_id.to_string(),
                choices: modes
                    .available_modes
                    .into_iter()
                    .map(|m| Choice { id: m.id.to_string(), name: m.name, detail: m.description })
                    .collect(),
            },
        );
    }
    out
}

fn text(block: ContentBlock) -> Option<String> {
    match block {
        ContentBlock::Text(t) => Some(t.text),
        // Images reach the transcript as Markdown, which draws local ones.
        ContentBlock::Image(i) => {
            let path = save_image(&i.data, &i.mime_type)?;
            Some(format!("\n\n![image](<{}>)\n\n", path.display()))
        }
        ContentBlock::ResourceLink(link) if is_image(&link.uri) => Some(format!("\n\n![{}](<{}>)\n\n", link.name, link.uri)),
        _ => None,
    }
}

pub fn is_image(uri: &str) -> bool {
    let ext = uri.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff")
}

/// Write an agent's image to disk, named by its contents so a resumed thread
/// that replays it finds the same file.
fn save_image(data: &str, mime: &str) -> Option<PathBuf> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => return None,
    };
    store_image(&bytes, ext)
}

/// Where images in threads are kept: the agent's, and ones pasted in.
fn images_dir() -> PathBuf {
    crate::settings::dir().unwrap_or_else(std::env::temp_dir).join("images")
}

/// Where a file sent from a phone is kept, by `hash` of its contents. A
/// picture the agent takes goes in the images folder under the hash, so a
/// message mentioning it sends the picture itself; anything else keeps its
/// name, in a folder of its own beside the images.
pub fn upload_path(hash: &str, name: &str) -> PathBuf {
    upload_path_in(&images_dir(), hash, name)
}

fn upload_path_in(images: &Path, hash: &str, name: &str) -> PathBuf {
    let name: String = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().chars().filter(|c| !c.is_control()).take(120).collect())
        .filter(|n: &String| !n.trim().is_empty() && !n.starts_with('.'))
        .unwrap_or_else(|| "file".into());
    let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return images.join(format!("{hash}.{ext}"));
    }
    images.with_file_name("uploads").join(hash).join(name)
}

/// Keep an image in the images folder, named by its contents.
pub fn store_image(bytes: &[u8], ext: &str) -> Option<PathBuf> {
    store_image_in(&images_dir(), bytes, ext)
}

fn store_image_in(dir: &Path, bytes: &[u8], ext: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hash);
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{:016x}.{ext}", hash.finish()));
    if !path.exists() {
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

/// Whether an image link is on the web, to be downloaded before it's drawn.
pub fn is_remote_image(url: &str) -> bool {
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    url.starts_with("https://") || url.starts_with("http://")
}

/// A web image downloaded into the images folder, named by its address so it's
/// fetched once. Blocks while curl runs. `None` when it can't be had or isn't a
/// picture GPUI draws (web addresses often have no extension, so the bytes decide).
pub fn fetch_remote_image(url: &str) -> Option<PathBuf> {
    fetch_remote_image_in(&images_dir().join("web"), url)
}

fn fetch_remote_image_in(dir: &Path, url: &str) -> Option<PathBuf> {
    use sha2::Digest;
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    if !is_remote_image(url) {
        return None;
    }
    let name = format!("{:x}", sha2::Sha256::digest(url.as_bytes()));
    let name = &name[..32];
    std::fs::create_dir_all(dir).ok()?;
    if let Some(kept) = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.file_stem().is_some_and(|s| s == name)) {
        return Some(kept);
    }
    let part = dir.join(format!("{name}.part"));
    let ok = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "30", "--max-filesize"])
        .arg(MAX_KEPT_IMAGE.to_string())
        .args(["-A", "Mozilla/5.0", "-o"])
        .arg(&part)
        .arg("--")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let bytes = ok.then(|| std::fs::read(&part).ok()).flatten();
    let ext = bytes.as_deref().and_then(|b| match image::guess_format(b).ok()? {
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::Gif => Some("gif"),
        image::ImageFormat::WebP => Some("webp"),
        image::ImageFormat::Bmp => Some("bmp"),
        image::ImageFormat::Tiff => Some("tiff"),
        _ => None,
    });
    let Some(ext) = ext else {
        let _ = std::fs::remove_file(&part);
        return None;
    };
    let path = dir.join(format!("{name}.{ext}"));
    std::fs::rename(&part, &path).ok()?;
    Some(path)
}

/// Where an image link points on this machine: an absolute path, `~/…` or
/// `file://…`. Only images GPUI can draw count; other files stay links.
pub fn local_image(url: &str) -> Option<PathBuf> {
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    let path = if let Some(rest) = url.strip_prefix("file://") {
        PathBuf::from(rest.replace("%20", " "))
    } else if let Some(rest) = url.strip_prefix("~/") {
        std::env::home_dir()?.join(rest)
    } else {
        PathBuf::from(url)
    };
    (path.is_absolute() && is_image(&path.to_string_lossy())).then_some(path)
}

/// Images past this size are left where they are rather than copied.
const MAX_KEPT_IMAGE: u64 = 32 * 1024 * 1024;

/// A copy in the images folder of an image dropped from the temporary folder,
/// which macOS clears: a screenshot dragged from its floating preview is one.
/// The copy is still there when the agent reads it, and goes to the agent as
/// the image itself. Images anywhere else keep their own path.
pub fn keep_dropped_image(path: &Path) -> Option<PathBuf> {
    keep_temp_image_in(path, &std::env::temp_dir(), &images_dir())
}

fn keep_temp_image_in(path: &Path, temp: &Path, dir: &Path) -> Option<PathBuf> {
    // `/var` is a link to `/private/var`, so compare where both really are.
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if !is_image(&path.to_string_lossy()) || !real(path).starts_with(real(temp)) {
        return None;
    }
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_KEPT_IMAGE) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    store_image_in(dir, &bytes, &path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase())
}

/// `text` with the local images it shows copied into the images folder and
/// pointed at there, so a screenshot an agent left in `/tmp` still shows
/// after a restart clears it. `None` when nothing needed copying.
pub fn keep_images(text: &str) -> Option<String> {
    keep_images_in(text, &images_dir())
}

fn keep_images_in(text: &str, dir: &Path) -> Option<String> {
    if !text.contains("![") {
        return None;
    }
    let markdown::mdast::Node::Root(root) = markdown::to_mdast(text, &markdown::ParseOptions::gfm()).ok()? else {
        return None;
    };
    fn walk(node: &markdown::mdast::Node, dir: &Path, kept: &mut Vec<(usize, usize, String)>) {
        if let markdown::mdast::Node::Image(i) = node
            && let Some(pos) = &i.position
            && let Some(path) = local_image(&i.url)
            && !path.starts_with(dir)
            && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_KEPT_IMAGE)
            && let Ok(bytes) = std::fs::read(&path)
            && let Some(copy) = store_image_in(dir, &bytes, &path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase())
        {
            let alt = i.alt.replace(['[', ']'], "");
            kept.push((pos.start.offset, pos.end.offset, format!("![{alt}](<{}>)", copy.display())));
        }
        for child in node.children().into_iter().flatten() {
            walk(child, dir, kept);
        }
    }
    let mut kept = Vec::new();
    for child in &root.children {
        walk(child, dir, &mut kept);
    }
    if kept.is_empty() {
        return None;
    }
    let mut out = text.to_string();
    kept.sort_by_key(|(start, ..)| std::cmp::Reverse(*start));
    for (start, end, link) in kept {
        out.replace_range(start..end, &link);
    }
    Some(out)
}

/// A message as the agent gets it: the text, then each pasted image it
/// mentions (`@` and a path in the images folder) as the image itself, for
/// agents that take images. The mention stays in the text so the agent can
/// still refer to the file.
fn prompt(text: String, images: bool) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    if images {
        blocks.extend(mentioned_images(&text, &images_dir()).iter().filter_map(|path| image_block(path)));
    }
    blocks.insert(0, ContentBlock::Text(TextContent::new(text)));
    blocks
}

/// The images in `dir` that `text` mentions, once each. The folder's own path
/// may have spaces (Application Support does), so a name is read only after it:
/// stored names are hex and an extension, ending at anything else.
fn mentioned_images(text: &str, dir: &Path) -> Vec<PathBuf> {
    let marker = format!("@{}/", dir.display());
    let mut seen = Vec::new();
    for (at, _) in text.match_indices(&marker) {
        let name = &text[at + marker.len()..];
        let end = name.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))).unwrap_or(name.len());
        let path = dir.join(name[..end].trim_end_matches('.'));
        if end > 0 && !seen.contains(&path) {
            seen.push(path);
        }
    }
    seen
}

fn image_block(path: &Path) -> Option<ContentBlock> {
    use base64::Engine;
    let mime = match path.extension()?.to_str()? {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    let bytes = std::fs::read(path).ok()?;
    Some(ContentBlock::Image(ImageContent::new(base64::engine::general_purpose::STANDARD.encode(bytes), mime)))
}

fn patch(fields: ToolCallUpdateFields, meta: Option<&Meta>) -> ToolPatch {
    let (mut diffs, mut output) = (None, None);
    let name = fields.name.as_deref().or_else(|| claude_meta(meta, "toolName").and_then(|v| v.as_str()));
    let input = fields.raw_input.as_ref();
    let field = |key: &str| input.and_then(|i| i.get(key)).and_then(|v| v.as_str()).map(str::to_string);
    let subagent = (matches!(name, Some("Agent" | "Task")) || field("subagent_type").is_some())
        .then(|| SubagentInput { kind: field("subagent_type"), prompt: field("prompt") });
    if let Some(content) = fields.content {
        let mut found = Vec::new();
        let mut said = String::new();
        for item in content {
            match item {
                ToolCallContent::Diff(d) => found.push(FileDiff { path: d.path, old: d.old_text, new: d.new_text }),
                ToolCallContent::Content(c) => {
                    if let Some(t) = text(c.content) {
                        said.push_str(&t);
                    }
                }
                _ => {}
            }
        }
        diffs = Some(found);
        output = Some(said);
    }
    ToolPatch {
        title: fields.title,
        kind: fields.kind.map(|k| match k {
            ToolKind::Read => Kind::Read,
            ToolKind::Edit => Kind::Edit,
            ToolKind::Delete => Kind::Delete,
            ToolKind::Move => Kind::Move,
            ToolKind::Search => Kind::Search,
            ToolKind::Execute => Kind::Execute,
            ToolKind::Think => Kind::Think,
            ToolKind::Fetch => Kind::Fetch,
            _ => Kind::Other,
        }),
        status: fields.status.map(|s| match s {
            ToolCallStatus::Pending => Status::Pending,
            ToolCallStatus::InProgress => Status::Running,
            ToolCallStatus::Completed => Status::Done,
            ToolCallStatus::Failed => Status::Failed,
            _ => Status::Running,
        }),
        diffs,
        output,
        locations: fields.locations.map(|l| l.into_iter().map(|l| l.path).collect()),
        subagent,
    }
}

/// A value Claude's adapter puts under `_meta.claudeCode`.
fn claude_meta<'a>(meta: Option<&'a Meta>, key: &str) -> Option<&'a serde_json::Value> {
    meta?.get("claudeCode")?.get(key)
}

/// The tool call of the subagent that sent an update, when one did.
fn parent(meta: Option<&Meta>) -> Option<String> {
    claude_meta(meta, "parentToolUseId")?.as_str().map(str::to_string)
}

fn translate(update: SessionUpdate) -> Option<Event> {
    // A subagent's prose and tool calls come stamped with its Agent call's id.
    let (parent, event) = match update {
        SessionUpdate::AgentMessageChunk(chunk) => (parent(chunk.meta.as_ref()), Event::Text(text(chunk.content)?)),
        SessionUpdate::AgentThoughtChunk(chunk) => (parent(chunk.meta.as_ref()), Event::Thought(text(chunk.content)?)),
        SessionUpdate::ToolCall(call) => {
            let update = ToolCallUpdate::from(call);
            let meta = update.meta.as_ref();
            (parent(meta), Event::Tool { id: update.tool_call_id.to_string(), patch: patch(update.fields, meta) })
        }
        SessionUpdate::ToolCallUpdate(update) => {
            let meta = update.meta.as_ref();
            (parent(meta), Event::Tool { id: update.tool_call_id.to_string(), patch: patch(update.fields, meta) })
        }
        other => return translate_session(other),
    };
    Some(match parent {
        Some(parent) => Event::Sub { parent, event: Box::new(event) },
        None => event,
    })
}

fn translate_session(update: SessionUpdate) -> Option<Event> {
    Some(match update {
        SessionUpdate::Plan(plan) => Event::Plan(
            plan.entries
                .into_iter()
                .map(|e| {
                    let step = match e.status {
                        PlanEntryStatus::Completed => Step::Done,
                        PlanEntryStatus::InProgress => Step::Doing,
                        _ => Step::Todo,
                    };
                    (step, e.content)
                })
                .collect(),
        ),
        SessionUpdate::ConfigOptionUpdate(update) => Event::Settings(settings(update.config_options, None)),
        SessionUpdate::UsageUpdate(usage) => {
            // Claude's adapter sends a rate limit event as a usage update that
            // repeats the last context figures, with the limit in `_meta`.
            let limits = usage.meta.as_ref().and_then(|m| m.get("_claude/rateLimit")).map(RateLimit::parse);
            match limits {
                Some(limits) => Event::RateLimit(limits),
                None => Event::Usage { used: usage.used, size: usage.size, cost: usage.cost.map(|c| (c.amount, c.currency)) },
            }
        }
        SessionUpdate::AvailableCommandsUpdate(update) => {
            Event::Commands(update.available_commands.into_iter().map(|c| (c.name, c.description)).collect())
        }
        SessionUpdate::SessionInfoUpdate(info) => Event::Title(info.title.take()?),
        _ => return None,
    })
}

/// How long the login shell may take to print its PATH. Startup files that
/// wait on something (a prompt, tmux attaching, a slow version manager) would
/// otherwise hold up every git command and agent that needs the PATH.
const SHELL_PATH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// After the login shell fails to give a PATH, how long [`shell_path`] goes on
/// answering `None` before asking it again, so callers don't each wait out a
/// shell that keeps timing out.
const SHELL_PATH_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

/// How long an agent keeps looking for its command before giving up. Right
/// after the computer starts, the login shell can be too slow to print its
/// PATH in time, or what it names (an external volume, a version manager)
/// isn't there yet.
const COMMAND_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The user's shell PATH. An app launched from the Dock gets a bare PATH that
/// has neither `npx` nor anything a version manager installed. Kept once the
/// shell gives it; a failure is tried again after [`SHELL_PATH_RETRY_AFTER`].
/// Call [`warm_shell_path`] at startup so the UI thread never waits on it.
pub fn shell_path() -> Option<String> {
    resolve_shell_path(false)
}

/// Last answer from the login shell: the PATH, or when it last failed.
static SHELL_PATH: Mutex<Option<Result<String, std::time::Instant>>> = Mutex::new(None);

/// [`shell_path`], asking the shell again after a failure straight away when
/// `force` is set. Callers wait on one another, so only one shell runs at a time.
fn resolve_shell_path(force: bool) -> Option<String> {
    let mut cached = SHELL_PATH.lock().unwrap_or_else(|e| e.into_inner());
    match &*cached {
        Some(Ok(path)) => return Some(path.clone()),
        Some(Err(failed)) if !force && failed.elapsed() < SHELL_PATH_RETRY_AFTER => return None,
        _ => {}
    }
    let found = login_shell_path();
    *cached = Some(found.clone().ok_or_else(std::time::Instant::now));
    found
}

/// Ask the user's login shell for its PATH.
fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").ok()?;
    // Markers fence the value off from whatever the shell's startup files print.
    let mut child = std::process::Command::new(&shell)
        .args(["-l", "-i", "-c", "printf '<<%s>>' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Read on another thread, so a chatty startup file can't fill the pipe
    // while this one waits.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
        out
    });
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < SHELL_PATH_TIMEOUT => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => {
                eprintln!("shell PATH: {shell} didn't finish in {SHELL_PATH_TIMEOUT:?}; using the app's PATH for now");
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let printed = reader.join().ok()?;
    let printed = String::from_utf8_lossy(&printed);
    let path = printed.rsplit_once("<<")?.1.split_once(">>")?.0;
    (!path.is_empty()).then(|| path.to_string())
}

/// Find an agent's command and the PATH to run it with, looking again for up
/// to [`COMMAND_WAIT`] before saying it's missing. Waits on a thread of its
/// own so the executor running the agent isn't held up.
async fn find_command(command: &str) -> Result<(PathBuf, Option<String>), String> {
    let command = command.to_string();
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut path = shell_path();
        let found = loop {
            if let Some(found) = crate::lsp::which(&command, path.as_deref()) {
                break Ok((found, path));
            }
            if started.elapsed() >= COMMAND_WAIT {
                let searched = path.or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
                break Err(format!("`{command}` wasn't found on PATH ({searched})"));
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
            path = resolve_shell_path(true);
        };
        let _ = tx.send(found);
    });
    rx.await.unwrap_or_else(|_| Err("Couldn't look for the agent's command".to_string()))
}

/// The npx cache folder an `ENOTEMPTY` failure names, as `…/_npx/<hash>`.
/// npm moves a package aside to a folder named from its path before
/// replacing it; an install stopped halfway leaves that folder behind, and
/// every later install of the package fails on it until it's gone.
fn broken_npx_cache(message: &str) -> Option<PathBuf> {
    if !message.contains("ENOTEMPTY") {
        return None;
    }
    let at = message.find("/_npx/")?;
    let start = message[..at].rfind(|c: char| c.is_whitespace() || c == '\'' || c == '"').map_or(0, |i| i + 1);
    let rest = &message[at + "/_npx/".len()..];
    let hash = &rest[..rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len())];
    let dir = PathBuf::from(&message[start..at]).join("_npx").join(hash);
    (!hash.is_empty() && dir.is_absolute()).then_some(dir)
}

/// How much of an agent's stderr is kept, from the end.
const STDERR_TAIL: usize = 16 * 1024;

fn keep_tail(kept: &mut String, line: &str) {
    kept.push_str(line);
    kept.push('\n');
    if kept.len() > STDERR_TAIL {
        let mut cut = kept.len() - STDERR_TAIL;
        while !kept.is_char_boundary(cut) {
            cut += 1;
        }
        kept.drain(..cut);
    }
}

/// The broken npx cache behind a failed start, from the error or the agent's
/// stderr. A process that died can be reported before its stderr is all
/// read, so that is given a moment to arrive.
async fn npx_cache_failure(error: &agent_client_protocol::Error, stderr: &Mutex<String>) -> Option<PathBuf> {
    let error = error.to_string();
    let found = || broken_npx_cache(&error).or_else(|| broken_npx_cache(&stderr.lock().unwrap_or_else(|e| e.into_inner())));
    if !error.contains("transport closed") {
        return found();
    }
    for _ in 0..10 {
        if let Some(dir) = found() {
            return Some(dir);
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
    None
}

/// When each npx cache folder was last cleared, so threads that hit the same
/// broken folder together clear it once; the rest retry, and npm has them
/// wait on the reinstall.
static REPAIRED: Mutex<Vec<(PathBuf, std::time::Instant)>> = Mutex::new(Vec::new());

/// Clear a broken npx cache folder for npx to install afresh. Whether it's
/// worth starting the agent again.
async fn repair_npx_cache(dir: PathBuf) -> bool {
    {
        let mut repaired = REPAIRED.lock().unwrap_or_else(|e| e.into_inner());
        repaired.retain(|(_, at)| at.elapsed() < std::time::Duration::from_secs(120));
        if repaired.iter().any(|(d, _)| *d == dir) {
            return true;
        }
        repaired.push((dir.clone(), std::time::Instant::now()));
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(std::fs::remove_dir_all(&dir).is_ok() || !dir.exists());
    });
    rx.await.unwrap_or(false)
}

/// Work out [`shell_path`] on a background thread.
pub fn warm_shell_path() {
    std::thread::spawn(|| {
        shell_path();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_land_where_the_agent_finds_them() {
        let images = Path::new("/config/images");
        // Pictures the agent takes are attached as images: named by contents in the images folder.
        assert_eq!(upload_path_in(images, "ab12", "IMG_0001.JPG"), Path::new("/config/images/ab12.jpg"));
        assert_eq!(mentioned_images(&format!("@{} hi", upload_path_in(images, "ab12", "x.png").display()), images), [images.join("ab12.png")]);
        // Anything else keeps its name, in a folder of its own; no climbing out.
        assert_eq!(upload_path_in(images, "ab12", "notes.pdf"), Path::new("/config/uploads/ab12/notes.pdf"));
        assert_eq!(upload_path_in(images, "ab12", "../../etc/passwd"), Path::new("/config/uploads/ab12/passwd"));
        assert_eq!(upload_path_in(images, "ab12", ".."), Path::new("/config/uploads/ab12/file"));
        assert_eq!(upload_path_in(images, "ab12", ""), Path::new("/config/uploads/ab12/file"));
    }

    #[test]
    fn the_session_prompt_carries_the_thread_rules() {
        let [claude, codex, _gemini] = AgentSpec::defaults().try_into().unwrap();
        let meta = session_meta(&claude).expect("Claude gets a session prompt");
        let prompt = meta["systemPrompt"]["append"].as_str().unwrap();
        assert!(prompt.contains("only when the user asks for a new thread"), "{prompt}");
        assert!(prompt.contains("do the work yourself"));
        assert!(session_meta(&codex).is_none(), "Codex reads the rules from the tool server's instructions");
    }
    use futures::executor::block_on;

    #[test]
    fn finds_mentioned_images_in_folders_with_spaces() {
        let dir = Path::new("/Users/a/Library/Application Support/Chat/images");
        let text = "look @/Users/a/Library/Application Support/Chat/images/ab12.png and again \
                    @/Users/a/Library/Application Support/Chat/images/ab12.png, then \
                    @/Users/a/Library/Application Support/Chat/images/cd34.jpg. Not @/elsewhere/x.png";
        assert_eq!(super::mentioned_images(text, dir), vec![dir.join("ab12.png"), dir.join("cd34.jpg")]);
    }

    #[test]
    fn dropped_screenshots_are_kept_in_the_images_folder() {
        let root = std::env::temp_dir().join(format!("chat-drop-keep-{}", std::process::id()));
        let (temp, kept, project) = (root.join("T"), root.join("images"), root.join("project"));
        let shot = temp.join("TemporaryItems/NSIRD_screencaptureui_x/Screenshot 2026-12-04 at 11.03.47 AM.png");
        std::fs::create_dir_all(shot.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(&shot, b"\x89PNGshot").unwrap();
        std::fs::write(temp.join("notes.txt"), b"text").unwrap();
        std::fs::write(project.join("hero.png"), b"\x89PNGhero").unwrap();

        let copy = keep_temp_image_in(&shot, &temp, &kept).expect("a screenshot in the temp folder is kept");
        assert_eq!(copy.parent(), Some(kept.as_path()));
        std::fs::remove_file(&shot).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"\x89PNGshot", "the copy outlives the temp file");
        // Sent as a mention of the copy, it goes to the agent as the image itself.
        let text = format!("look @{} please", copy.display());
        assert_eq!(mentioned_images(&text, &kept), vec![copy.clone()]);
        assert!(matches!(image_block(&copy), Some(ContentBlock::Image(_))));

        assert_eq!(keep_temp_image_in(&project.join("hero.png"), &temp, &kept), None, "a project image keeps its path");
        assert_eq!(keep_temp_image_in(&temp.join("notes.txt"), &temp, &kept), None, "only images are copied");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn web_images_are_fetched_once() {
        use sha2::Digest;
        let dir = std::env::temp_dir().join(format!("chat-web-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = "https://x.invalid/a?fmt=jpeg";
        let name = format!("{:x}", sha2::Sha256::digest(url.as_bytes()));
        std::fs::write(dir.join(format!("{}.jpg", &name[..32])), b"jpg").unwrap();
        assert_eq!(fetch_remote_image_in(&dir, &format!("<{url}>")), Some(dir.join(format!("{}.jpg", &name[..32]))), "kept from before");
        assert_eq!(fetch_remote_image_in(&dir, "/tmp/a.png"), None, "not on the web");
        assert_eq!(fetch_remote_image_in(&dir, "https://x.invalid/b.png"), None, "can't be had");
        assert!(!std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "part")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn local_images_are_kept_in_the_images_folder() {
        let root = std::env::temp_dir().join(format!("chat-keep-{}", std::process::id()));
        let (tmp, kept) = (root.join("tmp"), root.join("images"));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("shot.png"), b"\x89PNGshot").unwrap();
        let text = format!(
            "Before:\n\n![before](<{}>)\n\n![gone](/nowhere/x.png) ![remote](https://x.dev/a.png)",
            tmp.join("shot.png").display()
        );
        let out = keep_images_in(&text, &kept).unwrap();
        let copy = std::fs::read_dir(&kept).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(&copy).unwrap(), b"\x89PNGshot");
        assert_eq!(
            out,
            format!("Before:\n\n![before](<{}>)\n\n![gone](/nowhere/x.png) ![remote](https://x.dev/a.png)", copy.display())
        );
        assert_eq!(keep_images_in(&out, &kept), None, "a kept image stays put");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rate_limit_reads_claude_info() {
        let limits = RateLimit::parse(&serde_json::json!({
            "status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.82, "resetsAt": 1_800_000_000
        }));
        let [limit] = limits.as_slice() else { panic!("{limits:?}") };
        assert_eq!(limit.status, LimitStatus::Warning);
        assert_eq!(limit.short_name(), "5h");
        assert_eq!(limit.used.map(|u| u.round()), Some(82.));
        assert_eq!(limit.resets_at, Some(1_800_000_000));

        let weekly = RateLimit::parse(&serde_json::json!({ "status": "rejected", "rateLimitType": "seven_day_opus", "resetsAt": 1_800_000_000_000u64 }));
        let [weekly] = weekly.as_slice() else { panic!("{weekly:?}") };
        assert_eq!((weekly.short_name().as_str(), weekly.long_name().as_str()), ("Opus week", "Opus weekly limit"));
        assert_eq!(weekly.resets_at, Some(1_800_000_000));
        assert!(limit.rank() < weekly.rank());

        assert_eq!(RateLimit::parse(&serde_json::json!({ "status": "allowed" })), vec![]);
    }

    #[test]
    fn rate_limit_reads_every_window() {
        // The usual event: no top-level utilization, the percentages in the windows.
        let limits = RateLimit::parse(&serde_json::json!({
            "status": "allowed", "rateLimitType": "five_hour", "resetsAt": 1_800_000_000,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.42, "resetsAt": 1_800_000_000 },
                "seven_day": { "utilization": 1.05, "resetsAt": 1_800_400_000, "status": "allowed_warning" }
            }
        }));
        let five = limits.iter().find(|l| l.window == "five_hour").unwrap();
        assert_eq!((five.status, five.used.map(|u| u.round())), (LimitStatus::Allowed, Some(42.)));
        let week = limits.iter().find(|l| l.window == "seven_day").unwrap();
        assert_eq!((week.status, week.used.map(|u| u.round()), week.resets_at), (LimitStatus::Warning, Some(105.), Some(1_800_400_000)));
        assert_eq!(limits.len(), 2);
    }

    #[test]
    fn rate_limit_usage_update_becomes_its_own_event() {
        let update: SessionUpdate = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "usage_update", "used": 10, "size": 100,
            "_meta": { "_claude/rateLimit": { "status": "allowed", "rateLimitType": "five_hour", "utilization": 0.1 } }
        }))
        .unwrap();
        assert!(matches!(translate(update), Some(Event::RateLimit(limits)) if limits[0].status == LimitStatus::Allowed));
    }

    #[test]
    fn default_model_shows_the_model_it_runs() {
        let choice = |id: &str, name: &str, detail: Option<&str>| Choice { id: id.into(), name: name.into(), detail: detail.map(Into::into) };
        let mut model = Setting {
            id: "model".into(),
            name: "Model".into(),
            role: Role::Model,
            current: "default".into(),
            choices: vec![choice("default", "Default (recommended)", Some("Opus 5.5")), choice("sonnet", "Sonnet", Some("Fast"))],
        };
        assert_eq!(model.current_name(), "Opus 5.5");
        model.current = "sonnet".into();
        assert_eq!(model.current_name(), "Sonnet");
        let effort = Setting { role: Role::Effort, current: "default".into(), choices: vec![choice("default", "Default", Some("x"))], ..model };
        assert_eq!(effort.current_name(), "Default");
    }

    #[test]
    fn codex_resume_uses_the_saved_model_and_effort_with_existing_config() {
        let picks = vec![
            ("model".into(), "gpt-6.1-sol".into()),
            ("reasoning_effort".into(), "high".into()),
            ("mode".into(), "auto-review".into()),
        ];
        let inherited = OsStr::new(r#"{"model":"gpt-5.6-sol","model_reasoning_effort":"low","approval_policy":"on-request"}"#);
        let config = codex_resume_config(Some(inherited), &picks).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&config).unwrap(),
            serde_json::json!({
                "model": "gpt-6.1-sol",
                "model_reasoning_effort": "high",
                "approval_policy": "on-request",
            }),
        );
        assert!(codex_resume_config(None, &picks[1..]).is_none());
        assert!(codex_resume_config(Some(OsStr::new("invalid JSON")), &picks).is_none());
    }

    /// Drive the stand-in agent through a model switch and a steer during a permission request.
    #[test]
    fn a_signed_out_agent_is_told_apart_with_its_sign_in_command() {
        let [claude, codex, _gemini] = AgentSpec::defaults().try_into().unwrap();
        let refused = || agent_client_protocol::Error::from(ErrorCode::AUTH_REQUIRED);
        let Failure::SignedOut { agent, command } = claude.failure(refused()) else { panic!() };
        assert_eq!((agent.as_str(), command.as_deref()), ("Claude Code", Some("npx -y @agentclientprotocol/claude-agent-acp --cli auth login")));
        assert!(matches!(codex.failure(refused()), Failure::SignedOut { command: Some(c), .. } if c.contains("codex login")));
        let other = AgentSpec::new("Mock", "python3", &["mock-agent.py"]);
        assert_eq!(other.failure(refused()), Failure::SignedOut { agent: "Mock".into(), command: None });
        let broken = agent_client_protocol::Error::from(ErrorCode::INTERNAL_ERROR);
        assert!(matches!(claude.failure(broken), Failure::Other(_)));
    }

    #[test]
    fn reads_claudes_questions_from_a_form() {
        let request: CreateElicitationRequest = serde_json::from_value(serde_json::json!({
            "sessionId": "s", "toolCallId": "t", "mode": "form", "message": "Pick",
            "requestedSchema": { "type": "object", "required": ["question_1"], "properties": {
                "question_0": { "type": "string", "title": "Db", "oneOf": [{ "const": "pg", "title": "Postgres", "description": "SQL" }] },
                "question_0_custom": { "type": "string", "title": "Other", "description": "Type your own" },
                "question_1": { "type": "array", "description": "Which?", "items": { "anyOf": [{ "const": "a", "title": "A" }] } },
                "question_2": { "type": "boolean" },
                "question_3": { "type": "integer" },
            }},
        }))
        .unwrap();
        let questions = questions(request.mode).unwrap();
        let kinds: Vec<_> = questions.iter().map(|q| (q.field.as_str(), &q.kind, q.required)).collect();
        let pg = Pick { value: "pg".into(), label: "Postgres".into(), description: Some("SQL".into()) };
        let a = Pick { value: "a".into(), label: "A".into(), description: None };
        assert_eq!(kinds, [
            ("question_0", &QuestionKind::Single(vec![pg]), false),
            ("question_0_custom", &QuestionKind::Text, false),
            ("question_1", &QuestionKind::Multi(vec![a]), true),
            ("question_2", &QuestionKind::Yes, false),
            ("question_3", &QuestionKind::Number { integer: true }, false),
        ]);
        assert_eq!(questions[1].prompt.as_deref(), Some("Type your own"));
    }

    #[test]
    fn answers_the_mock_agents_question() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(spec, std::env::temp_dir(), Vec::new(), None, Vec::new(), None, None);
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");
        for skip in [false, true] {
            commands.unbounded_send(Command::Prompt("ask me a question".into())).unwrap();
            let mut said = String::new();
            loop {
                match next() {
                    Event::Ask { id, message, questions } => {
                        assert_eq!(message, "Which database?");
                        assert!(matches!(&questions[0].kind, QuestionKind::Single(p) if p.len() == 2));
                        let replies = (!skip).then(|| vec![
                            ("question_0".to_string(), Reply::Text("Redis".into())),
                            ("question_0_custom".to_string(), Reply::Text("for caching".into())),
                        ]);
                        commands.unbounded_send(Command::Reply { id, replies }).unwrap();
                    }
                    Event::Text(t) => said.push_str(&t),
                    Event::TurnEnded(result) => {
                        assert_eq!(result, Ok(Stop::Finished));
                        break;
                    }
                    Event::Closed(why) => panic!("closed: {why:?}"),
                    _ => {}
                }
            }
            let expected = if skip {
                r#"Answer: {"action": "decline"}"#
            } else {
                r#"Answer: {"action": "accept", "content": {"question_0": "Redis", "question_0_custom": "for caching"}}"#
            };
            assert_eq!(said.trim(), expected);
        }
    }

    /// A session started with a mode to run in, sent its prompt at once.
    fn mock_with_mode(mode: &str) -> Option<impl FnMut() -> Event> {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/mock-agent.py");
        std::process::Command::new("python3").arg("--version").output().ok()?;
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let picks = vec![(MODE_PICK.to_owned(), mode.to_owned())];
        let (commands, mut events, run) = connect(spec, std::env::temp_dir(), Vec::new(), None, picks, None, None);
        commands.unbounded_send(Command::Prompt("edit the file".into())).unwrap();
        std::thread::spawn(move || block_on(run));
        // Keep the sender alive with the receiver.
        Some(move || {
            let _ = &commands;
            block_on(events.next()).expect("connection closed early")
        })
    }

    #[test]
    fn the_mode_a_thread_must_run_in_is_set_before_its_first_prompt() {
        let Some(mut next) = mock_with_mode("auto") else { return };
        loop {
            match next() {
                Event::Ready { settings, .. } => assert_eq!(settings.iter().find(|s| s.role == Role::Mode).unwrap().current, "auto"),
                // Mock asks first only in its default mode, "ask".
                Event::Permission { .. } => panic!("the first turn ran in the agent's own default mode"),
                Event::TurnEnded(result) => break assert_eq!(result, Ok(Stop::Finished)),
                Event::Closed(why) => panic!("closed: {why:?}"),
                _ => {}
            }
        }
    }

    #[test]
    fn a_mode_the_agent_lacks_stops_the_session_before_it_runs() {
        let Some(mut next) = mock_with_mode("yolo") else { return };
        loop {
            match next() {
                Event::Ready { .. } | Event::Text(_) | Event::Permission { .. } => panic!("the session ran without its mode"),
                Event::Closed(why) => break assert!(matches!(&why, Some(Failure::Other(m)) if m.contains("doesn't offer mode yolo")), "{why:?}"),
                _ => {}
            }
        }
    }

    #[test]
    fn talks_to_the_mock_agent() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(spec, std::env::temp_dir(), Vec::new(), None, Vec::new(), None, None);
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");

        // Commands can be announced as the session opens, before or after Ready.
        let Event::Ready { agent, settings, history, supports_steering, .. } = (0..10).map(|_| next()).find(|e| !matches!(e, Event::Commands(_))).unwrap()
        else {
            panic!("expected Ready first")
        };
        assert_eq!(history, History::New);
        assert_eq!(agent, "Mock Agent");
        assert!(supports_steering);
        assert_eq!(settings.iter().map(|s| s.role).collect::<Vec<_>>(), [Role::Mode, Role::Model, Role::Effort]);

        commands.unbounded_send(Command::Set { setting: "model".into(), choice: "small".into() }).unwrap();
        // The agent may announce its commands first; the settings reply follows.
        let settings = loop {
            match next() {
                Event::Commands(c) => assert!(c.iter().any(|(name, _)| name == "review")),
                Event::Settings(settings) => break settings,
                other => panic!("expected Settings, got {other:?}"),
            }
        };
        assert_eq!(settings[1].current_name(), "Mock Small");

        commands.unbounded_send(Command::Prompt("hello".into())).unwrap();
        let (mut said, mut edited, mut planned) = (String::new(), false, false);
        let mut permission = None;
        loop {
            match next() {
                Event::Text(t) => said.push_str(&t),
                Event::Permission { id, answers, .. } => {
                    let allow = answers.iter().find(|a| a.allow).unwrap().id.clone();
                    permission = Some((id, allow));
                    commands.unbounded_send(Command::Steer("keep the edit small".into())).unwrap();
                }
                Event::SteerEnded(result) => {
                    assert_eq!(result, Ok(SteerOutcome::Injected));
                    let (id, allow) = permission.take().expect("the turn should still be waiting");
                    commands.unbounded_send(Command::Answer { id, answer: Some(allow) }).unwrap();
                }
                Event::Tool { patch, .. } => edited |= patch.diffs.is_some_and(|d| !d.is_empty()),
                Event::Plan(steps) => planned |= steps.iter().all(|(s, _)| *s == Step::Done),
                Event::TurnEnded(result) => {
                    assert_eq!(result, Ok(Stop::Finished));
                    break;
                }
                Event::Closed(why) => panic!("closed: {why:?}"),
                _ => {}
            }
        }
        assert!(said.contains("Running on `small`"), "{said}");
        assert!(said.contains("Steered: keep the edit small"), "{said}");
        assert!(edited && planned);
        commands.unbounded_send(Command::Steer("arrived late".into())).unwrap();
        assert_eq!(next(), Event::SteerEnded(Ok(SteerOutcome::PromptRequired)));

        commands.unbounded_send(Command::Prompt("sign in".into())).unwrap();
        assert_eq!(next(), Event::TurnEnded(Err(Failure::SignedOut { agent: "Mock".into(), command: None })));
    }

    #[test]
    fn finds_the_broken_npx_cache_in_an_enotempty_failure() {
        let message = r#"Internal error: "Process exited with exit status: 190: npm error code ENOTEMPTY\nnpm error syscall rename\nnpm error path /Users/me/.npm/_npx/d820eb7d96bc2600/node_modules/@anthropic-ai/claude-agent-sdk-darwin-arm64\nnpm error dest /Users/me/.npm/_npx/d820eb7d96bc2600/node_modules/@anthropic-ai/.claude-agent-sdk-darwin-arm64-uUso6wUG\nnpm error errno -66""#;
        assert_eq!(broken_npx_cache(message), Some(PathBuf::from("/Users/me/.npm/_npx/d820eb7d96bc2600")));
        let quoted = "ENOTEMPTY: directory not empty, rename '/tmp/c/_npx/ab12/node_modules/x' -> '/tmp/c/_npx/ab12/node_modules/.x-1'";
        assert_eq!(broken_npx_cache(quoted), Some(PathBuf::from("/tmp/c/_npx/ab12")));
        assert_eq!(broken_npx_cache("npm error code E404 /Users/me/.npm/_npx/d820/node_modules"), None);
        assert_eq!(broken_npx_cache("ENOTEMPTY rename npm/_npx/d820/node_modules"), None);
        assert_eq!(broken_npx_cache("ENOTEMPTY /Users/me/.npm/_npx//node_modules"), None);
    }

    /// An agent whose npx cache is broken is started again once it's cleared.
    #[test]
    fn starts_again_after_clearing_a_broken_npx_cache() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("chat-npx-{}", std::process::id()));
        let cache = root.join("_npx").join("ab12cd");
        std::fs::create_dir_all(cache.join("node_modules/.pkg-x1")).unwrap();
        // Fails the way npx does while the broken folder is there.
        let launch = format!(
            "if [ -d '{c}' ]; then echo \"npm error code ENOTEMPTY\" >&2; echo \"npm error path {c}/node_modules/pkg\" >&2; exit 190; fi; exec python3 '{script}'",
            c = cache.display()
        );
        let spec = AgentSpec::new("Mock", "/bin/sh", &["-c", &launch]);
        let (_commands, mut events, run) = connect(spec, std::env::temp_dir(), Vec::new(), None, Vec::new(), None, None);
        std::thread::spawn(move || block_on(run));
        let ready = (0..10).map(|_| block_on(events.next()).expect("connection closed early")).find(|e| !matches!(e, Event::Commands(_)));
        assert!(matches!(ready, Some(Event::Ready { .. })), "{ready:?}");
        assert!(!cache.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Reopening a session keeps it, and its replay never reaches the thread.
    #[test]
    fn reopens_a_session_without_its_replay() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(spec, std::env::temp_dir(), Vec::new(), Some("mock-7".into()), Vec::new(), None, None);
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");
        let Event::Ready { session, history, .. } = (0..10).map(|_| next()).find(|e| !matches!(e, Event::Commands(_))).unwrap()
        else {
            panic!("expected Ready first, with the replay dropped")
        };
        assert_eq!((session.as_str(), history), ("mock-7", History::Kept));
        commands.unbounded_send(Command::Prompt("explain".into())).unwrap();
        loop {
            match next() {
                Event::Text(t) => assert!(!t.contains("REPLAYED"), "replay leaked: {t}"),
                Event::TurnEnded(_) => break,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod subagent_tests {
    use super::*;

    fn update(json: serde_json::Value) -> Option<Event> {
        translate(serde_json::from_value::<SessionUpdate>(json).unwrap())
    }

    #[test]
    fn subagent_updates_are_filed_under_their_call() {
        // The Agent call itself, as Claude's adapter announces it.
        let Some(Event::Tool { id, patch }) = update(serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "toolu_agent", "title": "Find the parser", "kind": "think", "status": "pending",
            "rawInput": { "description": "Find the parser", "subagent_type": "Explore", "prompt": "Where is it?" },
            "_meta": { "claudeCode": { "toolName": "Agent" } }
        })) else { panic!() };
        assert_eq!(id, "toolu_agent");
        assert_eq!(patch.subagent, Some(SubagentInput { kind: Some("Explore".into()), prompt: Some("Where is it?".into()) }));

        let sub = update(serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "toolu_read", "title": "Read md.rs", "kind": "read", "status": "pending",
            "_meta": { "claudeCode": { "toolName": "Read", "parentToolUseId": "toolu_agent" } }
        }));
        let Some(Event::Sub { parent, event }) = sub else { panic!("{sub:?}") };
        assert_eq!(parent, "toolu_agent");
        assert!(matches!(*event, Event::Tool { ref id, ref patch } if id == "toolu_read" && patch.subagent.is_none()));

        let said = update(serde_json::json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Found it." },
            "_meta": { "claudeCode": { "parentToolUseId": "toolu_agent" } }
        }));
        assert_eq!(said, Some(Event::Sub { parent: "toolu_agent".into(), event: Box::new(Event::Text("Found it.".into())) }));

        // The main agent's own prose is untouched.
        let main = update(serde_json::json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Hi" } }));
        assert_eq!(main, Some(Event::Text("Hi".into())));
    }
}
