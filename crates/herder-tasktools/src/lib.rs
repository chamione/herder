//! The task tools: what a session's agent calls to run a task as a primary session with child
//! sessions, and to drive the herder daemon it runs in as its apps do. The daemon serves them
//! to every agent over MCP; this crate defines them as data and holds no logic beyond checking
//! the shape of arguments.
//!
//! - [`tools_list`] is the MCP `tools/list` result: name, description, `inputSchema` and
//!   `outputSchema` of every tool, generated from the types in this crate. A chat bot's
//!   sessions also get the [`Tool::BOT`] tools, which keep the bot's memory, and a personal
//!   agent's the [`Tool::AGENT`] tools, which keep its ledger and its person's memory and run
//!   its person's work.
//! - [`ToolCall::parse`] turns a `tools/call` request into typed arguments.
//! - [`CallToolResult`] is a `tools/call` result: [`CallToolResult::success`] for a tool's
//!   output, [`ToolError`] for a failure the agent can act on.

mod tools;

use herder_protocol::CommandBody;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use tools::{
    AnswerArgs, AnswerInput, AnswerOutput, ChildStatus, CommandInput, EscalateArgs, EscalateInput,
    EscalateOutput, ForgetInput, ForgetOutput, HistoryMatch, LedgerAction, LedgerInput,
    LedgerOutput, MemoryAction, MemoryFact, MemoryInput, MemoryOutput, OverviewInput,
    OverviewOutput, PromoteInput, PublishInput, PublishOutput, RememberInput, RememberOutput,
    Request, RequestRef, RequestSecretInput, RequestSecretOutcome, RequestSecretOutput,
    ScheduleAction, ScheduleInput, ScheduleOutput, SearchHistoryInput, SearchHistoryOutput,
    SecretEntry, SecretsInput, SecretsOutput, SendInput, SendOutput, SendSessionInput,
    SendSessionOutput, SpawnInput, SpawnOutput, StartSessionInput, StartSessionOutput, StatusInput,
    StatusOutput, StoreSecretInput, StoreSecretOutput, WaitForInput, WaitForOutput,
};

/// One of the task tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    /// Start a child session.
    Spawn,
    /// Prompt an idle child.
    Send,
    /// Send to an independent session on this host.
    SendSession,
    /// Snapshot of the children.
    Status,
    /// Block until a child reports or needs an answer.
    WaitFor,
    /// Answer a child's question or approval request.
    Answer,
    /// Hand a child's question or approval request to the user.
    Escalate,
    /// Show an artifact in the caller's thread, with a public link to it.
    Publish,
    /// What the daemon holds: sessions, projects, accounts.
    Overview,
    /// Run a herder command as the session's user.
    Command,
    /// The secrets the session may use, without values.
    Secrets,
    /// Store a file's contents as a secret on the hub, once an owner allows it.
    StoreSecret,
    /// Ask the user to supply a secret's value on the hub, which the agent never sees.
    RequestSecret,
    /// Create, list, change and delete the hub's scheduled jobs.
    Schedule,
    /// Keep a fact in the bot's memory; a bot's sessions only.
    Remember,
    /// Drop a fact from the bot's memory; a bot's sessions only.
    Forget,
    /// Read and change a personal agent's ledger; a personal agent only.
    Ledger,
    /// Read and change what a personal agent knows about its person; a personal agent only.
    Memory,
    /// Search a personal agent's past conversation; a personal agent only.
    SearchHistory,
    /// Start a visible session a personal agent watches; a personal agent only.
    StartSession,
    /// Promote a personal agent's helper to a visible session; a personal agent only.
    Promote,
}

/// Which tools a session gets beyond everyone's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Any session.
    Plain,
    /// A chat bot's session: the [`Tool::BOT`] tools too.
    Bot,
    /// A personal agent: the [`Tool::AGENT`] tools too.
    PersonalAgent,
}

impl Tool {
    /// Every tool, in `tools/list` order.
    pub const ALL: [Tool; 21] = [
        Tool::Spawn,
        Tool::Send,
        Tool::SendSession,
        Tool::Status,
        Tool::WaitFor,
        Tool::Answer,
        Tool::Escalate,
        Tool::Publish,
        Tool::Overview,
        Tool::Command,
        Tool::Secrets,
        Tool::StoreSecret,
        Tool::RequestSecret,
        Tool::Schedule,
        Tool::Remember,
        Tool::Forget,
        Tool::Ledger,
        Tool::Memory,
        Tool::SearchHistory,
        Tool::StartSession,
        Tool::Promote,
    ];

    /// The tools only a chat bot's sessions get.
    pub const BOT: [Tool; 2] = [Tool::Remember, Tool::Forget];

    /// The tools only a personal agent gets.
    pub const AGENT: [Tool; 5] = [
        Tool::Ledger,
        Tool::Memory,
        Tool::SearchHistory,
        Tool::StartSession,
        Tool::Promote,
    ];

    /// Whether a session of `kind` gets the tool.
    pub fn for_kind(self, kind: Kind) -> bool {
        if Tool::BOT.contains(&self) {
            kind == Kind::Bot
        } else if Tool::AGENT.contains(&self) {
            kind == Kind::PersonalAgent
        } else {
            true
        }
    }

    /// Name the agent calls the tool by.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Spawn => "spawn",
            Tool::Send => "send",
            Tool::SendSession => "send_session",
            Tool::Status => "status",
            Tool::WaitFor => "wait_for",
            Tool::Answer => "answer",
            Tool::Escalate => "escalate",
            Tool::Publish => "publish",
            Tool::Overview => "overview",
            Tool::Command => "command",
            Tool::Secrets => "secrets",
            Tool::StoreSecret => "store_secret",
            Tool::RequestSecret => "request_secret",
            Tool::Schedule => "schedule",
            Tool::Remember => "remember",
            Tool::Forget => "forget",
            Tool::Ledger => "ledger",
            Tool::Memory => "memory",
            Tool::SearchHistory => "search_history",
            Tool::StartSession => "start_session",
            Tool::Promote => "promote",
        }
    }

    /// The tool called `name`; `None` for an unknown name, which MCP answers with a protocol
    /// error rather than a tool error.
    pub fn from_name(name: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// What the agent reads to decide when to call the tool and what it gets back.
    pub fn description(self) -> &'static str {
        match self {
            Tool::Spawn => {
                "Start a child session to work on part of your task in parallel. The child is a \
                 separate agent with its own git worktree and branch of this repository (in a \
                 folder that is not a git repository with a commit, it shares the folder with \
                 you and has no branch), and it does not see your conversation, so `prompt` must say everything it needs. \
                 Returns at once with the child's id and branch while the child works in the \
                 background; call wait_for to get its report. Children cannot spawn children; \
                 spawn as many as the work needs, rather than reusing a child for unrelated \
                 work. A child is archived automatically once every pull request it opened is \
                 merged and it is idle: its worktree is removed three days later, its branch \
                 kept. When this \
                 machine is too loaded for another agent, fails with `host_busy` and \
                 `retry_after_secs`: keep working or call wait_for, then retry. Pass `needs` \
                 when the work needs a machine this one is not, e.g. `[\"macos\"]` to build \
                 the Apple apps: the child then runs on another of the owner's machines and \
                 every other task tool works on it as on a local child. Such a spawn fails \
                 with `not_allowed` and the reason when no machine can take it (none has the \
                 project and what it needs, or your work cannot be pushed to `origin`), and \
                 with `host_busy` when the machines that could are busy or unreachable."
            }
            Tool::SendSession => {
                "Send a message to another existing session, on this host or on another \
                 machine of its hub, as `overview` lists them. Its agent receives an \
                 attributed prompt through its normal queue; no new session or automatic reply is \
                 created. On another machine it goes as the person who prompted your session, \
                 with their role there, and fails `host_busy` while that machine is offline. Supply a stable message_id and reuse it when retrying. Cannot send to \
                 yourself, an archived/moved session, or an agent with higher permissions. \
                 Relay chains are bounded. Do not repeatedly acknowledge or bounce messages. \
                 Existing child send/status/wait_for behavior is unchanged."
            }
            Tool::Send => {
                "Send a follow-up prompt to a child: a correction, the next step, or a reply to \
                 its report. An idle child starts its next turn on it at once; a working child \
                 gets it after its current turn ends, in the order sent, and `queued` is then \
                 true. Either way its report comes through wait_for. An archived child is \
                 unarchived first, with its worktree back on its branch. To unblock a child waiting on a question or approval, \
                 use answer instead."
            }
            Tool::Status => {
                "Snapshot of your children: each one's task, branch, status, latest report, and \
                 the questions and approval requests waiting for your answer. Archived children \
                 are listed too, as `archived`, with their latest report. \
                 Returns at once; use wait_for to block until something changes."
            }
            Tool::WaitFor => {
                "Block until a child needs you: it finished a turn (`report`), or it asked a \
                 question or requested an approval that waits for your answer (`request`). \
                 Returns the oldest such event that no earlier wait_for returned, at once if one \
                 is already waiting; each event is returned once. Pass `child` to wait for that \
                 child only, or omit it to wait for any. Returns `timeout` when `timeout_secs` \
                 pass first, and `idle` at once when no awaited child is working and nothing \
                 waits for you. A child that completed its turn with nothing queued and every \
                 pull request it opened merged is archived by the time you get its report, with \
                 `status` `archived`; otherwise it stays `idle`. A child whose turn failed or \
                 was interrupted, or that waits on a question or approval, is never archived \
                 automatically."
            }
            Tool::Answer => {
                "Answer a question or approval request that a child put to you, unblocking it. \
                 Pass the `child` that asked; for a question add `question_id` with `text`, or \
                 `choice` when it lists choices, or `choices` to pick several when it is \
                 `multi_select`; for an approval add `approval_id` with \
                 `decision`. Your answer is \
                 final and the child acts on it, so escalate instead when the decision belongs \
                 to the user. Fails with `already_resolved` when someone answered first."
            }
            Tool::Escalate => {
                "Hand a question or approval request that a child put to you over to the user, \
                 when the decision is theirs rather than yours: product or scope choices, \
                 credentials, anything destructive or outside the task. The child stays blocked \
                 until the user answers. Pass the `child` that asked, `question_id` or \
                 `approval_id`, and a `note` with \
                 what the user should know to decide."
            }
            Tool::Publish => {
                "Show an artifact inline in this thread, where the call happens, and get a \
                 public link to it that opens on any device and can be sent to anyone. Use it \
                 to prove your work without being asked: whenever a task has an observable \
                 result, publish it before your final reply, e.g. a screenshot or screen \
                 recording of a UI change, the captured output of a CLI or API change, or the \
                 test run of a refactor. Also use it when something reads better as a visual \
                 than as prose: data as a chart or table, a diagram, side-by-side mocks. Pass \
                 exactly one of `path`, a regular file (absolute, or relative to your \
                 working directory) of any type, or `html`, one complete HTML document. A \
                 `.jsx` or `.tsx` file is a React artifact: default-export a component. A \
                 page has no network and cannot submit a form: inline all data, images and \
                 scripts, and act on input with click and key handlers. Style \
                 HTML and React with Tailwind classes; herder generates the CSS (Tailwind v4 \
                 utilities, v3 names also work) and shadcn tokens such as `bg-card`, \
                 `text-muted-foreground` and `border-input`. Use lucide icons, never emoji: \
                 `<i data-lucide=\"circle-check\" class=\"size-4\"></i>` in HTML, `lucide-react` \
                 in React. React can also import `recharts` 2.15, `@/lib/utils` (`cn`) and \
                 shadcn's `@/components/ui/{alert,badge,button,card,input,label,progress,\
                 select,separator,table,tabs,textarea}`; nothing else. Design: centred \
                 `max-w-5xl` content with generous spacing, a clear title and one-line summary \
                 first, content grouped in cards, key numbers as stat tiles, colour only for \
                 status, light and dark (any `dark:` class makes the page follow the system; \
                 without one it stays light), and nothing scrolling sideways at 390px. \
                 `herder artifact guide` has the details. Every call adds a permanent \
                 version that readers can open, so check first: open a page file with \
                 `herder artifact preview FILE` at phone and desktop widths and verify its \
                 numbers and text before you publish. At most 10 MiB; shorten \
                 or downscale a recording that is larger. Never publish secrets, credentials or customer data: anyone \
                 with the link can open it. Returns `url`, the public link, and `expires_at`; \
                 `url` is absent unless the project permits public artifacts. Put `url` in your \
                 reply as a Markdown link, never a local file path. To revise an artifact you \
                 published in this session, pass the `artifact` it returned: the link stays the \
                 same, shows the new version and keeps the earlier ones. Fails with \
                 `upload_failed` when the upload fails; retry later."
            }
            Tool::Overview => {
                "Snapshot of the herder daemon you run in, as its apps see it: `you`, your own \
                 session's id; every session on this host with its status, title, project and \
                 queue; every project; every account with its usage; and, when this host has a \
                 hub, `machines`: every other machine of the hub, whether it is online, and its \
                 sessions with title, project, status, branch and pull requests, as the person \
                 who prompted you may see them. Use it to find the ids \
                 the command tool takes. Returns at once."
            }
            Tool::Command => {
                "Run a herder command on the daemon you run in, as the herder apps do: create, \
                 prompt, rename, archive or interrupt sessions (your own included), switch a \
                 session's model, permission mode, account or provider, link pull requests, \
                 manage projects and skills, and read or change the daemon's settings. It runs \
                 as the person who sent the prompt of your current turn (for a child, your \
                 primary's), with their role: commands for the daemon's owners only fail with \
                 `not_allowed` for a member, or a chat person not linked to a herder user. Commands that open a terminal (terminals, adding or logging in \
                 accounts, installing providers) or pair a device or host are never run for an \
                 agent; ask the user to do those in a herder app. Act only on what the user \
                 asked for: these commands change the user's real sessions and settings. Call \
                 overview first for the ids. Returns the command's result."
            }
            Tool::Secrets => {
                "List the secrets you may use on this host: API keys, tokens and passwords \
                 that herder keeps for you, each with its name, set and what it is for. Never \
                 returns a value, and you never need one: run the command that needs it \
                 through `herder secret run NAME [set/NAME ...] -- command args...` (`run` \
                 holds its full path), which starts the command with each secret in its \
                 environment as the variable `NAME`. Refer to it there as `$NAME`, e.g. \
                 `herder secret run STRIPE_KEY -- sh -c 'curl -u \"$STRIPE_KEY:\" ...'`. Name a \
                 secret `set/NAME` only when `secret` says so. Never print, log, commit or \
                 publish a value. When a secret you need is not listed, ask the user for it \
                 with `request_secret`. Fails with `unavailable` when this host has no hub or \
                 cannot reach it now."
            }
            Tool::StoreSecret => {
                "Store a file's contents as a secret on this machine's hub without ever \
                 seeing them: when the user asks to keep a key, token or password file as a \
                 secret, e.g. \"store ~/Downloads/AuthKey_X.p8 as ASC_PRIVATE_KEY in \
                 personal\". herder reads `from_file` on this machine itself and asks the \
                 user to approve; an owner of the hub allows it in a herder app, which may \
                 pick another set, and the call returns once they answered. Never read, print \
                 or copy the file yourself. There is no way to pass a value: when the user \
                 typed a secret in the chat, do not write it to a file; ask them for it with \
                 `request_secret` instead. With `delete_file_after`, \
                 the file is deleted once the hub stored the value. Returns the set, name, \
                 size and a short fingerprint, never the value. Fails with `unavailable` when \
                 this machine is not linked to a hub with Secrets on, and `not_allowed` \
                 when the user denies it."
            }
            Tool::RequestSecret => {
                "Ask the user to supply a secret you need and do not have, such as an API \
                 token or key they have to create or look up, e.g. `name: \"GITHUB_SIEM_PAT\", \
                 set: \"coingate\", description: \"GitHub fine-grained PAT, read-only on the \
                 org audit log\"`. herder shows the request in their herder app; an owner of \
                 the hub pastes the value into a secure field there, and it goes straight to \
                 this machine's hub: you never see it, and neither does this machine until a \
                 command runs with it. Use this rather than telling the user to add the secret \
                 themselves and come back, and never ask them to paste a value in the chat. \
                 When the value is already in a file on this machine, use `store_secret` \
                 instead. In `description`, say in a short sentence what the value is, then \
                 where they get it: the page's full https:// URL, then each click, joined \
                 by ` → `, e.g. \"Cloudflare API token, Zone DNS edit. \
                 https://dash.cloudflare.com/profile/api-tokens → Create Token → Edit zone \
                 DNS\"; the app shows the URL as a link and the clicks as numbered steps. It \
                 becomes the secret's description. When the set already holds a secret of that \
                 name, the user is told the value will replace it. The call returns once they \
                 answered: `stored`, with the set they picked, or `declined`; never the value. \
                 Then run commands with it as `secrets` describes. Fails with `unavailable` \
                 when this machine is not linked to a hub with Secrets on."
            }
            Tool::Schedule => {
                "Schedule an agent to run a prompt on a project, on a cron schedule or once at \
                 a time, and manage the jobs: `create`, `list`, `show`, `edit`, `pause`, \
                 `resume`, `run` (fire now) and `delete`. Use it when the user asks for \
                 recurring or later work, e.g. \"every night at 3, look for fixes in this repo \
                 and open a PR for each\". Jobs live on this machine's hub, which keeps the \
                 clock and sends each run to one of its owner's machines that has the project \
                 and meets `needs`; each run is a new session on a fresh worktree from the \
                 project's default branch, with full permission capped by that machine. It \
                 acts as the person who sent the prompt of your current turn: only the hub's \
                 owners create and change jobs, members may `list` and `show` them, so other \
                 actions fail with `not_allowed` for a member. Act only on what the user \
                 asked for: a job keeps running agents until it is paused or deleted. `edit` \
                 changes only the fields given. Returns the job with its next fire and run \
                 history, the list, or the fired run. Fails with `unavailable` when this \
                 machine has no hub, as scheduling needs one, or cannot reach it now."
            }
            Tool::Remember => {
                "Save a fact to the chat bot's memory, which every future conversation with the \
                 bot is told. Save only durable facts a future conversation needs: people's \
                 roles, project conventions, recurring requests, preferences. Never save \
                 secrets, tokens, credentials or passwords, nor one-off task details. Prefer \
                 updating an existing fact, with `replaces`, to adding one. Keep each fact to \
                 one line under about 150 characters. When someone says \"remember …\", save \
                 it here. The memory holds at most 40 facts of 4 KB together: when it is full, \
                 the call fails with `invalid_arguments`; merge facts with `replaces`, or \
                 forget the least useful, then try again. Text that looks like a secret is \
                 refused. Once the bot has owners, only a turn one of them prompted changes the \
                 memory; any other fails with `not_allowed`, which says whom to ask: tell the \
                 person so. Returns the fact's id and the whole memory."
            }
            Tool::Forget => {
                "Drop a fact from the chat bot's memory, by its id: one that is wrong, outdated \
                 or no longer useful, or that someone asked you to forget (\"forget …\"). \
                 Returns the whole memory. Fails with `not_found` for an unknown id, and with \
                 `not_allowed` as `remember` does."
            }
            Tool::Ledger => {
                "Your ledger, kept on the hub: one entry per piece of your person's work, with its \
                 goal, session, status, decisions, PRs and open questions. It is your working \
                 state, and you watch every session an active or blocked entry names: you get a \
                 note when its turn ends, when it asks something, and when your person writes \
                 to it. `list` it before you act on work, `put` an entry the moment something \
                 changes (a session started, a decision, a PR, a question answered, done), and \
                 `delete` old ones to make room: it holds 500. `put` with `entry_id` replaces \
                 every field, so pass the entry whole. Returns the whole ledger."
            }
            Tool::Memory => {
                "What you know about your person, kept on the hub: their preferences and how \
                 they like things done, at most 100 facts of one line each. `remember` a fact \
                 the moment you learn it, and say so in one line (\"noted: …\") so they can \
                 catch a wrong one; with `fact_id` it replaces that fact. When they say \
                 \"remember …\" or \"forget …\", do it. Never keep secrets, nor decisions \
                 about a product: those go in the repository, through the session doing the \
                 work. Returns everything you know."
            }
            Tool::SearchHistory => {
                "Search your past conversation with your person in herder's journal, newest \
                 first: what your context no longer holds, such as what was said before it \
                 was compacted. Every word of `query` must occur. Covers your sessions on \
                 this machine."
            }
            Tool::StartSession => {
                "Start big work in a visible session of its own, owned by your person, which \
                 you watch: a top-level session that can run children of its own. Big means \
                 it touches more than one crate or app, needs design choices, likely needs \
                 more than one PR, or takes more than about 30 minutes; or your person asked \
                 for its own session. It runs on this machine when it has the project, else \
                 on the best machine the hub finds. Adds its ledger entry, active, and \
                 returns it. Small work goes to a helper with `spawn` and `project_id` instead."
            }
            Tool::Promote => {
                "Promote one of your helpers to a visible top-level session of your person's, \
                 when its work grew big or your person asks to see it: it leaves your \
                 children and you watch it through its ledger entry, added here. Answer its \
                 waiting question or approval first. Returns the session and its entry."
            }
        }
    }

    /// JSON Schema of the tool's arguments.
    pub fn input_schema(self) -> Schema {
        match self {
            Tool::Spawn => tool_schema::<SpawnInput>(),
            Tool::Send => tool_schema::<SendInput>(),
            Tool::SendSession => tool_schema::<SendSessionInput>(),
            Tool::Status => tool_schema::<StatusInput>(),
            Tool::WaitFor => tool_schema::<WaitForInput>(),
            Tool::Answer => tool_schema::<AnswerInput>(),
            Tool::Escalate => tool_schema::<EscalateInput>(),
            Tool::Publish => tool_schema::<PublishInput>(),
            Tool::Overview => tool_schema::<OverviewInput>(),
            Tool::Command => tool_schema::<CommandInput>(),
            Tool::Secrets => tool_schema::<SecretsInput>(),
            Tool::StoreSecret => tool_schema::<StoreSecretInput>(),
            Tool::RequestSecret => tool_schema::<RequestSecretInput>(),
            Tool::Schedule => tool_schema::<ScheduleInput>(),
            Tool::Remember => tool_schema::<RememberInput>(),
            Tool::Forget => tool_schema::<ForgetInput>(),
            Tool::Ledger => tool_schema::<LedgerInput>(),
            Tool::Memory => tool_schema::<MemoryInput>(),
            Tool::SearchHistory => tool_schema::<SearchHistoryInput>(),
            Tool::StartSession => tool_schema::<StartSessionInput>(),
            Tool::Promote => tool_schema::<PromoteInput>(),
        }
    }

    /// JSON Schema of the tool's successful result, sent as `structuredContent`.
    pub fn output_schema(self) -> Schema {
        match self {
            Tool::Spawn => tool_schema::<SpawnOutput>(),
            Tool::Send => tool_schema::<SendOutput>(),
            Tool::SendSession => tool_schema::<SendSessionOutput>(),
            Tool::Status => tool_schema::<StatusOutput>(),
            Tool::WaitFor => tool_schema::<WaitForOutput>(),
            Tool::Answer => tool_schema::<AnswerOutput>(),
            Tool::Escalate => tool_schema::<EscalateOutput>(),
            Tool::Publish => tool_schema::<PublishOutput>(),
            Tool::Overview => tool_schema::<OverviewOutput>(),
            Tool::Secrets => tool_schema::<SecretsOutput>(),
            Tool::StoreSecret => tool_schema::<StoreSecretOutput>(),
            Tool::RequestSecret => tool_schema::<RequestSecretOutput>(),
            Tool::Schedule => tool_schema::<ScheduleOutput>(),
            Tool::Remember => tool_schema::<RememberOutput>(),
            Tool::Forget => tool_schema::<ForgetOutput>(),
            Tool::Ledger => tool_schema::<LedgerOutput>(),
            Tool::Memory => tool_schema::<MemoryOutput>(),
            Tool::SearchHistory => tool_schema::<SearchHistoryOutput>(),
            Tool::StartSession | Tool::Promote => tool_schema::<StartSessionOutput>(),
            Tool::Command => json_schema!({
                "type": "object",
                "properties": {
                    "type": {
                        "description": "What the command returned: `applied` when it returns \
                                        nothing more, else its own result with its fields.",
                        "type": "string"
                    }
                },
                "required": ["type"]
            }),
        }
    }

    /// The tool as listed by `tools/list`.
    pub fn definition(self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: self.description().into(),
            input_schema: self.input_schema(),
            output_schema: self.output_schema(),
        }
    }
}

/// A self-contained schema for a tool's arguments or result: subschemas inlined, and the
/// root's `title` and `description` (the Rust type's name and doc) dropped since the tool's
/// own description covers them. MCP requires the root to be an object schema, which an
/// internally tagged enum's `oneOf` alone does not say.
fn tool_schema<T: JsonSchema>() -> Schema {
    let mut schema = SchemaSettings::draft2020_12()
        .with(|settings| {
            settings.inline_subschemas = true;
            settings.meta_schema = None;
        })
        .into_generator()
        .into_root_schema_for::<T>();
    schema.remove("title");
    schema.remove("description");
    schema.insert("type".into(), "object".into());
    schema
}

/// Every command `command` takes, by its `type`, with the JSON Schema of its arguments. Listing
/// these schemas in `tools/list` would fill an agent's context, so `command` lists the types
/// only and a call with a type's arguments wrong answers with that type's schema.
fn commands() -> Vec<(String, Value)> {
    let schema = tool_schema::<CommandBody>();
    let variants = schema.get("oneOf").and_then(Value::as_array);
    variants
        .into_iter()
        .flatten()
        .filter_map(|variant| {
            let name = variant.pointer("/properties/type/const")?.as_str()?;
            Some((name.to_owned(), variant.clone()))
        })
        .collect()
}

/// The schema `tools/list` gives `command`'s argument: its `type` only, see [`commands`].
fn command_schema(_: &mut SchemaGenerator) -> Schema {
    let types: Vec<String> = commands().into_iter().map(|(name, _)| name).collect();
    json_schema!({
        "type": "object",
        "properties": {
            "type": { "type": "string", "enum": types }
        },
        "required": ["type"]
    })
}

/// A tool as listed by MCP `tools/list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    /// Name the agent calls the tool by.
    pub name: String,
    /// What the tool does, for the agent.
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: Schema,
    /// JSON Schema of `structuredContent` in a successful result.
    pub output_schema: Schema,
}

/// MCP `tools/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolsList {
    /// The task tools the agent gets.
    pub tools: Vec<ToolDefinition>,
}

/// The `tools/list` result the daemon serves a session of `kind`: everyone's tools, and the
/// [`Tool::BOT`] ones for a chat bot's session or the [`Tool::AGENT`] ones for a personal
/// agent.
pub fn tools_list(kind: Kind) -> ToolsList {
    ToolsList {
        tools: Tool::ALL
            .into_iter()
            .filter(|tool| tool.for_kind(kind))
            .map(Tool::definition)
            .collect(),
    }
}

/// A `tools/call` request with its arguments checked against the tool's schema.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolCall {
    /// `spawn`.
    Spawn(SpawnInput),
    /// `send`.
    Send(SendInput),
    /// `send_session`.
    SendSession(SendSessionInput),
    /// `status`.
    Status(StatusInput),
    /// `wait_for`.
    WaitFor(WaitForInput),
    /// `answer`.
    Answer(AnswerInput),
    /// `escalate`.
    Escalate(EscalateInput),
    /// `publish`.
    Publish(PublishInput),
    /// `overview`.
    Overview(OverviewInput),
    /// `command`.
    Command(CommandInput),
    /// `secrets`.
    Secrets(SecretsInput),
    /// `store_secret`.
    StoreSecret(StoreSecretInput),
    /// `request_secret`.
    RequestSecret(RequestSecretInput),
    /// `schedule`.
    Schedule(ScheduleInput),
    /// `remember`.
    Remember(RememberInput),
    /// `forget`.
    Forget(ForgetInput),
    /// `ledger`.
    Ledger(LedgerInput),
    /// `memory`.
    Memory(MemoryInput),
    /// `search_history`.
    SearchHistory(SearchHistoryInput),
    /// `start_session`.
    StartSession(StartSessionInput),
    /// `promote`.
    Promote(PromoteInput),
}

impl ToolCall {
    /// Parses a call's `arguments`; MCP lets a client omit them, which reads as `{}`.
    /// Malformed arguments fail with [`ErrorCode::InvalidArguments`].
    pub fn parse(tool: Tool, arguments: Option<Value>) -> Result<ToolCall, ToolError> {
        let arguments = arguments.unwrap_or_else(|| Value::Object(Map::new()));
        let command = arguments
            .pointer("/command/type")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let call = match tool {
            Tool::Spawn => serde_json::from_value(arguments).map(ToolCall::Spawn),
            Tool::Send => serde_json::from_value(arguments).map(ToolCall::Send),
            Tool::SendSession => serde_json::from_value(arguments).map(ToolCall::SendSession),
            Tool::Status => serde_json::from_value(arguments).map(ToolCall::Status),
            Tool::WaitFor => serde_json::from_value(arguments).map(ToolCall::WaitFor),
            Tool::Answer => serde_json::from_value(arguments).map(ToolCall::Answer),
            Tool::Escalate => serde_json::from_value(arguments).map(ToolCall::Escalate),
            Tool::Publish => serde_json::from_value(arguments).map(ToolCall::Publish),
            Tool::Overview => serde_json::from_value(arguments).map(ToolCall::Overview),
            Tool::Command => serde_json::from_value(arguments).map(ToolCall::Command),
            Tool::Secrets => serde_json::from_value(arguments).map(ToolCall::Secrets),
            Tool::StoreSecret if arguments.get("value").is_some() => {
                return Err(ToolError::new(
                    ErrorCode::InvalidArguments,
                    "store_secret never takes a value, so none passes through the \
                     conversation: name the file holding it with `from_file`, or, for a value \
                     the user has, ask them for it with `request_secret`",
                ));
            }
            Tool::StoreSecret => serde_json::from_value(arguments).map(ToolCall::StoreSecret),
            Tool::RequestSecret => serde_json::from_value(arguments).map(ToolCall::RequestSecret),
            Tool::Schedule => serde_json::from_value(arguments).map(ToolCall::Schedule),
            Tool::Remember => serde_json::from_value(arguments).map(ToolCall::Remember),
            Tool::Forget => serde_json::from_value(arguments).map(ToolCall::Forget),
            Tool::Ledger => serde_json::from_value(arguments).map(ToolCall::Ledger),
            Tool::Memory => serde_json::from_value(arguments).map(ToolCall::Memory),
            Tool::SearchHistory => serde_json::from_value(arguments).map(ToolCall::SearchHistory),
            Tool::StartSession => serde_json::from_value(arguments).map(ToolCall::StartSession),
            Tool::Promote => serde_json::from_value(arguments).map(ToolCall::Promote),
        };
        call.map_err(|error| {
            let mut message = error.to_string();
            if tool == Tool::Command
                && let Some((name, schema)) = command
                    .and_then(|name| commands().into_iter().find(|(known, _)| *known == name))
            {
                message.push_str(&format!("; the JSON Schema of `{name}` is {schema}"));
            }
            ToolError::new(ErrorCode::InvalidArguments, message)
        })
    }

    /// The tool called.
    pub fn tool(&self) -> Tool {
        match self {
            ToolCall::Spawn(_) => Tool::Spawn,
            ToolCall::Send(_) => Tool::Send,
            ToolCall::SendSession(_) => Tool::SendSession,
            ToolCall::Status(_) => Tool::Status,
            ToolCall::WaitFor(_) => Tool::WaitFor,
            ToolCall::Answer(_) => Tool::Answer,
            ToolCall::Escalate(_) => Tool::Escalate,
            ToolCall::Publish(_) => Tool::Publish,
            ToolCall::Overview(_) => Tool::Overview,
            ToolCall::Command(_) => Tool::Command,
            ToolCall::Secrets(_) => Tool::Secrets,
            ToolCall::StoreSecret(_) => Tool::StoreSecret,
            ToolCall::RequestSecret(_) => Tool::RequestSecret,
            ToolCall::Schedule(_) => Tool::Schedule,
            ToolCall::Remember(_) => Tool::Remember,
            ToolCall::Forget(_) => Tool::Forget,
            ToolCall::Ledger(_) => Tool::Ledger,
            ToolCall::Memory(_) => Tool::Memory,
            ToolCall::SearchHistory(_) => Tool::SearchHistory,
            ToolCall::StartSession(_) => Tool::StartSession,
            ToolCall::Promote(_) => Tool::Promote,
        }
    }
}

/// Stable code of a tool error; agents and tests match on it, so codes are never renamed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The arguments do not match the tool's schema, or break a limit it states.
    InvalidArguments,
    /// `spawn` was called by a child; children cannot spawn children.
    DepthExceeded,
    /// `spawn` asked for a provider outside the task's providers or a permission mode above the
    /// caller's own, `command` was refused: beyond the user's role, never run for an agent,
    /// or invalid for the daemon's state, or the user denied `store_secret`.
    NotAllowed,
    /// The session, question or approval request belongs to another session's task.
    NotYourChild,
    /// No such session, question, approval request or remembered fact.
    NotFound,
    /// The question or approval request was already answered, by a user or by the caller.
    AlreadyResolved,
    /// `spawn` found this host without capacity for another session's agent; retry after
    /// [`ToolError::retry_after_secs`].
    HostBusy,
    /// `publish` could not upload the artifact for its public link.
    UploadFailed,
    /// `secrets`, `store_secret`, `request_secret` or `schedule` found this host without a
    /// hub, or unable to reach it now.
    Unavailable,
    /// The daemon failed.
    Internal,
}

/// A failed tool call, returned to the agent as an MCP tool error so it can read it and adapt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolError {
    /// What failed.
    pub code: ErrorCode,
    /// What happened and what to do instead, for the agent.
    pub message: String,
    /// Seconds to wait before calling again; set for [`ErrorCode::HostBusy`] only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u32>,
}

impl ToolError {
    /// A tool error with its code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_secs: None,
        }
    }

    /// A [`ErrorCode::HostBusy`] error telling the agent to retry after `retry_after_secs`.
    pub fn host_busy(retry_after_secs: u32, message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::HostBusy,
            message: message.into(),
            retry_after_secs: Some(retry_after_secs),
        }
    }
}

/// MCP `tools/call` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    /// The result as text, for clients that ignore `structuredContent`: the same JSON.
    pub content: Vec<TextContent>,
    /// The tool's output, matching its `outputSchema`; absent on an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    /// Whether the call failed.
    #[serde(default)]
    pub is_error: bool,
}

/// MCP text content block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "text")]
pub struct TextContent {
    /// The text.
    pub text: String,
}

impl CallToolResult {
    /// A successful result carrying a tool's output, both as `structuredContent` and as text.
    pub fn success<T: Serialize>(output: &T) -> Result<Self, serde_json::Error> {
        let value = serde_json::to_value(output)?;
        Ok(Self {
            content: vec![TextContent {
                text: value.to_string(),
            }],
            structured_content: Some(value),
            is_error: false,
        })
    }
}

impl From<ToolError> for CallToolResult {
    /// An error result whose text is the error as JSON, `{"code": ..., "message": ...}`, with
    /// `retry_after_secs` when set. It carries no `structuredContent`, which would have to match
    /// the tool's `outputSchema`.
    fn from(error: ToolError) -> Self {
        let mut json = serde_json::json!({ "code": error.code, "message": error.message });
        if let Some(secs) = error.retry_after_secs {
            json["retry_after_secs"] = secs.into();
        }
        let text = json.to_string();
        Self {
            content: vec![TextContent { text }],
            structured_content: None,
            is_error: true,
        }
    }
}
