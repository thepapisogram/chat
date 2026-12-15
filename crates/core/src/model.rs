//! Projects, threads and what a thread has gathered from its agent. A thread is
//! a fold over the agent's events; every panel reads from it.
use crate::agent::{Answer, Command, Question, QuestionKind, Reply, Event, Failure, FileDiff, History, Kind, Role, Setting, Status, SteerOutcome, Step, Stop, Tokens, TurnUsage};
use serde::{Deserialize, Serialize};
use futures::channel::mpsc::UnboundedSender;
use gpui::{SharedString, Task};
use std::{collections::VecDeque, path::{Path, PathBuf}};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadState {
    /// Nothing asked yet, or the last turn was stopped.
    Idle,
    Running,
    /// The agent is waiting on a permission answer or on its questions.
    Waiting,
    Done,
    Failed,
}
impl ThreadState {
    pub fn busy(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }
}

#[derive(Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub status: Status,
    pub diffs: Vec<FileDiff>,
    pub output: String,
    /// Files the call read or touched.
    #[serde(default)]
    pub locations: Vec<PathBuf>,
    /// The subagent the call started, with what it has said and done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<Subagent>,
}

/// A subagent's own transcript: its prose, thinking and tool calls, kept apart
/// from the thread's so parallel subagents don't interleave there.
#[derive(Default, Serialize, Deserialize)]
pub struct Subagent {
    /// The kind of agent, e.g. `Explore`, when the call named one.
    pub kind: Option<String>,
    pub prompt: Option<String>,
    pub blocks: Vec<Block>,
}

impl ToolCall {
    /// A subagent call still at work: the call itself, or one of the subagent's
    /// own, which go on after the call returns when it runs in the background.
    pub fn working(&self) -> bool {
        let busy = |s: Status| matches!(s, Status::Pending | Status::Running);
        busy(self.status) || self.subagent.as_ref().is_some_and(|sub| tools(&sub.blocks).iter().any(|t| busy(t.status)))
    }
    fn new(id: String) -> Self {
        Self {
            id,
            title: String::new(),
            kind: Kind::Other,
            status: Status::Pending,
            diffs: Vec::new(),
            output: String::new(),
            locations: Vec::new(),
            subagent: None,
        }
    }
}

/// Every tool call in `blocks`, a subagent's calls right after the call that started it.
pub fn tools(blocks: &[Block]) -> Vec<&ToolCall> {
    let mut out = Vec::new();
    fn walk<'a>(blocks: &'a [Block], out: &mut Vec<&'a ToolCall>) {
        for block in blocks {
            if let Block::Tool(t) = block {
                out.push(t);
                if let Some(sub) = &t.subagent {
                    walk(&sub.blocks, out);
                }
            }
        }
    }
    walk(blocks, &mut out);
    out
}

/// The tool call `id` in `blocks` or in any subagent's, latest first.
fn find_tool<'a>(blocks: &'a mut [Block], id: &str) -> Option<&'a mut ToolCall> {
    for block in blocks.iter_mut().rev() {
        if let Block::Tool(t) = block {
            if t.id == id {
                return Some(t);
            }
            if let Some(found) = t.subagent.as_mut().and_then(|sub| find_tool(&mut sub.blocks, id)) {
                return Some(found);
            }
        }
    }
    None
}

/// The tool call `id` in the thread or one of its subagents, latest first.
pub fn find_subagent<'a>(blocks: &'a [Block], id: &str) -> Option<&'a ToolCall> {
    tools(blocks).into_iter().rev().find(|t| t.id == id && t.subagent.is_some())
}

/// Fold a piece of prose, thinking or a tool call into `blocks`. Tool ids are
/// matched only from `start`, where ids are known to be unique.
fn apply_activity(blocks: &mut Vec<Block>, start: usize, event: Event) {
    match event {
        Event::Text(text) => match blocks.last_mut() {
            Some(Block::Text(existing)) => existing.push_str(&text),
            _ => blocks.push(Block::Text(text)),
        },
        Event::Thought(text) => match blocks.last_mut() {
            Some(Block::Thought(existing)) => existing.push_str(&text),
            _ => blocks.push(Block::Thought(text)),
        },
        Event::Tool { id, patch } => {
            let start = start.min(blocks.len());
            let at = blocks[start..].iter().rposition(|b| matches!(b, Block::Tool(t) if t.id == id)).map(|i| i + start);
            let at = at.unwrap_or_else(|| {
                blocks.push(Block::Tool(ToolCall::new(id)));
                blocks.len() - 1
            });
            let Block::Tool(tool) = &mut blocks[at] else { unreachable!() };
            if let Some(title) = patch.title {
                tool.title = title;
            }
            if let Some(kind) = patch.kind {
                tool.kind = kind;
            }
            if let Some(status) = patch.status {
                tool.status = status;
            }
            if let Some(diffs) = patch.diffs {
                tool.diffs = diffs;
            }
            if let Some(output) = patch.output {
                tool.output = output;
            }
            if let Some(locations) = patch.locations {
                tool.locations = locations;
            }
            if let Some(input) = patch.subagent {
                let sub = tool.subagent.get_or_insert_with(Default::default);
                sub.kind = input.kind.or(sub.kind.take());
                sub.prompt = input.prompt.or(sub.prompt.take());
            }
        }
        _ => {}
    }
}

/// A turn that ends leaves no tool call running, a subagent's included.
fn settle(blocks: &mut [Block]) {
    for block in blocks {
        if let Block::Tool(t) = block {
            if matches!(t.status, Status::Pending | Status::Running) {
                t.status = Status::Failed;
            }
            if let Some(sub) = &mut t.subagent {
                settle(&mut sub.blocks);
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Permission {
    pub id: u64,
    pub title: String,
    pub answers: Vec<Answer>,
    /// The answer given, by name; `None` while the agent waits.
    pub chosen: Option<String>,
    /// The tool call it's about, by id.
    #[serde(default)]
    pub tool: String,
}

impl Permission {
    /// Whether the answer given let the call go ahead; `None` while waiting or dismissed.
    pub fn allowed(&self) -> Option<bool> {
        let chosen = self.chosen.as_ref()?;
        self.answers.iter().find(|a| &a.name == chosen).map(|a| a.allow)
    }
}

/// One finished turn, as the dashboard counts it. Kept on the thread until the
/// next save writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnRecord {
    pub started_at: i64,
    pub ended_at: i64,
    pub tokens: Tokens,
    /// By model, when the agent says; else all under the thread's model.
    pub models: Vec<(String, Tokens)>,
    pub cost: f64,
    pub currency: Option<String>,
    /// Tool calls by kind: (kind, calls, denied).
    pub tools: Vec<(String, u32, u32)>,
    pub adds: u64,
    pub dels: u64,
    pub files: u64,
    pub allowed: u32,
    pub denied: u32,
    /// How it ended: `finished`, `cancelled`, `refused`, `limit`, `failed`, `interrupted`.
    pub stop: &'static str,
    /// Rebuilt from a thread saved before turns were counted: no tokens, and
    /// a share of the thread's cost rather than the turn's own.
    pub rebuilt: bool,
}

/// Count what a turn's blocks did into `record`: tool calls by kind, the
/// lines and files its finished edits changed, and permission answers.
pub fn tally(turn: &[Block], record: &mut TurnRecord) {
    // A subagent's calls count with the turn that started it.
    let calls = tools(turn);
    let kind_of = |id: &str| calls.iter().find(|t| t.id == id).map(|t| t.kind);
    let mut bump = |name: &str, calls: u32, denied: u32| match record.tools.iter_mut().find(|t| t.0 == name) {
        Some(t) => {
            t.1 += calls;
            t.2 += denied;
        }
        None => record.tools.push((name.to_string(), calls, denied)),
    };
    let (mut adds, mut dels, mut allowed, mut denied) = (0, 0, 0, 0);
    let mut files: Vec<&Path> = Vec::new();
    for t in &calls {
        bump(kind_name(t.kind), 1, 0);
        if t.status == Status::Done {
            for d in &t.diffs {
                let (a, r) = count(d.old.as_deref().unwrap_or(""), &d.new);
                adds += a as u64;
                dels += r as u64;
                if !files.contains(&d.path.as_path()) {
                    files.push(&d.path);
                }
            }
        }
    }
    for block in turn {
        match block {
            Block::Permission(p) => match p.allowed() {
                Some(true) => allowed += 1,
                Some(false) => {
                    denied += 1;
                    // Permissions saved before they named their call can't say which tool.
                    if let Some(kind) = kind_of(&p.tool) {
                        bump(kind_name(kind), 0, 1);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }
    record.tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    record.adds += adds;
    record.dels += dels;
    record.files += files.len() as u64;
    record.allowed += allowed;
    record.denied += denied;
}

/// How a tool call's kind is named in stats.
pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Read => "Read",
        Kind::Edit => "Edit",
        Kind::Delete => "Delete",
        Kind::Move => "Move",
        Kind::Search => "Search",
        Kind::Execute => "Run",
        Kind::Think => "Think",
        Kind::Fetch => "Fetch",
        Kind::Other => "Other",
    }
}

/// Questions the agent asked, with what's been picked so far.
#[derive(Serialize, Deserialize)]
pub struct Ask {
    pub id: u64,
    pub message: String,
    pub questions: Vec<Question>,
    /// What's picked so far, by field; text fields are read from their inputs.
    pub picks: std::collections::BTreeMap<String, Vec<String>>,
    /// `None` while the agent waits.
    pub outcome: Option<AskOutcome>,
}

#[derive(Serialize, Deserialize)]
pub enum AskOutcome {
    /// Each answered question, by its label, and the answer as shown.
    Answered(Vec<(String, String)>),
    Skipped,
    Dismissed,
}

impl Ask {
    /// How a question is named in its answer: its label, else its prompt, else its key.
    pub fn label(question: &Question) -> String {
        question.title.clone().or_else(|| question.prompt.clone()).unwrap_or_else(|| question.field.clone())
    }
    /// Tap a choice: picks it for a one-of question (tapping it again clears
    /// it), toggles it for a many-of one.
    pub fn toggle(&mut self, field: &str, value: &str) {
        let Some(question) = self.questions.iter().find(|q| q.field == field) else { return };
        let picks = self.picks.entry(field.to_string()).or_default();
        let had = picks.iter().any(|p| p == value);
        match question.kind {
            QuestionKind::Multi(_) => {
                if had {
                    picks.retain(|p| p != value);
                } else {
                    picks.push(value.to_string());
                }
            }
            _ => {
                picks.clear();
                if !had {
                    picks.push(value.to_string());
                }
            }
        }
    }
    /// The replies to send, given what's typed in each text field; `Err`
    /// names a required question left blank or a number that isn't one.
    pub fn replies(&self, typed: impl Fn(&str) -> String) -> Result<Vec<(String, Reply)>, String> {
        let mut replies = Vec::new();
        for q in &self.questions {
            let picks = self.picks.get(&q.field).cloned().unwrap_or_default();
            let reply = match &q.kind {
                QuestionKind::Single(_) => picks.into_iter().next().map(Reply::Text),
                QuestionKind::Multi(_) => (!picks.is_empty()).then_some(Reply::Picks(picks)),
                QuestionKind::Yes => picks.first().map(|p| Reply::Yes(p == "true")),
                QuestionKind::Text => Some(typed(&q.field).trim().to_string()).filter(|t| !t.is_empty()).map(Reply::Text),
                QuestionKind::Number { integer } => {
                    let text = typed(&q.field).trim().to_string();
                    if text.is_empty() {
                        None
                    } else if *integer {
                        Some(Reply::Integer(text.parse().map_err(|_| format!("{} needs a whole number", Self::label(q)))?))
                    } else {
                        Some(Reply::Number(text.parse().map_err(|_| format!("{} needs a number", Self::label(q)))?))
                    }
                }
            };
            match reply {
                Some(reply) => replies.push((q.field.clone(), reply)),
                None if q.required => return Err(format!("{} needs an answer", Self::label(q))),
                None => {}
            }
        }
        Ok(replies)
    }
    /// The answers as they read in the transcript once sent.
    pub fn shown(&self, replies: &[(String, Reply)]) -> Vec<(String, String)> {
        replies
            .iter()
            .filter_map(|(field, reply)| {
                let q = self.questions.iter().find(|q| &q.field == field)?;
                let name = |v: &String| match &q.kind {
                    QuestionKind::Single(c) | QuestionKind::Multi(c) => c.iter().find(|c| &c.value == v).map_or(v.clone(), |c| c.label.clone()),
                    _ => v.clone(),
                };
                let text = match reply {
                    Reply::Text(t) => name(t),
                    Reply::Picks(p) => p.iter().map(name).collect::<Vec<_>>().join(", "),
                    Reply::Yes(y) => if *y { "Yes" } else { "No" }.into(),
                    Reply::Integer(n) => n.to_string(),
                    Reply::Number(n) => n.to_string(),
                };
                Some((Self::label(q), text))
            })
            .collect()
    }
}

/// Milliseconds since the Unix epoch, by the wall clock.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What the user sent, and when. Threads saved before messages carried a time
/// stored just the text, so either form reads back.
#[derive(Serialize, Deserialize)]
#[serde(from = "SavedMessage")]
pub struct Message {
    pub text: SharedString,
    /// `None` for messages from before times were kept.
    pub at: Option<i64>,
    /// Who sent it: the person, or another thread's agent. Messages saved
    /// before senders were kept came from the person.
    #[serde(default)]
    pub from: Sender,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedMessage {
    Text(SharedString),
    Timed { text: SharedString, at: Option<i64>, #[serde(default)] from: Sender },
}

impl From<SavedMessage> for Message {
    fn from(saved: SavedMessage) -> Self {
        match saved {
            SavedMessage::Text(text) => Self { text, at: None, from: Sender::Person },
            SavedMessage::Timed { text, at, from } => Self { text, at, from },
        }
    }
}

impl Message {
    pub fn now(text: impl Into<SharedString>) -> Self {
        Self::from_now(Sender::Person, text)
    }
    pub fn from_now(from: Sender, text: impl Into<SharedString>) -> Self {
        Self { text: text.into(), at: Some(now_ms()), from }
    }
}

/// Who a message came from. A thread's agent can message another thread
/// (`thread_send`, `delegate_task`), and Chat itself writes the message that
/// brings a child's result back to its parent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sender {
    #[default]
    Person,
    Chat,
    /// Another thread's agent, by the thread's saved id and its title then.
    Thread { id: i64, title: String },
}

/// The first line of a message from another thread, so the agent reading it
/// knows the person didn't write it.
pub fn sender_line(id: i64, title: &str) -> String {
    format!("[Chat: the agent in thread \"{title}\" ({id}) sent this message, not the user.]")
}

/// How a thread's last turn ended, kept so what's reported back to a thread
/// that asked for the work can say so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnOutcome {
    Finished,
    Refused,
    OutOfTokens,
    Stopped,
    Failed(String),
}

/// Notices that mark a turn cut off before the agent finished.
const STOPPED: &str = "Stopped";
const INTERRUPTED: &str = "Interrupted when Chat closed.";

#[derive(Serialize, Deserialize)]
pub enum Block {
    User(Message),
    /// Agent prose, grown chunk by chunk.
    Text(String),
    Thought(String),
    Tool(ToolCall),
    Permission(Permission),
    Ask(Ask),
    /// Something the app has to say: a stop, a failure.
    Notice(String),
    /// The agent isn't signed in, with the command that signs it in when there is one.
    SignIn { agent: String, command: Option<String> },
    /// The close of an agent turn: when it ended and how long the agent worked.
    TurnEnded { at: i64, worked_ms: u64 },
    /// The thread moved to another agent. `brief` is the digest of everything
    /// above, sent ahead of the next message so the new agent can pick up.
    Handoff { from: String, to: String, at: i64, brief: String },
}

/// The live connection behind a thread. Dropping it stops the agent process.
pub struct Session {
    pub commands: UnboundedSender<Command>,
    pub _driver: Task<()>,
    pub _listener: Task<()>,
}

pub struct Thread {
    pub id: usize,
    pub title: SharedString,
    pub state: ThreadState,
    /// Finished while not being looked at, and not opened since.
    pub unread: bool,
    pub blocks: Vec<Block>,
    /// Index into the configured agents.
    pub agent: usize,
    pub session: Option<Session>,
    /// The session has opened; until then prompts wait in the channel.
    pub ready: bool,
    pub supports_steering: bool,
    /// Model, effort, mode: whatever the agent lets the user change mid-thread.
    pub settings: Vec<Setting>,
    pub plan: Vec<(Step, String)>,
    /// Context window use in tokens: used, size.
    pub usage: Option<(u64, u64)>,
    /// What the session has cost so far, and in what currency, when the agent says.
    pub cost: Option<(f64, String)>,
    /// The slash commands the agent offers: name and description.
    pub commands: Vec<(String, String)>,
    /// Why the connection is down, when it wasn't closed on purpose. Kept apart
    /// from the transcript: it is about the session, not the conversation.
    pub problem: Option<String>,
    /// The agent's id for this thread's session, to reopen it after a restart.
    pub session_id: Option<String>,
    /// Setting choices (id, value) to put back once a reopened session is ready,
    /// so a thread keeps the model it was switched to.
    pub picks: Vec<(String, String)>,
    /// Worktrees the agent said it works in, by the project folder each belongs to.
    pub worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    /// What each setting was when the session opened: the agent's defaults.
    pub defaults: Vec<(String, String)>,
    /// Index of the current turn's first block. Steering adds user blocks
    /// inside the turn, so the last user block no longer marks its start.
    turn_start: usize,
    /// When the running turn began, to tell how long it worked once it ends.
    /// Saved, so a turn cut off by quitting can still say how long it ran.
    pub turn_began: Option<i64>,
    /// When the first message was sent, in ms since the epoch. Saved, so the
    /// list can sort without reading the transcript.
    pub created_at: Option<i64>,
    /// When a message was last sent or a turn last ended. Saved, like `created_at`.
    pub active_at: Option<i64>,
    /// Its row in the database, once saved.
    pub stored: Option<i64>,
    /// Saved, but its blocks not read back yet: they're read when it's opened.
    pub unloaded: bool,
    /// A hash of each block as last saved, so a save writes only what changed.
    pub saved: Vec<u64>,
    /// One steer awaits a reply before the next follow-up can be dispatched.
    pending_steer: Option<(usize, QueuedMessage)>,
    pub queued: VecDeque<QueuedMessage>,
    /// What the running turn has spent so far, as the agent reports it.
    turn_spent: Option<TurnUsage>,
    turn_cost: f64,
    /// Finished turns not yet saved to the stats.
    pub finished: Vec<TurnRecord>,
    /// The thread that handed this one its task (`delegate_task`), by saved id,
    /// and the top of that chain. `None` for threads the person started.
    pub parent: Option<i64>,
    pub root: Option<i64>,
    /// A child left out of the sidebar; it opens from its card in the parent.
    pub hidden: bool,
    /// The permission mode it last reported, saved so it can be ranked while
    /// its session is stopped.
    pub last_mode: Option<String>,
    /// How the last turn ended.
    pub last_outcome: Option<TurnOutcome>,
    /// Who sent the messages the running turn answers: the first that started
    /// it, then any steered in. What it ends with is owed to each thread here.
    pub turn_senders: Vec<Sender>,
}

#[derive(Serialize, Deserialize)]
pub struct QueuedMessage {
    pub shown: SharedString,
    prompt: String,
    steer: bool,
    #[serde(default)]
    pub from: Sender,
}

/// A file's net change across a thread: its text before the first edit and after the last.
pub struct Change {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
    pub adds: usize,
    pub dels: usize,
}

impl Thread {
    pub fn new(id: usize, agent: usize) -> Self {
        Self {
            id,
            title: "New thread".into(),
            state: ThreadState::Idle,
            unread: false,
            blocks: Vec::new(),
            agent,
            session: None,
            ready: false,
            supports_steering: false,
            settings: Vec::new(),
            plan: Vec::new(),
            usage: None,
            cost: None,
            commands: Vec::new(),
            problem: None,
            session_id: None,
            picks: Vec::new(),
            worktrees: Default::default(),
            defaults: Vec::new(),
            turn_start: 0,
            turn_began: None,
            created_at: None,
            active_at: None,
            stored: None,
            unloaded: false,
            saved: Vec::new(),
            pending_steer: None,
            queued: VecDeque::new(),
            turn_spent: None,
            turn_cost: 0.,
            finished: Vec::new(),
            parent: None,
            root: None,
            hidden: false,
            last_mode: None,
            last_outcome: None,
            turn_senders: Vec::new(),
        }
    }
    pub fn send(&self, command: Command) {
        if let Some(session) = &self.session {
            let _ = session.commands.unbounded_send(command);
        }
    }
    /// Nothing said in it yet: a new thread. One saved but not read back
    /// has blocks, they just aren't here.
    pub fn is_blank(&self) -> bool {
        !self.unloaded && self.blocks.is_empty()
    }
    pub fn notice(&mut self, text: impl Into<String>) {
        self.blocks.push(Block::Notice(text.into()));
    }
    #[cfg(test)]
    fn prompt(&mut self, shown: impl Into<SharedString>, prompt: String) {
        self.prompt_from(Sender::Person, shown, prompt);
    }
    fn prompt_from(&mut self, from: Sender, shown: impl Into<SharedString>, mut prompt: String) {
        if let Some(brief) = self.pending_brief() {
            prompt = format!("{brief}\n\n{prompt}");
        }
        if let Sender::Thread { id, title } = &from {
            prompt = format!("{}\n\n{prompt}", sender_line(*id, title));
        }
        self.turn_start = self.blocks.len();
        self.turn_senders = vec![from.clone()];
        self.blocks.push(Block::User(Message::from_now(from, shown)));
        self.turn_began = Some(now_ms());
        self.mark_active(now_ms());
        self.state = ThreadState::Running;
        self.send(Command::Prompt(prompt));
    }

    pub fn is_active(&self) -> bool {
        self.state.busy() || self.pending_steer.is_some()
    }

    /// Move a started thread to another agent. Its session holds the
    /// conversation and doesn't travel, so the new agent starts a fresh one
    /// and is sent a digest of the turns so far with the next message.
    /// `picks` are the model and effort the new agent should start on.
    pub fn hand_off(&mut self, agent: usize, from: &str, to: &str, picks: Vec<(String, String)>) {
        let brief = brief(&self.blocks, &self.plan, from, to);
        self.blocks.push(Block::Handoff { from: from.into(), to: to.into(), at: now_ms(), brief });
        self.agent = agent;
        // The old session and its choices mean nothing to the new agent.
        self.session_id = None;
        self.settings.clear();
        self.defaults.clear();
        self.commands.clear();
        self.picks = picks;
        self.usage = None;
        self.cost = None;
        self.problem = None;
        if self.state == ThreadState::Failed {
            self.state = ThreadState::Idle;
        }
        self.turn_start = self.blocks.len();
    }

    /// Take back the last message the person sent, and everything after it, so
    /// it can be edited and sent again. The agent's session still holds the
    /// turns being dropped and can't forget them, so it starts a fresh one and
    /// is sent a digest of what stays. Returns the message's text; `None` while
    /// a turn runs or when the person has said nothing.
    pub fn rewind_last_prompt(&mut self, agent: &str) -> Option<String> {
        if self.is_active() || !self.queued.is_empty() {
            return None;
        }
        let at = self.blocks.iter().rposition(|b| matches!(b, Block::User(m) if matches!(m.from, Sender::Person)))?;
        let Block::User(message) = &self.blocks[at] else { return None };
        let text = message.text.to_string();
        let picks = self.current_picks();
        self.blocks.truncate(at);
        if self.blocks.is_empty() {
            self.session_id = None;
            self.settings.clear();
            self.defaults.clear();
            self.commands.clear();
            self.picks = picks;
            self.usage = None;
            self.cost = None;
            self.problem = None;
            if self.state == ThreadState::Failed {
                self.state = ThreadState::Idle;
            }
            self.turn_start = 0;
        } else {
            self.hand_off(self.agent, agent, agent, picks);
        }
        Some(text)
    }

    /// The digest of the latest handoff, while nothing has been said since.
    fn pending_brief(&self) -> Option<&str> {
        for block in self.blocks.iter().rev() {
            match block {
                Block::User(_) => return None,
                Block::Handoff { brief, .. } => return Some(brief),
                _ => {}
            }
        }
        None
    }

    /// The last turn was cut off, by quitting or by a stop, and nothing has
    /// been said since: the thread can be picked up where it left off.
    pub fn interrupted(&self) -> bool {
        !self.is_active()
            && self.queued.is_empty()
            && self
                .blocks
                .iter()
                .rev()
                .find(|b| !matches!(b, Block::TurnEnded { .. }))
                .is_some_and(|b| matches!(b, Block::Notice(n) if n == STOPPED || n == INTERRUPTED))
    }

    pub fn submit(&mut self, shown: impl Into<SharedString>, prompt: String, steer: bool) {
        self.submit_from(Sender::Person, shown, prompt, steer);
    }
    /// Send what's queued, now that nothing runs (as when Chat reopens).
    pub fn send_queued(&mut self) {
        if !self.state.busy() {
            self.advance_follow_ups();
        }
    }
    /// Send a message on behalf of `from`, queued behind a running turn (or
    /// steered into it when asked and the agent can).
    pub fn submit_from(&mut self, from: Sender, shown: impl Into<SharedString>, prompt: String, steer: bool) {
        self.queued.push_back(QueuedMessage { shown: shown.into(), prompt, steer, from });
        self.advance_follow_ups();
    }

    fn advance_follow_ups(&mut self) {
        if self.pending_steer.is_some() {
            return;
        }
        let busy = self.state.busy();
        let can_steer = self.ready && self.supports_steering
            && self.queued.front().is_some_and(|message| message.steer);
        if busy && !can_steer {
            return;
        }
        let Some(message) = self.queued.pop_front() else { return };
        if busy {
            let index = self.blocks.len();
            self.blocks.push(Block::User(Message::from_now(message.from.clone(), message.shown.clone())));
            self.mark_active(now_ms());
            let steer = match &message.from {
                Sender::Thread { id, title } => format!("{}\n\n{}", sender_line(*id, title), message.prompt),
                _ => message.prompt.clone(),
            };
            if !self.turn_senders.contains(&message.from) {
                self.turn_senders.push(message.from.clone());
            }
            self.send(Command::Steer(steer));
            self.pending_steer = Some((index, message));
        } else {
            self.prompt_from(message.from, message.shown, message.prompt);
        }
    }
    /// Unanswered permission requests can't be answered once a turn is over.
    fn dismiss_permissions(&mut self) {
        for block in &mut self.blocks {
            if let Block::Permission(p) = block
                && p.chosen.is_none()
            {
                p.chosen = Some("Dismissed".into());
            }
            if let Block::Ask(a) = block
                && a.outcome.is_none()
            {
                a.outcome = Some(AskOutcome::Dismissed);
            }
        }
    }
    /// Whether a permission or a question still waits on the user.
    pub fn awaiting_user(&self) -> bool {
        self.blocks.iter().any(|b| match b {
            Block::Permission(p) => p.chosen.is_none(),
            Block::Ask(a) => a.outcome.is_none(),
            _ => false,
        })
    }
    /// What a notification says of the turn that just ended: why it stopped
    /// when it didn't finish, else the start of the agent's last reply.
    pub fn ending_summary(&self) -> String {
        let turn = self.blocks.get(self.turn_start..).unwrap_or_default();
        let last = turn.iter().rev().find_map(|b| match b {
            Block::Text(text) if !text.trim().is_empty() => Some(Ok(text.as_str())),
            Block::Notice(notice) => Some(Err(notice.as_str())),
            Block::SignIn { .. } => Some(Err("The agent needs signing in.")),
            _ => None,
        });
        let failed = self.state == ThreadState::Failed;
        match (last, failed) {
            (Some(Ok(text)), false) => crate::notify::excerpt(text),
            (Some(Err(notice)), _) => crate::notify::excerpt(notice),
            _ if failed => self.problem.as_deref().map_or("Failed".into(), |p| crate::notify::excerpt(p)),
            _ => "Finished".into(),
        }
    }
    /// Close the running turn with when it ended and how long it took.
    fn stamp_turn(&mut self) {
        self.stamp_turn_at(now_ms());
    }
    fn stamp_turn_at(&mut self, at: i64) {
        if let Some(began) = self.turn_began.take() {
            self.blocks.push(Block::TurnEnded { at, worked_ms: (at - began).max(0) as u64 });
            self.mark_active(at);
        }
    }
    /// Copy the local images this turn's replies show into the images folder,
    /// so ones left in temporary places still show once those are cleared.
    fn keep_images(&mut self) {
        let start = self.turn_start.min(self.blocks.len());
        for block in &mut self.blocks[start..] {
            if let Block::Text(text) = block
                && let Some(kept) = crate::agent::keep_images(text)
            {
                *text = kept;
            }
        }
    }
    /// Note the running turn among the finished ones, with what it spent and
    /// did. Called before `stamp_turn`, while it still knows when it began.
    fn record_turn(&mut self, stop: &'static str, at: i64) {
        let Some(started_at) = self.turn_began else { return };
        let spent = self.turn_spent.take().unwrap_or_default();
        let start = self.turn_start.min(self.blocks.len());
        let mut record = TurnRecord::default();
        tally(&self.blocks[start..], &mut record);
        let mut models = spent.models;
        if models.is_empty() && spent.tokens.total() > 0 {
            let model = self.settings.iter().find(|s| s.role == Role::Model).map(|s| s.current_name().to_string());
            models.push((model.unwrap_or_else(|| "Unknown".into()), spent.tokens));
        }
        self.finished.push(TurnRecord {
            started_at,
            ended_at: at,
            tokens: spent.tokens,
            models,
            cost: std::mem::take(&mut self.turn_cost),
            currency: self.cost.as_ref().map(|c| c.1.clone()),
            stop,
            ..record
        });
    }
    /// A turn that ends leaves no tool call running.
    fn settle_tools(&mut self) {
        settle(&mut self.blocks);
    }
    fn settle_tools_in_subagents(&mut self) {
        for block in &mut self.blocks {
            if let Block::Tool(ToolCall { subagent: Some(sub), .. }) = block {
                settle(&mut sub.blocks);
            }
        }
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Ready { settings, session, history, supports_steering, .. } => {
                self.ready = true;
                self.supports_steering = supports_steering;
                self.defaults = settings.iter().map(|s| (s.id.clone(), s.current.clone())).collect();
                self.settings = settings;
                self.session_id = Some(session);
                if history == History::Lost && !self.blocks.is_empty() {
                    self.notice("The agent couldn't reopen this thread's earlier session, so it doesn't remember the turns above.");
                }
                // Put back what the thread was switched to before it was closed.
                for (id, value) in std::mem::take(&mut self.picks) {
                    let mode = id == crate::agent::MODE_PICK;
                    let at = self.settings.iter().position(|s| s.id == id).or_else(|| self.settings.iter().position(|s| mode && s.role == Role::Mode));
                    let Some(setting) = at.map(|at| &mut self.settings[at]) else { continue };
                    if setting.current != value && setting.choices.iter().any(|c| c.id == value) {
                        setting.current = value.clone();
                        if let Some(session) = &self.session {
                            let _ = session.commands.unbounded_send(Command::Set { setting: setting.id.clone(), choice: value });
                        }
                    }
                }
                if self.state.busy() {
                    self.advance_follow_ups();
                }
            }
            // Ids are only unique within a session, and a restored thread may
            // be on a new one; only this turn's calls can be the same call.
            event @ (Event::Text(_) | Event::Thought(_) | Event::Tool { .. }) => apply_activity(&mut self.blocks, self.turn_start, event),
            Event::Sub { parent, event } => match find_tool(&mut self.blocks, &parent) {
                Some(tool) => {
                    let sub = tool.subagent.get_or_insert_with(Default::default);
                    apply_activity(&mut sub.blocks, 0, *event);
                }
                // A subagent whose call never arrived still shows, in the thread.
                None => apply_activity(&mut self.blocks, self.turn_start, *event),
            },
            Event::Plan(plan) => self.plan = plan,
            Event::Settings(settings) => self.settings = settings,
            Event::Usage { used, size, cost } => {
                self.usage = Some((used, size));
                if let Some((amount, _)) = &cost {
                    // The agent reports what the session has cost in all. A
                    // reopened session may count again from nothing.
                    let before = self.cost.as_ref().map_or(0., |c| c.0);
                    self.turn_cost += if *amount >= before { amount - before } else { *amount };
                    self.cost = cost;
                }
            }
            Event::TurnUsage(spent) => self.turn_spent = Some(spent),
            // Limits are the account's, not the thread's: the workspace keeps them.
            Event::RateLimit(_) => {}
            Event::Commands(commands) => self.commands = commands,
            Event::Title(title) => {
                if !title.trim().is_empty() {
                    self.title = title.into();
                }
            }
            Event::Permission { id, tool, title, answers } => {
                self.blocks.push(Block::Permission(Permission { id, title, answers, chosen: None, tool }));
                self.state = ThreadState::Waiting;
            }
            Event::Ask { id, message, questions } => {
                self.blocks.push(Block::Ask(Ask { id, message, questions, picks: Default::default(), outcome: None }));
                self.state = ThreadState::Waiting;
            }
            Event::TurnEnded(result) => {
                self.keep_images();
                self.dismiss_permissions();
                self.last_outcome = Some(match &result {
                    Ok(Stop::Finished) => TurnOutcome::Finished,
                    Ok(Stop::Cancelled) => TurnOutcome::Stopped,
                    Ok(Stop::Refused) => TurnOutcome::Refused,
                    Ok(Stop::Limit) => TurnOutcome::OutOfTokens,
                    Err(Failure::SignedOut { agent, .. }) => TurnOutcome::Failed(format!("{agent} isn't signed in")),
                    Err(Failure::Other(error)) => TurnOutcome::Failed(error.clone()),
                });
                let stop = match &result {
                    Ok(Stop::Finished) => "finished",
                    Ok(Stop::Cancelled) => "cancelled",
                    Ok(Stop::Refused) => "refused",
                    Ok(Stop::Limit) => "limit",
                    Err(_) => "failed",
                };
                self.state = match result {
                    Ok(Stop::Finished) => ThreadState::Done,
                    Ok(Stop::Cancelled) => {
                        self.settle_tools();
                        self.notice(STOPPED);
                        ThreadState::Idle
                    }
                    Ok(Stop::Refused) => {
                        self.notice("The agent declined to continue.");
                        ThreadState::Done
                    }
                    Ok(Stop::Limit) => {
                        self.notice("The agent hit its token or turn limit.");
                        ThreadState::Done
                    }
                    Err(failure) => {
                        self.settle_tools();
                        match failure {
                            Failure::SignedOut { agent, command } => self.blocks.push(Block::SignIn { agent, command }),
                            Failure::Other(error) => self.notice(error),
                        }
                        ThreadState::Failed
                    }
                };
                self.record_turn(stop, now_ms());
                self.stamp_turn();
                self.advance_follow_ups();
            }
            Event::SteerEnded(result) => {
                let Some((index, mut message)) = self.pending_steer.take() else { return };
                match result {
                    Ok(SteerOutcome::Injected) => {}
                    Ok(SteerOutcome::PromptRequired) => {
                        self.blocks.remove(index);
                        // It goes as a turn of its own, owed to its sender then.
                        if self.turn_senders.first() != Some(&message.from) {
                            self.turn_senders.retain(|s| *s != message.from);
                        }
                        message.steer = false;
                        self.queued.push_front(message);
                    }
                    Ok(SteerOutcome::StartedNewTurn) => {
                        self.notice("The adapter started a separate turn for this message.");
                    }
                    Ok(SteerOutcome::Failed) => self.notice("The agent could not apply the steering message."),
                    Err(error) => self.notice(format!("Steering failed: {error}")),
                }
                self.advance_follow_ups();
            }
            Event::Closed(reason) => {
                let interrupted = self.is_active() || !self.ready;
                self.session = None;
                self.ready = false;
                self.supports_steering = false;
                self.pending_steer = None;
                self.dismiss_permissions();
                self.settle_tools();
                self.record_turn("interrupted", now_ms());
                self.stamp_turn();
                if reason.is_some() || interrupted {
                    match reason {
                        // How to sign in stays in the transcript; it outlasts the reconnect that clears a problem.
                        Some(Failure::SignedOut { agent, command }) => self.blocks.push(Block::SignIn { agent, command }),
                        Some(Failure::Other(reason)) => self.problem = Some(format!("The agent stopped: {reason}")),
                        None => self.problem = Some("The agent exited.".into()),
                    }
                    self.state = ThreadState::Failed;
                }
            }
        }
    }

    /// The choices to save: the live ones, or those still waiting to be put back.
    pub fn current_picks(&self) -> Vec<(String, String)> {
        if self.settings.is_empty() {
            return self.picks.clone();
        }
        self.settings.iter().map(|s| (s.id.clone(), s.current.clone())).collect()
    }
    /// Something happened at `at`: the thread's first time is when it began,
    /// its latest when it was last active.
    pub fn mark_active(&mut self, at: i64) {
        self.created_at.get_or_insert(at);
        self.active_at = Some(self.active_at.map_or(at, |a| a.max(at)));
    }

    /// When the thread began, in ms since the epoch: its first message sent.
    /// `None` for a thread with no times to go on.
    pub fn started(&self) -> Option<i64> {
        self.created_at
    }

    /// When anything last happened here, in ms since the epoch: now while a turn
    /// runs, else the latest message sent or turn ended. `None` for a thread
    /// with no times to go on.
    pub fn last_active(&self) -> Option<i64> {
        if self.state.busy() {
            return Some(now_ms());
        }
        self.active_at
    }

    /// Bring a thread read from disk to rest: nothing can still be running in a
    /// process that is gone. `saved_at` is when it was last written, about when
    /// the agent last did anything, so a cut-off turn's work ends there.
    pub fn settle(&mut self, saved_at: Option<i64>) {
        // A background subagent can outlive its turn, and so the process.
        self.settle_tools_in_subagents();
        if self.state.busy() {
            self.dismiss_permissions();
            self.settle_tools();
            self.notice(INTERRUPTED);
            match saved_at {
                Some(at) => self.stamp_turn_at(at),
                None => self.turn_began = None,
            }
            self.state = ThreadState::Idle;
        }
        self.turn_began = None;
        self.turn_start = self.blocks.len();
    }

    /// Every file the agent's finished edits touched, in the order first touched.
    pub fn changes(&self) -> Vec<Change> {
        changes_in(&self.blocks)
    }

    /// The two sides of one file's change, as `changes` has them: the text
    /// before the first finished edit and after the last. Nothing is counted,
    /// so a view can ask on every frame.
    pub fn change_sides(&self, path: &Path) -> Option<(Option<String>, String)> {
        let mut edits = tools(&self.blocks).into_iter().filter(|t| t.status == Status::Done).flat_map(|t| &t.diffs).filter(|d| d.path == path);
        let first = edits.next()?;
        let last = edits.last().unwrap_or(first);
        Some((first.old.clone(), last.new.clone()))
    }
}

/// Every file finished edits in `blocks` touched, in the order first touched.
fn changes_in(blocks: &[Block]) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let done = tools(blocks).into_iter().filter(|t| t.status == Status::Done).map(|t| &t.diffs);
    for diff in done.flatten() {
        match changes.iter_mut().find(|c| c.path == diff.path) {
            Some(change) => change.new = diff.new.clone(),
            None => changes.push(Change {
                path: diff.path.clone(),
                old: diff.old.clone(),
                new: diff.new.clone(),
                adds: 0,
                dels: 0,
            }),
        }
    }
    for change in &mut changes {
        (change.adds, change.dels) = count(change.old.as_deref().unwrap_or(""), &change.new);
    }
    changes
}

/// How a thread's agent has used a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    Read,
    Edited,
    Created,
}

impl Thread {
    /// The files the agent has read or changed in this thread, most recent first.
    /// It is what the agent has looked at, as far as it reports, not a token count.
    pub fn files(&self) -> Vec<(PathBuf, Touch)> {
        let mut seen: Vec<(PathBuf, Touch)> = Vec::new();
        let tools = tools(&self.blocks);
        for tool in tools.into_iter().rev().filter(|t| t.status != Status::Failed) {
            let edited = tool.diffs.iter().map(|d| (d.path.clone(), if d.old.is_none() { Touch::Created } else { Touch::Edited }));
            let read = tool.locations.iter().map(|p| (p.clone(), if tool.kind == Kind::Edit { Touch::Edited } else { Touch::Read }));
            for (path, touch) in edited.chain(read) {
                match seen.iter_mut().find(|(p, _)| *p == path) {
                    // A file that was ever changed reads as changed.
                    Some(entry) => {
                        if entry.1 == Touch::Read {
                            entry.1 = touch;
                        }
                    }
                    None => seen.push((path, touch)),
                }
            }
        }
        seen
    }
}

/// Lines added and removed between two texts.
pub fn count(old: &str, new: &str) -> (usize, usize) {
    use similar::ChangeTag;
    similar::TextDiff::from_lines(old, new).iter_all_changes().fold((0, 0), |(adds, dels), change| match change.tag() {
        ChangeTag::Insert => (adds + 1, dels),
        ChangeTag::Delete => (adds, dels + 1),
        ChangeTag::Equal => (adds, dels),
    })
}

/// A project's identity while the app runs, which stays put as projects are
/// added, moved and removed (unlike its place on the rail). Not saved.
pub type ProjectId = u64;

fn next_project_id() -> ProjectId {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// `None` for regular chats, which aren't tied to a folder.
    pub path: Option<PathBuf>,
    /// Further folders the project spans, beside its main one.
    pub folders: Vec<PathBuf>,
    /// Set when the main folder is another project's too; see [`Project::key`].
    pub own_key: Option<String>,
    /// The picture it goes by on the rail, if one was picked: the file as
    /// chosen, and what's drawn for it (a PNG made from an `.ico`, say).
    pub icon: Option<PathBuf>,
    pub icon_drawn: Option<PathBuf>,
    pub threads: Vec<Thread>,
}
impl Project {
    pub fn chats() -> Self {
        Self { id: next_project_id(), name: "Chats".into(), path: None, folders: Vec::new(), own_key: None, icon: None, icon_drawn: None, threads: Vec::new() }
    }
    /// What the project's threads and picks are filed under: its main folder's
    /// path, unless it shares that folder with another project. Empty for chats.
    pub fn key(&self) -> String {
        match (&self.own_key, &self.path) {
            (Some(key), _) => key.clone(),
            (None, Some(path)) => path.to_string_lossy().into_owned(),
            (None, None) => String::new(),
        }
    }
    pub fn open(entry: crate::settings::ProjectEntry) -> Self {
        Self {
            id: next_project_id(),
            name: entry.name.unwrap_or_else(|| folder_name(&entry.path)),
            path: Some(entry.path),
            folders: entry.folders,
            own_key: entry.key,
            icon_drawn: entry.icon.as_deref().and_then(crate::project_icon::drawable),
            icon: entry.icon,
            threads: Vec::new(),
        }
    }
    /// How the project is saved; `None` for chats.
    pub fn entry(&self) -> Option<crate::settings::ProjectEntry> {
        let path = self.path.clone()?;
        let name = (self.name != folder_name(&path)).then(|| self.name.clone());
        Some(crate::settings::ProjectEntry { path, name, folders: self.folders.clone(), key: self.own_key.clone(), icon: self.icon.clone() })
    }
    /// Every folder the project spans, the main one first.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.path.iter().chain(&self.folders).cloned().collect()
    }
    /// A path as the project sees it: relative to the root it is under, where it is
    /// under one. Paths in an added folder keep that folder's name in front.
    pub fn relative<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, Path> {
        if let Some(rest) = self.path.as_deref().and_then(|root| path.strip_prefix(root).ok()) {
            return rest.into();
        }
        for folder in &self.folders {
            if let Ok(rest) = path.strip_prefix(folder) {
                return Path::new(&folder_name(folder)).join(rest).into();
            }
        }
        path.into()
    }
}

/// A folder's last component, or the whole path when it has none.
pub fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// `~/…` for paths under the home directory.
pub fn tilde(path: &Path) -> String {
    match std::env::var_os("HOME").and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// How much of the earlier conversation a handoff carries, in characters.
const BRIEF_BUDGET: usize = 60_000;
const BRIEF_MESSAGE: usize = 4_000;
const BRIEF_TOOLS: usize = 12;

/// `text` cut to `max` characters, marked when cut.
fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}… [cut]", &text[..end]),
        None => text.to_string(),
    }
}

/// What the agent taking over a thread is told of it: the conversation in
/// brief (messages and replies, the tools run, questions answered), the plan
/// and the files changed. Thinking, permissions and notices are left out.
pub fn brief(blocks: &[Block], plan: &[(Step, String)], from: &str, to: &str) -> String {
    format!(
        "<handoff>\nThis thread was being worked on by {from} and has been handed to you ({to}). \
         You didn't see the turns before this, so below is a digest of them. The files on disk \
         are as {from} left them; read them again rather than trusting the digest for their contents. \
         Pick up from here; the user's new message follows the digest.\n\n{}\n</handoff>",
        digest(blocks, plan, from)
    )
}

/// A thread in brief, for an agent that didn't see it: the conversation
/// (messages and replies, the tools run, questions answered), the plan and
/// the files changed, within a budget. `from` names the agent whose turns
/// come after the last handoff. What a handoff sends, and what `thread_read`
/// gives with its brief view.
pub fn digest(blocks: &[Block], plan: &[(Step, String)], from: &str) -> String {
    // Each block was the work of the agent named by the next handoff after it.
    let mut by: Vec<&str> = vec![from; blocks.len()];
    let mut current = from;
    for (i, block) in blocks.iter().enumerate().rev() {
        if let Block::Handoff { from, .. } = block {
            current = from;
        }
        by[i] = current;
    }
    let mut entries: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    let mut more_tools = 0;
    let flush = |entries: &mut Vec<String>, tools: &mut Vec<String>, more: &mut usize| {
        if !tools.is_empty() {
            let mut list = std::mem::take(tools).join("\n");
            if *more > 0 {
                list.push_str(&format!("\n- …and {more} more"));
            }
            entries.push(list);
            *more = 0;
        }
    };
    for (i, block) in blocks.iter().enumerate() {
        match block {
            Block::Tool(t) => {
                if tools.len() < BRIEF_TOOLS {
                    let failed = if t.status == Status::Failed { " (failed)" } else { "" };
                    tools.push(format!("- {}: {}{failed}", kind_name(t.kind), clip(&t.title, 200)));
                } else {
                    more_tools += 1;
                }
                continue;
            }
            Block::Thought(_) | Block::Permission(_) | Block::Notice(_) | Block::SignIn { .. } | Block::TurnEnded { .. } => continue,
            _ => {}
        }
        flush(&mut entries, &mut tools, &mut more_tools);
        match block {
            Block::User(m) => entries.push(format!("**User:** {}", clip(&m.text, BRIEF_MESSAGE))),
            Block::Text(text) if !text.trim().is_empty() => entries.push(format!("**{}:** {}", by[i], clip(text, BRIEF_MESSAGE))),
            Block::Ask(ask) => {
                let asked = clip(&ask.message, 500);
                let answer = match &ask.outcome {
                    Some(AskOutcome::Answered(answers)) => answers.iter().map(|(q, a)| format!("{q}: {a}")).collect::<Vec<_>>().join("; "),
                    Some(AskOutcome::Skipped) => "skipped".into(),
                    _ => "not answered".into(),
                };
                entries.push(format!("**{} asked:** {asked}\n**User answered:** {answer}", by[i]));
            }
            Block::Handoff { from, to, .. } => entries.push(format!("— handed off from {from} to {to} —")),
            _ => {}
        }
    }
    flush(&mut entries, &mut tools, &mut more_tools);
    // Over budget, the oldest turns go, but the first message stays: it
    // usually says what the thread is for.
    let mut total: usize = entries.iter().map(|e| e.len() + 2).sum();
    let mut dropped = 0;
    while total > BRIEF_BUDGET && entries.len() > 2 {
        total -= entries.remove(1).len() + 2;
        dropped += 1;
    }
    if dropped > 0 {
        entries.insert(1, format!("[{dropped} earlier entries left out]"));
    }

    let mut out = String::from("## Conversation\n\n");
    out.push_str(&entries.join("\n\n"));
    if !plan.is_empty() {
        out.push_str("\n\n## Plan\n\n");
        for (step, text) in plan {
            let mark = match step {
                Step::Done => "[x]",
                Step::Doing => "[~]",
                Step::Todo => "[ ]",
            };
            out.push_str(&format!("- {mark} {}\n", clip(text, 300)));
        }
    }
    let changes = changes_in(blocks);
    if !changes.is_empty() {
        out.push_str(if plan.is_empty() { "\n\n" } else { "\n" });
        out.push_str("## Files changed in this thread\n\n");
        for c in changes {
            let state = if c.old.is_none() { "created" } else { "edited" };
            out.push_str(&format!("- {} ({state}, +{} −{})\n", c.path.display(), c.adds, c.dels));
        }
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ToolPatch;

    #[test]
    fn last_active_is_the_latest_time_or_now_while_busy() {
        let mut t = Thread::new(1, 0);
        assert_eq!(t.last_active(), None);
        t.mark_active(1_000);
        t.mark_active(5_000);
        t.mark_active(3_000);
        assert_eq!(t.started(), Some(1_000));
        assert_eq!(t.last_active(), Some(5_000));
        t.state = ThreadState::Running;
        assert!(t.last_active().unwrap() > 5_000);
    }

    fn edit(id: &str, status: Status, old: &str, new: &str) -> Event {
        Event::Tool {
            id: id.into(),
            patch: ToolPatch {
                status: Some(status),
                diffs: Some(vec![FileDiff { path: "a.rs".into(), old: Some(old.into()), new: new.into() }]),
                ..Default::default()
            },
        }
    }

    /// What the user has said so far, in order.
    fn said(t: &Thread) -> Vec<&str> {
        t.blocks.iter().filter_map(|b| if let Block::User(m) = b { Some(m.text.as_ref()) } else { None }).collect()
    }

    #[test]
    fn folds_events_into_blocks() {
        let mut t = Thread::new(1, 0);
        t.apply(Event::Text("Hel".into()));
        t.apply(Event::Text("lo".into()));
        t.apply(Event::Tool { id: "1".into(), patch: ToolPatch { title: Some("read".into()), ..Default::default() } });
        t.apply(Event::Tool { id: "1".into(), patch: ToolPatch { status: Some(Status::Done), ..Default::default() } });
        t.apply(Event::Text("Done".into()));
        assert_eq!(t.blocks.len(), 3);
        assert!(matches!(&t.blocks[0], Block::Text(s) if s == "Hello"));
        assert!(matches!(&t.blocks[1], Block::Tool(c) if c.title == "read" && c.status == Status::Done));
    }

    /// A session whose commands land in the returned receiver.
    fn listen(t: &mut Thread) -> futures::channel::mpsc::UnboundedReceiver<Command> {
        let (commands, rx) = futures::channel::mpsc::unbounded();
        t.session = Some(Session { commands, _driver: Task::ready(()), _listener: Task::ready(()) });
        rx
    }
    fn prompts(rx: &mut futures::channel::mpsc::UnboundedReceiver<Command>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_next().ok().flatten())
            .filter_map(|c| if let Command::Prompt(p) = c { Some(p) } else { None })
            .collect()
    }

    #[test]
    fn a_mode_pick_finds_the_agents_mode_setting() {
        use crate::agent::Choice;
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        t.picks = vec![(crate::agent::MODE_PICK.into(), "auto".into())];
        let choice = |id: &str| Choice { id: id.into(), name: id.into(), detail: None };
        let mode = Setting { id: "mode".into(), name: "Mode".into(), role: Role::Mode, current: "ask".into(), choices: vec![choice("ask"), choice("auto")] };
        t.apply(Event::Ready { agent: "Mock".into(), session: "s".into(), history: History::New, settings: vec![mode], supports_steering: false });
        assert_eq!(t.settings[0].current, "auto");
        let set: Vec<_> = std::iter::from_fn(|| rx.try_next().ok().flatten()).filter_map(|c| if let Command::Set { setting, choice } = c { Some((setting, choice)) } else { None }).collect();
        assert_eq!(set, [("mode".to_string(), "auto".to_string())], "set under the agent's own id");
    }

    #[test]
    fn a_handoff_sends_its_brief_once_with_the_next_message() {
        let mut t = Thread::new(1, 0);
        t.prompt("make the greeting louder", "make the greeting louder".into());
        t.apply(edit("1", Status::Done, "hi", "HI"));
        t.apply(Event::Thought("secret musing".into()));
        t.apply(Event::Text("Made it louder.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.session_id = Some("claude-session".into());
        t.hand_off(1, "Claude Code", "Codex", vec![("model".into(), "gpt".into())]);
        assert_eq!((t.agent, t.session_id.as_deref(), t.picks.len()), (1, None, 1));
        assert!(matches!(t.blocks.last(), Some(Block::Handoff { from, to, .. }) if from == "Claude Code" && to == "Codex"));

        let mut rx = listen(&mut t);
        t.submit("now add a wave", "now add a wave".into(), false);
        let sent = prompts(&mut rx);
        assert_eq!(sent.len(), 1);
        let first = &sent[0];
        assert!(first.starts_with("<handoff>") && first.ends_with("</handoff>\n\nnow add a wave"), "{first}");
        assert!(first.contains("**User:** make the greeting louder"));
        assert!(first.contains("**Claude Code:** Made it louder."));
        assert!(first.contains("## Files changed") && first.contains("a.rs (edited, +1 −1)"));
        assert!(!first.contains("secret musing"), "thinking stays behind");
        assert!(matches!(t.blocks.last(), Some(Block::User(m)) if m.text.as_ref() == "now add a wave"), "the transcript shows only what was typed");

        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.submit("thanks", "thanks".into(), false);
        assert_eq!(prompts(&mut rx), ["thanks"], "the brief goes once");
    }

    #[test]
    fn taking_back_the_last_prompt_drops_it_and_what_followed_and_starts_a_fresh_session() {
        let mut t = Thread::new(1, 0);
        t.prompt("first", "first".into());
        t.apply(Event::Text("one".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.prompt("second", "second".into());
        // Not while a turn runs.
        assert_eq!(t.rewind_last_prompt("Claude Code"), None);
        t.apply(Event::Text("two".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.session_id = Some("old".into());
        assert_eq!(t.rewind_last_prompt("Claude Code").as_deref(), Some("second"));
        assert!(t.session_id.is_none());
        assert!(!t.blocks.iter().any(|b| matches!(b, Block::User(m) if m.text == "second")));
        assert!(matches!(t.blocks.last(), Some(Block::Handoff { brief, .. }) if brief.contains("one") && !brief.contains("two")));
        // The only message: the thread is blank again.
        let mut only = Thread::new(2, 0);
        only.prompt("only", "only".into());
        only.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(only.rewind_last_prompt("Claude Code").as_deref(), Some("only"));
        assert!(only.blocks.is_empty());
    }

    #[test]
    fn a_brief_names_who_said_what_across_handoffs_and_keeps_the_first_message() {
        let mut t = Thread::new(1, 0);
        t.prompt("the goal", "the goal".into());
        t.apply(Event::Text("from claude".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.hand_off(1, "Claude Code", "Codex", Vec::new());
        t.prompt("go on", "go on".into());
        t.apply(Event::Text("from codex".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        let b = brief(&t.blocks, &[], "Codex", "Claude Code");
        assert!(b.contains("**Claude Code:** from claude") && b.contains("**Codex:** from codex"), "{b}");
        assert!(b.contains("— handed off from Claude Code to Codex —"));
        assert_eq!(b.matches("<handoff>").count(), 1, "an earlier brief isn't nested");

        let long = "x".repeat(BRIEF_MESSAGE);
        for _ in 0..40 {
            t.blocks.push(Block::Text(long.clone()));
        }
        let b = brief(&t.blocks, &[], "Codex", "Claude Code");
        assert!(b.len() < BRIEF_BUDGET + 2_000 && b.contains("**User:** the goal") && b.contains("earlier entries left out"));
    }

    #[test]
    fn a_reused_tool_id_in_a_later_turn_is_a_new_call() {
        let mut t = Thread::new(1, 0);
        let read = |status| Event::Tool { id: "1".into(), patch: ToolPatch { title: Some("read".into()), status: Some(status), ..Default::default() } };
        t.prompt("one", "one".into());
        t.apply(read(Status::Done));
        t.prompt("two", "two".into());
        t.apply(read(Status::Running));
        let tools: Vec<_> = t.blocks.iter().filter_map(|b| if let Block::Tool(c) = b { Some(c.status) } else { None }).collect();
        assert_eq!(tools, [Status::Done, Status::Running]);
    }

    #[test]
    fn subagent_activity_stays_under_its_call() {
        let mut t = Thread::new(1, 0);
        let child = |event| Event::Sub { parent: "agent".into(), event: Box::new(event) };
        t.apply(Event::Text("Delegating. ".into()));
        t.apply(Event::Tool {
            id: "agent".into(),
            patch: ToolPatch {
                title: Some("Find the parser".into()),
                status: Some(Status::Running),
                subagent: Some(crate::agent::SubagentInput { kind: Some("Explore".into()), prompt: Some("Look".into()) }),
                ..Default::default()
            },
        });
        t.apply(child(Event::Text("Found ".into())));
        t.apply(child(edit("e1", Status::Running, "x", "y")));
        t.apply(child(Event::Text("it.".into())));
        t.apply(child(edit("e1", Status::Done, "x", "y")));
        t.apply(Event::Text("Done.".into()));

        assert_eq!(t.blocks.len(), 3, "the subagent's work stays out of the thread");
        let call = find_subagent(&t.blocks, "agent").unwrap();
        let sub = call.subagent.as_ref().unwrap();
        assert_eq!((sub.kind.as_deref(), sub.prompt.as_deref()), (Some("Explore"), Some("Look")));
        assert!(matches!(&sub.blocks[..], [Block::Text(a), Block::Tool(e), Block::Text(b)] if a == "Found " && e.status == Status::Done && b == "it."));
        assert_eq!(t.changes().len(), 1, "a subagent's edits are the thread's changes");
        assert_eq!(t.files(), vec![(PathBuf::from("a.rs"), Touch::Edited)]);

        // An update for a call that never arrived lands in the thread.
        t.apply(Event::Sub { parent: "gone".into(), event: Box::new(Event::Text(" More.".into())) });
        assert!(matches!(t.blocks.last(), Some(Block::Text(text)) if text == "Done. More."));

        // Ending the turn settles the subagent's calls too.
        t.apply(child(edit("e2", Status::Running, "y", "z")));
        t.apply(Event::Closed(None));
        let sub = find_subagent(&t.blocks, "agent").unwrap().subagent.as_ref().unwrap();
        assert!(matches!(sub.blocks.last(), Some(Block::Tool(e)) if e.status == Status::Failed));
    }

    #[test]
    fn files_list_the_latest_first_and_keep_edits() {
        let mut t = Thread::new(1, 0);
        let touch = |id: &str, kind, path: &str| Event::Tool {
            id: id.into(),
            patch: ToolPatch { kind: Some(kind), status: Some(Status::Done), locations: Some(vec![path.into()]), ..Default::default() },
        };
        t.apply(touch("1", Kind::Read, "a.rs"));
        t.apply(edit("2", Status::Done, "x", "y"));
        t.apply(touch("3", Kind::Read, "b.rs"));
        t.apply(touch("4", Kind::Read, "a.rs"));
        let files: Vec<_> = t.files().into_iter().map(|(p, touch)| (p.to_string_lossy().into_owned(), touch)).collect();
        assert_eq!(files, [("a.rs".into(), Touch::Edited), ("b.rs".into(), Touch::Read)]);
    }

    #[test]
    fn changes_span_first_old_to_last_new_and_skip_unfinished_edits() {
        let mut t = Thread::new(1, 0);
        t.apply(edit("1", Status::Done, "a\nb\n", "a\nB\n"));
        t.apply(edit("2", Status::Done, "a\nB\n", "a\nB\nc\n"));
        t.apply(edit("3", Status::Pending, "a\nB\nc\n", ""));
        let changes = t.changes();
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].old.as_deref(), changes[0].new.as_str()), (Some("a\nb\n"), "a\nB\nc\n"));
        assert_eq!((changes[0].adds, changes[0].dels), (2, 1));
        assert_eq!(t.change_sides(&changes[0].path), Some((Some("a\nb\n".into()), "a\nB\nc\n".into())));
        assert_eq!(t.change_sides(Path::new("/nowhere")), None);
    }

    #[test]
    fn questions_gather_picks_and_check_whats_required() {
        use crate::agent::{Pick, Question};
        let pick = |v: &str| Pick { value: v.into(), label: v.to_uppercase(), description: None };
        let question = |field: &str, kind, required| Question { field: field.into(), title: Some(field.into()), prompt: None, kind, required };
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.apply(Event::Ask { id: 7, message: "?".into(), questions: vec![
            question("one", QuestionKind::Single(vec![pick("a"), pick("b")]), true),
            question("many", QuestionKind::Multi(vec![pick("x"), pick("y")]), false),
            question("n", QuestionKind::Number { integer: true }, false),
        ]});
        assert!(t.state == ThreadState::Waiting && t.awaiting_user());
        let Some(Block::Ask(ask)) = t.blocks.last_mut() else { panic!() };
        assert_eq!(ask.replies(|_| String::new()), Err("one needs an answer".into()));
        ask.toggle("one", "a");
        ask.toggle("one", "b");
        ask.toggle("many", "x");
        ask.toggle("many", "y");
        ask.toggle("many", "x");
        assert_eq!(ask.replies(|_| "two".into()), Err("n needs a whole number".into()));
        let replies = ask.replies(|_| " 2 ".into()).unwrap();
        assert_eq!(replies, [
            ("one".into(), Reply::Text("b".into())),
            ("many".into(), Reply::Picks(vec!["y".into()])),
            ("n".into(), Reply::Integer(2)),
        ]);
        assert_eq!(ask.shown(&replies), [("one".into(), "B".into()), ("many".into(), "Y".into()), ("n".into(), "2".into())]);
        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert!(!t.awaiting_user());
        assert!(matches!(&t.blocks[0], Block::Ask(a) if matches!(a.outcome, Some(AskOutcome::Dismissed))));
    }

    #[test]
    fn an_ending_is_summed_up_by_its_last_reply_or_failure() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.apply(Event::Text("## All done\n\nThe **tests** pass.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(t.ending_summary(), "All done The tests pass.");
        t.state = ThreadState::Running;
        t.apply(Event::TurnEnded(Err(Failure::Other("Network gone".into()))));
        assert_eq!(t.ending_summary(), "Network gone");
    }

    #[test]
    fn a_cut_off_turn_can_be_continued() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.settle(Some(now_ms()));
        assert!(t.interrupted());
        t.ready = true;
        t.submit("Continue", "Continue".into(), false);
        assert!(!t.interrupted());
        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert!(t.interrupted());
        t.submit("next", "next".into(), false);
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(!t.interrupted());
    }

    #[test]
    fn a_closed_connection_fails_a_running_thread() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.state = ThreadState::Running;
        t.apply(Event::Permission { id: 1, tool: "x".into(), title: "Edit".into(), answers: Vec::new() });
        t.apply(Event::Closed(None));
        assert!(t.state == ThreadState::Failed && !t.ready && t.problem.is_some());
        assert!(matches!(&t.blocks[0], Block::Permission(p) if p.chosen.is_some()));
    }

    #[test]
    fn a_steer_keeps_the_current_turns_permission_and_tool_call() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.supports_steering = true;
        t.submit("initial", "initial".into(), true);
        t.apply(edit("x", Status::Running, "old", "new"));
        t.apply(Event::Permission { id: 1, tool: "x".into(), title: "Edit".into(), answers: Vec::new() });
        t.submit("adjust", "adjust".into(), true);
        assert!(t.pending_steer.is_some());
        t.apply(Event::SteerEnded(Ok(SteerOutcome::Injected)));
        assert!(t.pending_steer.is_none());
        assert!(t.state == ThreadState::Waiting);
        assert!(matches!(&t.blocks[2], Block::Permission(p) if p.chosen.is_none()));
        t.apply(edit("x", Status::Done, "old", "new"));
        assert!(matches!(&t.blocks[1], Block::Tool(call) if call.status == Status::Done));
        assert!(matches!(&t.blocks[3], Block::User(m) if m.text.as_ref() == "adjust"));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(t.state == ThreadState::Done);
        assert!(matches!(t.blocks.last(), Some(Block::TurnEnded { .. })));
    }

    #[test]
    fn a_digest_is_the_brief_without_the_handoff_wording() {
        let mut t = Thread::new(1, 0);
        t.prompt("find the bug", "find the bug".into());
        t.apply(Event::Text("found it in the parser".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        let digest = digest(&t.blocks, &t.plan, "Claude");
        assert!(digest.starts_with("## Conversation\n\n**User:** find the bug"), "{digest}");
        assert!(digest.contains("**Claude:** found it in the parser"));
        assert!(!digest.contains("handoff") && !digest.contains("handed"));
        let brief = brief(&t.blocks, &t.plan, "Claude", "Codex");
        assert!(brief.starts_with("<handoff>\n") && brief.ends_with("\n</handoff>"));
        assert!(brief.contains(&digest), "the brief is the digest, wrapped");
    }

    #[test]
    fn a_message_from_another_thread_tells_the_agent_who_sent_it() {
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        t.submit_from(Sender::Thread { id: 7, title: "Plan".into() }, "hi", "hi".into(), false);
        assert_eq!(prompts(&mut rx), vec!["[Chat: the agent in thread \"Plan\" (7) sent this message, not the user.]\n\nhi".to_string()]);
        assert!(matches!(&t.blocks[0], Block::User(m) if m.from == Sender::Thread { id: 7, title: "Plan".into() }));
        assert_eq!(t.turn_senders, vec![Sender::Thread { id: 7, title: "Plan".into() }]);
    }

    #[test]
    fn queued_messages_keep_their_sender() {
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        t.submit("first", "first".into(), false);
        t.submit_from(Sender::Thread { id: 7, title: "Plan".into() }, "second", "second".into(), false);
        assert_eq!(t.turn_senders, vec![Sender::Person]);
        assert!(matches!(t.queued.front(), Some(q) if q.from == Sender::Thread { id: 7, title: "Plan".into() }));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(t.turn_senders, vec![Sender::Thread { id: 7, title: "Plan".into() }]);
        let sent = prompts(&mut rx);
        assert!(sent[1].starts_with("[Chat: the agent in thread \"Plan\" (7)"), "{sent:?}");
    }

    #[test]
    fn a_turn_notes_how_it_ended() {
        let mut t = Thread::new(1, 0);
        for (stop, outcome) in [
            (Ok(Stop::Finished), TurnOutcome::Finished),
            (Ok(Stop::Limit), TurnOutcome::OutOfTokens),
            (Ok(Stop::Refused), TurnOutcome::Refused),
            (Ok(Stop::Cancelled), TurnOutcome::Stopped),
            (Err(Failure::Other("Network gone".into())), TurnOutcome::Failed("Network gone".into())),
        ] {
            t.submit("go", "go".into(), false);
            t.apply(Event::TurnEnded(stop));
            assert_eq!(t.last_outcome, Some(outcome));
        }
    }

    #[test]
    fn messages_saved_without_a_sender_came_from_the_person() {
        let old: Block = serde_json::from_str(r#"{"User":{"text":"hi","at":1}}"#).unwrap();
        assert!(matches!(&old, Block::User(m) if m.from == Sender::Person));
        let from = Sender::Thread { id: 3, title: "T".into() };
        let back: Block = serde_json::from_value(serde_json::to_value(Block::User(Message { text: "x".into(), at: None, from: from.clone() })).unwrap()).unwrap();
        assert!(matches!(&back, Block::User(m) if m.from == from));
    }

    #[test]
    fn messages_saved_without_a_time_still_read_back() {
        let old: Block = serde_json::from_str(r#"{"User":"hi"}"#).unwrap();
        assert!(matches!(&old, Block::User(m) if m.text.as_ref() == "hi" && m.at.is_none()));
        let new: Block = serde_json::from_value(serde_json::to_value(Block::User(Message::now("hi"))).unwrap()).unwrap();
        assert!(matches!(&new, Block::User(m) if m.at.is_some()));
    }

    #[test]
    fn a_late_steer_becomes_one_prompt_after_the_running_turn_finishes() {
        for reply_first in [true, false] {
            let mut t = Thread::new(1, 0);
            t.ready = true;
            t.supports_steering = true;
            t.submit("initial", "initial".into(), true);
            t.submit("first", "first".into(), true);
            t.submit("second", "second".into(), false);
            let ended = Event::TurnEnded(Ok(Stop::Finished));
            let fallback = Event::SteerEnded(Ok(SteerOutcome::PromptRequired));
            let (first, second) = if reply_first { (fallback, ended) } else { (ended, fallback) };
            t.apply(first);
            assert_eq!(t.turn_start, 0);
            t.apply(second);
            assert!(t.state == ThreadState::Running);
            assert_eq!(said(&t), ["initial", "first"]);
            assert_eq!(t.queued.len(), 1);
            t.apply(Event::TurnEnded(Ok(Stop::Finished)));
            assert_eq!(said(&t), ["initial", "first", "second"]);
            assert!(t.queued.is_empty());
        }
    }

    #[test]
    fn a_follow_up_queues_when_the_agent_does_not_support_steering() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("initial", "initial".into(), false);
        t.submit("follow-up", "follow-up".into(), true);
        assert!(t.pending_steer.is_none());
        assert_eq!(t.queued.len(), 1);
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(said(&t), ["initial", "follow-up"]);
        assert!(matches!(&t.blocks[1], Block::TurnEnded { .. }), "the first turn closes before the follow-up starts");
    }

    #[test]
    fn a_signed_out_agent_leaves_how_to_sign_in() {
        let signed_out = || Failure::SignedOut { agent: "Claude Code".into(), command: Some("claude auth login".into()) };
        let mut t = Thread::new(0, 0);
        t.submit("hi", "hi".into(), false);
        t.apply(Event::TurnEnded(Err(signed_out())));
        assert!(matches!(&t.blocks[1], Block::SignIn { agent, command: Some(_) } if agent == "Claude Code"));
        assert!(t.state == ThreadState::Failed && matches!(t.blocks.last(), Some(Block::TurnEnded { .. })));
        // Refused before the session opened: the same help, rather than a bare problem.
        let mut t = Thread::new(0, 0);
        t.apply(Event::Closed(Some(signed_out())));
        assert!(matches!(t.blocks.last(), Some(Block::SignIn { .. })) && t.problem.is_none());
    }
}

