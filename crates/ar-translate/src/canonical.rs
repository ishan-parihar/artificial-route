//! Canonical, provider-neutral shapes.
//!
//! `docs/02` makes this the only place a provider wire format is understood:
//! inbound dialects land in [`CanonicalChat`], and outbound dialects are
//! rendered from it by [`crate::render_for_wire`]. Everything downstream
//! (`ar-exec`, `ar-route`, the cache key in `ar-cache`) speaks these types and
//! never a wire format.
//!
//! # Why these exist at all
//!
//! `ar-llm` has no bidirectional intermediate representation: its
//! `NormalizedMessage` is `Serialize`-only and documented as "an
//! observability representation, not a lossless wire format", and its
//! cross-provider path goes through `serde_json::Value`. So a canonical type
//! has to be defined here rather than reused. Keeping it *small* is the point:
//! a canonical type that could express a modality no adapter implements would
//! be a claim without an implementation.
//!
//! # Text and media
//!
//! Since P6 a turn carries two views, and the split is deliberate:
//! [`Msg::content`] is the joined text, for the text-only callers that read
//! nothing else; [`Msg::media`] holds every non-text part, verbatim. Media is
//! **not** re-encoded into a typed canonical variant because the upstream wire
//! shapes differ per dialect (`image_url` object vs. base64 `images` array vs.
//! Anthropic `source.base64`), and a lossy middle would either drop a field or
//! invent one. The part crosses this boundary unchanged and the media adapter
//! forwards it, which is also why a part type this build cannot route still
//! errors instead of vanishing.

use serde::{Deserialize, Serialize};

/// Who produced a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions that frame the conversation.
    System,
    /// Application instructions that take precedence over user turns.
    ///
    /// OpenAI-compatible chat and Responses wires name this role explicitly.
    /// Wires without a developer spelling render it through their instruction
    /// channel, never as a user turn.
    Developer,
    /// The end user.
    User,
    /// The model.
    Assistant,
    /// The output of a tool call, correlated by `tool_call_id`.
    Tool,
}

impl Role {
    /// The wire spelling of this role.
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Developer => "developer",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    /// Parses a wire role, returning `None` for one no provider accepts.
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "system" => Some(Self::System),
            "developer" => Some(Self::Developer),
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }
}

/// One canonical conversation turn.
///
/// Text lives in `content`; non-text parts live in `media` and are never folded
/// into it. The pair is not redundant: `content` is what a text-only caller
/// renders, and collapsing a base64 image into it is the silent corruption this
/// split exists to prevent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Msg {
    /// Author of the turn.
    pub role: Role,
    /// Turn text, with text parts joined on a newline. Empty when every part is
    /// media, and for a `tool` turn whose payload is not textual.
    pub content: String,
    /// Non-text parts, in wire order. Empty for a text-only turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<MediaPart>,
    /// Tool calls the model made in this turn. Empty for every turn but an
    /// assistant turn that called a tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// On a `tool` turn, the id of the call whose result this is. Without it
    /// an upstream cannot pair the result with the call it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Prior-turn reasoning this message carries, opaquely.
    ///
    /// Inbound adapters capture the provider's own reasoning spelling into
    /// [`ReasoningBlock`]s instead of dropping it (see the module docs on
    /// `docs/02`'s parity law: a silent drop is the failure this crate exists
    /// to prevent). Outbound renderers replay a block **only** onto the wire
    /// it was spelled for — `source_wire` matching the target — and strip it
    /// everywhere else, so reasoning never leaks across providers while a
    /// same-wire replay stays byte-faithful. Empty for every message that
    /// carried none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<ReasoningBlock>,
}

impl Msg {
    /// Builds a text-only message.
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            media: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: Vec::new(),
        }
    }
}

/// What shape a [`ReasoningBlock`]'s payload takes.
///
/// The kind is a hint for renderers that must place the payload somewhere
/// specific (a Gemini `thoughtSignature` belongs on a *part*, an OpenAI
/// `reasoning_content` is a message field); the payload itself is always the
/// provider's own spelling, verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningKind {
    /// Free-text thinking: OpenAI `reasoning_content`, Anthropic `thinking`,
    /// a Gemini `thought: true` part, a Responses in-content `reasoning` part.
    Text,
    /// Structured reasoning entries: OpenRouter `reasoning_details`, a
    /// Responses `reasoning` item or part.
    Details,
    /// An opaque signature binding reasoning to a specific wire part —
    /// Gemini's `thoughtSignature`.
    Signature,
    /// An opaque encrypted blob — Anthropic's `redacted_thinking`.
    Redacted,
}

/// One opaque, provider-tagged reasoning carrier on a [`Msg`].
///
/// Contract B (ARCH-01 D8): reasoning is never interpreted — `payload` is the
/// provider's own JSON spelling, stored verbatim so a same-wire replay is
/// byte-faithful and a cross-wire render can drop it without loss. The tags
/// exist so the outbound renderers can decide replay-vs-strip without
/// re-deriving provenance:
///
/// * `source_wire` — the inbound dialect the payload is spelled in
///   (`"openai"`, `"anthropic"`, `"gemini"`, `"responses"`). A renderer
///   replays a block only when this matches its own wire family.
/// * `source_provider` — the upstream provider that produced the reasoning,
///   when the inbound path could name one. Request-side translation sees the
///   *client's* dialect, not the originating provider, so this is `None` on
///   the request path today; it is carried so a response-side or
///   provider-aware caller can tag it without a shape change.
/// * `kind` — see [`ReasoningKind`].
/// * `payload` — the provider's spelling, verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    /// The inbound wire dialect the payload is spelled in.
    pub source_wire: String,
    /// The upstream provider that produced the reasoning, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_provider: Option<String>,
    /// What shape the payload takes.
    pub kind: ReasoningKind,
    /// The provider's own spelling of the reasoning, verbatim.
    pub payload: serde_json::Value,
}

/// One tool call the model made, carried so a later turn can refer to it.
///
/// `arguments` is parsed JSON, not the string OpenAI sends: Anthropic and Gemini
/// take an object, and a string-typed canonical field would make every renderer
/// re-parse it. The OpenAI renderer serializes it back to a string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Correlation id; the `tool` turn that answers this call repeats it.
    pub id: String,
    /// The tool the model called.
    pub name: String,
    /// The arguments the model produced, as a JSON value.
    pub arguments: serde_json::Value,
    /// The namespace the tool was called under, when it was declared in one.
    ///
    /// A client that groups tools into namespaces (Codex does) resolves an
    /// incoming call by `(namespace, name)`, so the namespace has to travel
    /// with the call: without it the client looks the name up in its default
    /// namespace, does not find it, and refuses the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Gemini `thoughtSignature` bound to this specific call.
    ///
    /// Gemini 3 signs each `functionCall` part and rejects a replayed call
    /// whose signature is missing or mismatched, so the signature has to
    /// travel *with the call* — a message-level reasoning block cannot say
    /// which call it belongs to. `None` on every other wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

/// One non-text content part, carried across the canonical boundary unchanged.
///
/// `body` is every field of the inbound part except its discriminator, held as
/// raw JSON. Re-encoding it into a typed variant is what this deliberately does
/// not do: the same concept is an `{"url":…}` object on OpenAI, a base64
/// string array on Ollama and a nested `source` on Anthropic, and a shared
/// canonical shape would have to invent a spelling for two of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaPart {
    /// Wire discriminator, e.g. `image_url`, `input_audio`, `tool_use`.
    pub kind: String,
    /// The rest of the part, exactly as received.
    pub body: serde_json::Value,
}

impl MediaPart {
    /// Builds a media part from its discriminator and remaining fields.
    pub fn new(kind: impl Into<String>, body: serde_json::Value) -> Self {
        Self {
            kind: kind.into(),
            body,
        }
    }

    /// Rebuilds the original wire object: `{"type": kind, ..body}`.
    ///
    /// This is what makes the part *passthrough* rather than merely preserved —
    /// the upstream receives the bytes the client sent.
    #[must_use]
    pub fn to_wire(&self) -> serde_json::Value {
        let mut map = match &self.body {
            serde_json::Value::Object(fields) => fields.clone(),
            // A non-object body cannot carry a `type` alongside it, so it is
            // preserved under the part's own name instead of being dropped.
            other => {
                return serde_json::json!({
                    "type": self.kind,
                    self.kind.as_str(): other,
                });
            }
        };
        map.insert(
            "type".to_owned(),
            serde_json::Value::String(self.kind.clone()),
        );
        serde_json::Value::Object(map)
    }
}

/// A chat request in the canonical shape `ar-exec` posts upstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalChat {
    /// Provider-native model id, as requested.
    pub model: String,
    /// Conversation turns, in order.
    pub messages: Vec<Msg>,
    /// Sampling temperature, when the caller set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Output token ceiling, when the caller set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Whether the caller asked for incremental delivery. Absent means no: an
    /// OpenAI client that omits `stream` is asking for a whole reply, and the
    /// non-OpenAI renderers must decode that the same way.
    #[serde(default)]
    pub stream: bool,
    /// Tools the model may call, declared by the caller. Empty when none were.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<CanonicalTool>,
    /// Which tool the model must or may call. `None` leaves the choice to each
    /// upstream's own default, which is what an absent `tool_choice` means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// How hard the caller asked the model to think, when it said so.
    ///
    /// Codex sends this as `reasoning: {"effort": "medium", "summary": "auto"}`
    /// on every request. It is not decoration: the effort changes what the
    /// upstream is asked to produce, so dropping it silently answers a harder
    /// question with an easier one. Only the effort is carried — the summary
    /// asks for a *reasoning trace* in the reply, which this build does not
    /// render back to a client (see the `reframe` module's note on
    /// `reasoning_content`), so carrying it would promise something the reply
    /// path cannot deliver.
    ///
    /// The field is serialised under its canonical name, not the wire's
    /// `reasoning`. The canonical body is what `ar-server` hands `ar-exec`,
    /// and `ar-exec` reads it back into a `CanonicalChat` before rendering it
    /// for the upstream — so a body that spelled the field `reasoning` would
    /// not survive that crossing, and the effort would be lost exactly where
    /// it matters. Each wire renderer maps it to that wire's own spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// How hard the caller asked the model to think.
///
/// The Responses wire spells the effort as a bare string inside a
/// `reasoning` object, the OpenAI chat wire as the top-level
/// `reasoning_effort` string, and Anthropic as a `thinking.budget_tokens`
/// budget. This is the one shape all three reduce
/// to, and it is carried as an enum so an effort this build does not know is
/// refused at the edge rather than quietly mapped onto the nearest one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// The lowest setting, for a fast answer.
    Minimal,
    /// A little thinking.
    Low,
    /// The middle setting.
    Medium,
    /// A lot of thinking.
    High,
}

impl ReasoningEffort {
    /// The effort as the OpenAI chat wire spells it.
    #[must_use]
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// One callable tool, in the one shape every dialect reduces to: a name, an
/// optional description, and a JSON Schema for the arguments.
///
/// `parameters` is carried as the schema the caller wrote. Each renderer picks
/// its own key for it (`parameters`, `input_schema`), and none rewrites the
/// schema, so a constraint the caller set reaches the upstream unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalTool {
    /// The name the model calls the tool by.
    pub name: String,
    /// What the tool does, for the model's benefit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema for the arguments, exactly as declared.
    pub parameters: serde_json::Value,
    /// The namespace the tool was declared under, when it was declared in one.
    ///
    /// No wire in the registry speaks a namespace container, so a namespaced
    /// declaration is flattened into one flat function whose name carries the
    /// namespace. The namespace is kept here so the reply can put it back: a
    /// client that groups tools resolves a call by `(namespace, name)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl CanonicalTool {
    /// The name an upstream sees: the flat name, carrying the namespace when
    /// the tool was declared in one.
    ///
    /// The join is `namespace__name`. The split is driven by the *declared*
    /// namespaces rather than by parsing the flat name, so a name that already
    /// contains `__` (`_web_run`, `mcp__serena`) round-trips exactly.
    #[must_use]
    pub fn flat_name(&self) -> String {
        match self.namespace.as_deref() {
            Some(namespace) => format!("{namespace}__{}", self.name),
            None => self.name.clone(),
        }
    }
}

impl ToolCall {
    /// The name an upstream sees: the flat name, carrying the namespace when
    /// the call was made under one.
    ///
    /// The join is `namespace__name`, the same join [`CanonicalTool::flat_name`]
    /// uses for the declaration, so a call round-trips: the upstream echoes the
    /// flat name back and the reply path splits it on the **declared**
    /// namespaces, not on any `__` in the name.
    #[must_use]
    pub fn flat_name(&self) -> String {
        match self.namespace.as_deref() {
            Some(namespace) => format!("{namespace}__{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// Which tool the model is steered toward.
///
/// `Required` is "must call some tool" and `Named` is "must call this one".
/// Dialects spell these differently (`required` vs `any` vs `ANY`), and each
/// renderer maps the variant to its own spelling; none invents a fifth state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model decides whether to call a tool.
    Auto,
    /// The model must not call a tool.
    None,
    /// The model must call some tool.
    Required,
    /// The model must call the tool with this name.
    Named(String),
}

/// Renders `chat` as an OpenAI chat-completions request body.
///
/// This is the outbound counterpart of [`crate::to_canonical`], and the seam the
/// server stream posts upstream from. `Vec<u8>` rather than `serde_json::Value`
/// because the consumer writes these bytes straight to a request body: there is
/// no second consumer for a typed struct to stay in sync with, and the value
/// would only be serialized once anyway.
///
/// # Two properties the OpenAI wire does not forgive
///
/// **No explicit nulls.** `temperature: null` is not "unset" to a strict
/// upstream — several reject the body outright. Every optional field is
/// therefore *omitted* when absent, which is what
/// `#[serde(skip_serializing_if = "Option::is_none")]` on
/// [`CanonicalChat`] and [`Msg::media`] buys, and what
/// [`render_openai_message`] does by construction.
///
/// **Media goes in `content`, never beside it.** A turn's non-text parts are
/// rendered through [`MediaPart::to_wire`] and spliced into a content-part array
/// alongside the turn's text. There is deliberately no `media` key: no OpenAI
/// provider reads one, and a part smuggled under an invented key is a request
/// the upstream accepts while silently ignoring the image — the exact failure a
/// vision request must not have.
///
/// ```
/// use ar_translate::{CanonicalChat, Msg, Role, render_openai_body};
///
/// let chat = CanonicalChat {
///     model: "gpt-5.4".to_owned(),
///     messages: vec![Msg::new(Role::User, "hi")],
///     temperature: None,
///     max_tokens: None,
///     stream: true,
///     tools: vec![],
///     tool_choice: None,
///     reasoning_effort: None,
/// };
/// let body = String::from_utf8(render_openai_body(&chat)).unwrap();
///
/// assert!(!body.contains("temperature"), "an absent field must be absent: {body}");
/// assert!(!body.contains("max_tokens"), "an absent field must be absent: {body}");
/// ```
///
/// # What this drops, and why that is the honest failure
///
/// Canonical is deliberately small, and a canonical type that could express a
/// field no adapter routes would be a claim without an implementation. So the
/// inbound dialects parse these and canonical has nowhere to put them:
///
/// * Tool declarations and tool calls are carried ([`CanonicalTool`],
///   [`ToolCall`], `tool_choice`) on every dialect that declares them. An
///   Anthropic `tool_use` or Gemini `functionCall` in history is read as a
///   [`ToolCall`] and rendered back out on any wire that takes one. A call with
///   no id or name crosses as a carried [`MediaPart`] instead, since no result
///   can be correlated to it.
/// * `top_p` — parsed by two inbound adapters (`OllamaOptions::top_p`,
///   `GeminiGenerationConfig::top_p`), no canonical field. Sampling becomes
///   temperature-only upstream.
/// * `stop` / `stop_sequences` — parsed by no inbound adapter. Output runs to
///   `max_tokens` or the model's own end of turn.
/// * `n` — multiple candidates are not a canonical concept; one request yields
///   one response, and the renderer's `choices` is a single index-0 entry.
///
/// Each is a request capability this build does not have, and each is visible
/// rather than silently substituted. The samplers, `stop` and `n` each need
/// their own canonical field before a renderer can read them; re-add them
/// here and in the per-wire renderers alongside it.
#[must_use]
pub fn render_openai_body(chat: &CanonicalChat) -> Vec<u8> {
    let messages: Vec<serde_json::Value> =
        chat.messages.iter().map(render_openai_message).collect();

    // Built as a map rather than a `json!` literal on purpose: `json!` writes
    // `Option::None` as an explicit `null`, which is the defect this function
    // exists to remove. Insertion is the omission.
    let mut body = serde_json::Map::with_capacity(7);
    body.insert("model".to_owned(), chat.model.as_str().into());
    body.insert("messages".to_owned(), serde_json::Value::Array(messages));
    body.insert("stream".to_owned(), chat.stream.into());
    if let Some(temperature) = chat.temperature {
        body.insert("temperature".to_owned(), temperature.into());
    }
    if let Some(max_tokens) = chat.max_tokens {
        body.insert("max_tokens".to_owned(), max_tokens.into());
    }
    if !chat.tools.is_empty() {
        let tools = chat.tools.iter().map(openai_tool).collect();
        body.insert("tools".to_owned(), serde_json::Value::Array(tools));
    }
    if let Some(choice) = &chat.tool_choice {
        body.insert("tool_choice".to_owned(), openai_tool_choice(choice));
    }
    if let Some(effort) = chat.reasoning_effort {
        // `reasoning_effort` is already the chat-completions spelling, so the
        // canonical body carries it under the name the OpenAI wire reads.
        // [`crate::render_openai_wire_body`] is the same bytes; the Responses
        // renderer is the one that re-spells it into the `reasoning` envelope.
        body.insert(
            "reasoning_effort".to_owned(),
            serde_json::json!(effort.as_wire()),
        );
    }

    // `to_vec` on strings, integers, bools and already-valid `Value`s cannot
    // fail, so the fallback exists only to keep a request path free of `panic!`.
    serde_json::to_vec(&serde_json::Value::Object(body)).unwrap_or_else(|err| {
        // Emitting a body the upstream rejects with a 400 naming the problem
        // beats a 500: a 500 here reads as "the proxy broke" and sends an
        // operator to the wrong dashboard.
        serde_json::to_vec(&serde_json::json!({
            "error": { "message": format!("could not render canonical chat: {err}") },
        }))
        .unwrap_or_default()
    })
}

/// Renders one canonical turn as an OpenAI message object.
///
/// The branch is on "does this turn have any media", not on "is there text": a
/// media-only turn still emits a content array, because a bare string would drop
/// the part.
fn render_openai_message(msg: &Msg) -> serde_json::Value {
    let mut map = serde_json::Map::with_capacity(4);
    map.insert("role".to_owned(), msg.role.as_wire().into());
    if let Some(id) = msg.tool_call_id.as_deref() {
        map.insert("tool_call_id".to_owned(), id.into());
    }

    if msg.media.is_empty() {
        // A turn that only called tools has no content. Omitting the key is the
        // honest spelling; `""` would claim the model said nothing at all.
        if !msg.content.is_empty() || msg.tool_calls.is_empty() {
            map.insert("content".to_owned(), msg.content.clone().into());
        }
    } else {
        let mut parts: Vec<serde_json::Value> = Vec::with_capacity(msg.media.len() + 1);
        if !msg.content.is_empty() {
            parts.push(serde_json::json!({ "type": "text", "text": msg.content }));
        }
        // The single media renderer, unchanged. A part this build cannot route never
        // reaches here — inbound adapters reject it — so every `to_wire` result is
        // the dialect's own spelling, and the upstream sees exactly what the client
        // sent.
        parts.extend(msg.media.iter().map(MediaPart::to_wire));
        map.insert("content".to_owned(), serde_json::Value::Array(parts));
    }

    if !msg.tool_calls.is_empty() {
        let calls = msg.tool_calls.iter().map(openai_tool_call).collect();
        map.insert("tool_calls".to_owned(), serde_json::Value::Array(calls));
    }

    // Reasoning replays only onto the wire that spelled it: an `openai`-
    // sourced `reasoning_content` / `reasoning_details` is meaningless — and
    // on strict upstreams, a 422 — anywhere else, so every other `source_wire`
    // is stripped here by simply not being read.
    for block in &msg.reasoning {
        if block.source_wire != "openai" {
            continue;
        }
        match block.kind {
            ReasoningKind::Text => {
                map.insert("reasoning_content".to_owned(), block.payload.clone());
            }
            ReasoningKind::Details => {
                map.insert("reasoning_details".to_owned(), block.payload.clone());
            }
            ReasoningKind::Signature | ReasoningKind::Redacted => {}
        }
    }
    serde_json::Value::Object(map)
}

/// One assistant tool call in OpenAI's spelling, where `arguments` is a JSON
/// string rather than an object.
pub(crate) fn openai_tool_call(call: &ToolCall) -> serde_json::Value {
    serde_json::json!({
        "id": call.id,
        "type": "function",
        "function": { "name": call.flat_name(), "arguments": call.arguments.to_string() },
    })
}

/// One declared tool in OpenAI's `tools` spelling: a `function` wrapper around
/// the same name, description and schema.
pub(crate) fn openai_tool(tool: &CanonicalTool) -> serde_json::Value {
    let mut function = serde_json::Map::with_capacity(3);
    function.insert("name".to_owned(), tool.flat_name().into());
    if let Some(description) = &tool.description {
        function.insert("description".to_owned(), description.as_str().into());
    }
    function.insert("parameters".to_owned(), tool.parameters.clone());
    serde_json::json!({ "type": "function", "function": function })
}

/// OpenAI's `tool_choice`: a keyword, or a named function.
pub(crate) fn openai_tool_choice(choice: &ToolChoice) -> serde_json::Value {
    match choice {
        ToolChoice::Auto => "auto".into(),
        ToolChoice::None => "none".into(),
        ToolChoice::Required => "required".into(),
        ToolChoice::Named(name) => {
            serde_json::json!({ "type": "function", "function": { "name": name } })
        }
    }
}

/// Why generation stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Natural end of turn or a matched stop sequence.
    Stop,
    /// The output token ceiling was reached.
    Length,
    /// The model emitted a tool call.
    ToolCalls,
    /// A provider-side safety filter stopped generation.
    ContentFilter,
}

impl FinishReason {
    /// The wire spelling of this reason.
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolCalls => "tool_calls",
            Self::ContentFilter => "content_filter",
        }
    }
}

/// Token accounting for one completed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens consumed by the prompt.
    pub prompt_tokens: u32,
    /// Tokens produced by the model.
    pub completion_tokens: u32,
    /// Sum of both.
    pub total_tokens: u32,
}

/// A completed, non-streaming response in canonical shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalResponse {
    /// Provider-assigned response id.
    pub id: String,
    /// Model that produced the response.
    pub model: String,
    /// Unix creation timestamp, seconds.
    pub created: u64,
    /// The assistant turn.
    pub message: Msg,
    /// Why generation stopped.
    pub finish_reason: FinishReason,
    /// Token accounting.
    pub usage: Usage,
}
