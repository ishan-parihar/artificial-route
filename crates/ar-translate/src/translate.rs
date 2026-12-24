//! Translation between the four inbound wires, the canonical shape, and the
//! eight provider wires.
//!
//! Dispatch is generic over the inbound type, so a call site monomorphises and
//! the compiler inlines the conversion; there is no `dyn` translator table.
//! `docs/02` calls this crate "highest leverage", which is why every dialect in
//! either direction is one small function or one `impl ArTranslate<In>` rather
//! than a registered strategy.
//!
//! # The four inbound dialects
//!
//! `docs/02` deferred Anthropic Messages, Ollama and Responses inbound to P2,
//! and Gemini arrived with the vision family. They landed as more impls of the
//! same trait, not as a new abstraction — one canonical type, four markers:
//!
//! | Dialect | Marker | Wire | What the conversion actually does |
//! |---|---|---|---|
//! | Anthropic Messages | [`AnthropicInbound`] | `POST /v1/messages` | hoists `system` into a leading system turn; `tool_result` blocks become [`Role::Tool`] turns |
//! | Responses | [`ResponsesInbound`] | `POST /v1/responses` | hoists `instructions` into a system turn; `{input, instructions}` become a message array |
//! | Ollama | [`OllamaInbound`] | `POST /api/chat` | hoists the top-level `system` string; `options.num_predict` becomes `max_tokens` |
//! | Gemini | [`GeminiInbound`] | `POST /v1beta/models/{model}:generateContent` | hoists `systemInstruction` into a leading system turn; `functionResponse` parts become [`Role::Tool`] turns hoisted ahead of their turn; `inlineData` and `functionCall` cross as carried parts |
//!
//! The outbound direction is [`crate::OutboundWire`]: one renderer per provider
//! wire, reached through [`crate::render_for_wire`], and named as [`Pair`]
//! variants too — so one registry names every cell this build answers in either
//! direction.
//!
//! # Media, and what is still rejected
//!
//! Since P6 a turn carries its non-text parts in [`crate::Msg::media`],
//! verbatim: `image_url` / `input_image` / `image` / `images` and
//! `input_audio` / `audio` route to the vision and audio adapters. An Anthropic
//! `tool_use` or Gemini `functionCall` is read as a canonical [`crate::ToolCall`],
//! and the result that answers it carries the matching `tool_call_id`. The
//! remaining parts cross as carried parts, and their upstream shapes differ per
//! dialect, so nothing is re-encoded — see [`crate::MediaPart`].
//!
//! A part naming *no* modality still raises [`TranslateError::UnsupportedPart`]
//! rather than being dropped. Unrecognised is not routable, and a silent drop
//! is the failure this whole path exists to prevent.
//!
//! # Fail loud on an unimplemented pair
//!
//! The reference (`../OmniRoute/open-sse/translator/`) registers a 5x5 dialect
//! matrix and answers every cell. This build implements six of them, and
//! [`supported_pairs`] is the list. Anything outside it returns
//! [`TranslateError::UnsupportedPair`] naming the pair — the alternative the
//! red-team report flagged was a caller reaching for a conversion that does not
//! exist and forwarding whatever shape it had, which reaches the upstream as a
//! plausible-looking body that says the wrong thing.

use serde_json::json;

use crate::anthropic::{
    AnthropicBlock, AnthropicBlockContent, AnthropicContent, AnthropicMessages,
};
use crate::canonical::{
    CanonicalChat, CanonicalResponse, FinishReason, MediaPart, Msg, ReasoningBlock, ReasoningKind,
    Role, ToolCall, Usage,
};
use crate::gemini::{GeminiChat, GeminiContent, GeminiPart};
use crate::media::Modality;
use crate::ollama::OllamaChat;
use crate::openai::{OpenAIChat, OpenAIContent};
use crate::responses::{ResponsesApi, ResponsesInput, ResponsesItem, ResponsesItemContent};

/// One dialect conversion this crate can perform.
///
/// The enum holds **only what exists**. A pair with no implementation is not a
/// variant — it is a [`MissingPair`], a named cell with a reference file — so
/// there is no way to hold a `Pair` and dispatch on it into a conversion that was
/// never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pair {
    /// `POST /v1/chat/completions` request -> canonical.
    OpenaiToCanonical,
    /// `POST /v1/messages` request -> canonical.
    AnthropicToCanonical,
    /// `POST /v1/responses` request -> canonical.
    ResponsesToCanonical,
    /// `POST /api/chat` request -> canonical.
    OllamaToCanonical,
    /// `POST /v1beta/models/{model}:generateContent` request -> canonical.
    GeminiToCanonical,
    /// canonical response -> `chat.completion` JSON.
    CanonicalToOpenai,
    /// canonical chat -> Anthropic Messages request body.
    CanonicalToClaude,
    /// canonical chat -> OpenAI Responses request body.
    CanonicalToResponses,
    /// canonical chat -> Gemini `generateContent` request body. Also the
    /// antigravity body: the reference registers one function under both names, so
    /// the cell is one and `OutboundWire` carries two spellings of it.
    CanonicalToGemini,
    /// canonical chat -> Cursor ask/agent request body.
    CanonicalToCursor,
    /// canonical chat -> CLOVA Studio v3 request body.
    CanonicalToClova,
    /// canonical chat -> Kiro `conversationState` request body.
    CanonicalToKiro,
    /// canonical chat -> AWS Bedrock Converse request body.
    CanonicalToBedrock,
    /// canonical chat -> GitLab Duo `code_suggestions` request body.
    CanonicalToGitlab,
    /// canonical response -> Anthropic Messages response object.
    CanonicalToClaudeResponse,
    /// canonical response -> OpenAI Responses response object.
    CanonicalToResponsesResponse,
    /// canonical response -> Gemini `GenerateContentResponse` object, with the
    /// `GenerateContentResponse` SSE framing for streams.
    CanonicalToGeminiResponse,
}

impl Pair {
    /// Every pair, in declaration order. The single source both
    /// [`supported_pairs`] and [`pair_named`] read, so the enum and the registry
    /// cannot drift apart.
    pub const ALL: &'static [Self] = &[
        Self::OpenaiToCanonical,
        Self::AnthropicToCanonical,
        Self::ResponsesToCanonical,
        Self::OllamaToCanonical,
        Self::GeminiToCanonical,
        Self::CanonicalToOpenai,
        Self::CanonicalToClaude,
        Self::CanonicalToResponses,
        Self::CanonicalToGemini,
        Self::CanonicalToCursor,
        Self::CanonicalToClova,
        Self::CanonicalToKiro,
        Self::CanonicalToBedrock,
        Self::CanonicalToGitlab,
        Self::CanonicalToClaudeResponse,
        Self::CanonicalToResponsesResponse,
        Self::CanonicalToGeminiResponse,
    ];

    /// The stable `source-to-target` name, as it appears in
    /// [`TranslateError::UnsupportedPair`] and in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiToCanonical => "openai-to-canonical",
            Self::AnthropicToCanonical => "anthropic-to-canonical",
            Self::ResponsesToCanonical => "responses-to-canonical",
            Self::OllamaToCanonical => "ollama-to-canonical",
            Self::GeminiToCanonical => "gemini-to-canonical",
            Self::CanonicalToOpenai => "canonical-to-openai",
            Self::CanonicalToClaude => "canonical-to-claude",
            Self::CanonicalToResponses => "canonical-to-openai-responses",
            Self::CanonicalToGemini => "canonical-to-gemini",
            Self::CanonicalToCursor => "canonical-to-cursor",
            Self::CanonicalToClova => "canonical-to-clova",
            Self::CanonicalToKiro => "canonical-to-kiro",
            Self::CanonicalToBedrock => "canonical-to-bedrock",
            Self::CanonicalToGitlab => "canonical-to-gitlab",
            Self::CanonicalToClaudeResponse => "canonical-to-claude-response",
            Self::CanonicalToResponsesResponse => "canonical-to-responses-response",
            Self::CanonicalToGeminiResponse => "canonical-to-gemini-response",
        }
    }
}

impl std::fmt::Display for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The dialect conversions this build implements.
///
/// The registry exists so an unimplemented pair is a *typed* miss rather than a
/// missing function a caller discovers only by reaching for it and forwarding
/// whatever shape it had — which reaches the upstream as a plausible-looking
/// body that quietly says the wrong thing.
///
/// ```
/// use ar_translate::{pair_named, supported_pairs};
///
/// assert!(!supported_pairs().is_empty());
/// assert!(pair_named("openai-to-canonical").is_ok());
/// assert!(pair_named("canonical-to-claude").is_ok());
/// assert!(pair_named("claude-to-gemini").is_err());
/// ```
#[must_use]
pub fn supported_pairs() -> &'static [Pair] {
    Pair::ALL
}

/// Resolves a reference matrix cell name to a [`Pair`].
///
/// This is the fail-loud entry point: dialect detection produces a *name*, and
/// anything this build does not implement — including every cell
/// [`missing_pairs`] names — comes back as [`TranslateError::UnsupportedPair`]
/// naming what was asked for, rather than proceeding with a conversion that does
/// not exist.
///
/// # Errors
///
/// [`TranslateError::UnsupportedPair`] when `name` is not in
/// [`supported_pairs`]. Matching is case-insensitive, because the names are
/// operator-facing and reach a log line or a header.
pub fn pair_named(name: &str) -> Result<Pair, TranslateError> {
    Pair::ALL
        .iter()
        .copied()
        .find(|pair| pair.as_str().eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| TranslateError::UnsupportedPair {
            pair: name.trim().to_owned(),
        })
}

/// A cell in the reference's dialect matrix that this build does **not**
/// implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingPair {
    /// The cell's `source-to-target` name, as `pair_named` is called with it.
    pub name: &'static str,
    /// The OmniRoute file to read when the cell is taken on.
    ///
    /// Carried as data rather than prose so the coverage test can hold this
    /// build to it: deleting an entry without implementing the pair fails a
    /// test, which is the only thing stopping the list from quietly becoming a
    /// wish list.
    pub reference: &'static str,
}

/// The reference cells this build does not implement.
///
/// Derived from the `register(...)` calls in
/// `../OmniRoute/open-sse/translator/{request,response}/`, read against
/// `formats.ts`, minus the seventeen in [`supported_pairs`]. Two adjustments to
/// that raw list, both stated so the count is traceable rather than asserted:
///
/// * `antigravity` is `gemini` under a second dialect name — the reference
///   registers the *same function* for both — so its four cells are omitted here
///   and their `reference` is the gemini file. Implementing one implements the
///   other; listing both would inflate the count without adding a cell.
/// * `ollama` is not registered in `translator/` at all; its inbound adapter is
///   [`Pair::OllamaToCanonical`] and its outbound response lives at
///   `open-sse/utils/ollamaTransform.ts`, outside the matrix.
///
/// # What is left, and why
///
/// * Every cell whose reference mapper is a **chunk-level state machine**:
///   `canonical-to-claude-response` needs block-index allocation, incremental
///   tool-call argument accumulation and deferred terminal emission, and this
///   crate's response mapper is non-streaming so there is no cross-chunk state
///   to accumulate into. The non-streaming response mappers that *were* ported
///   — the Claude, Responses and Gemini envelopes — are ported as envelopes;
///   Gemini's streaming half is [`crate::GeminiSseEncoder`], which the
///   `ar-server` re-framer drives chunk by chunk.
/// * `canonical-to-responses-response`'s tool items, for the same reason:
///   canonical carries no tool registry to emit a `function_call` item from.
/// * **Every remaining `*-to-openai` response cell.** These are the *response*
///   direction: a provider's SSE body has to be re-framed into the INBOUND
///   dialect. `ar-server/src/reframe.rs` does that for the streams that arrive
///   OpenAI-shaped; every other wire still relays its own framing (see
///   `ar-server/src/exec.rs`). Six of them — `cursor-response-to-openai` in
///   particular — are a no-op in the reference itself, because the executor
///   already emits OpenAI frames; the other five are the chunk-level state
///   machines above. They stay named here rather than half-ported: a partial
///   re-framer drops tool calls.
/// * `claude-to-gemini` — a cross-dialect hop with no hub. Canonical *is* the hub
///   here, so this cell is claude-to-canonical then canonical-to-gemini, both of
///   which are implemented, and it needs nothing of its own.
#[must_use]
pub fn missing_pairs() -> &'static [MissingPair] {
    &[
        // ── Response direction: a provider's wire -> the inbound dialect ──
        // Each is a re-framer over the response stream. `ar-server/src/reframe.rs`
        // re-frames the streams that arrive OpenAI-shaped (the OpenAI wire, Bedrock,
        // GitLab); any other provider's stream still relays in its own framing.
        MissingPair {
            name: "claude-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/claude-to-openai.ts",
        },
        MissingPair {
            name: "gemini-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/gemini-to-openai.ts",
        },
        MissingPair {
            name: "responses-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/openai-responses.ts",
        },
        MissingPair {
            name: "kiro-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/kiro-to-openai.ts",
        },
        MissingPair {
            name: "cursor-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/cursor-to-openai.ts (a passthrough in the reference too: the executor already emits OpenAI chunks, so the cell is empty only because ar's relay has no re-framing stage)",
        },
        MissingPair {
            name: "clova-response-to-openai",
            reference: "OmniRoute/open-sse/translator/response/clova-to-openai.ts",
        },
        // ── Response direction: canonical response -> a non-OpenAI inbound wire ──
        // Both reference mappers are chunk-level state machines: block-index
        // allocation, incremental tool-call argument accumulation, deferred
        // terminal emission until a trailing usage-only chunk arrives. The
        // non-streaming envelopes are ported here. The streaming re-framers live in
        // `ar-server/src/reframe.rs` for OpenAI-shaped upstreams, outside this matrix.
        MissingPair {
            name: "canonical-to-claude-response-stream",
            reference: "OmniRoute/open-sse/translator/response/openai-to-claude.ts",
        },
        MissingPair {
            name: "canonical-to-responses-response-stream",
            reference: "OmniRoute/open-sse/translator/response/openai-responses.ts + responsesToolItem.ts",
        },
        MissingPair {
            name: "canonical-to-ollama-response",
            reference: "OmniRoute/open-sse/utils/ollamaTransform.ts (outside translator/, so not a registered matrix cell)",
        },
        // ── Cross-dialect hop with no hub of its own ──
        MissingPair {
            name: "claude-to-gemini",
            reference: "OmniRoute/open-sse/translator/request/claude-to-gemini.ts (canonical is the hub: claude-to-canonical then canonical-to-gemini, both implemented)",
        },
    ]
}

/// Ways a canonical translation can fail.
#[derive(Debug, thiserror::Error)]
pub enum TranslateError {
    /// The request named no model.
    #[error("request model must not be empty")]
    EmptyModel,
    /// The request carried no messages.
    #[error("request carries no messages")]
    EmptyMessages,
    /// A message used a role no provider accepts.
    #[error("unrecognised message role: {role:?}")]
    UnknownRole {
        /// The offending wire role, verbatim.
        role: String,
    },
    /// A message used a content part this build cannot translate.
    #[error("unsupported content part type {kind:?}: not a routed modality")]
    UnsupportedPart {
        /// The offending part discriminator, verbatim.
        kind: String,
    },
    /// The requested conversion is not implemented by this build.
    ///
    /// Fail-loud by construction: a caller reaching for a dialect cell this crate
    /// has no conversion for gets this, naming the cell, instead of forwarding
    /// whatever shape it had. See [`missing_pairs`] for the cell and the
    /// reference file that implements it.
    #[error("dialect pair {pair:?} is not implemented by this build")]
    UnsupportedPair {
        /// The requested cell name, verbatim.
        pair: String,
    },
    /// A tool declaration, tool choice or tool call is malformed.
    #[error("invalid tool: {reason}")]
    InvalidTool {
        /// What is wrong with it. Never the arguments themselves.
        reason: String,
    },
    /// A tool this build does not run (a built-in such as web search). Refused,
    /// because a declaration that is dropped is a tool the model never sees.
    #[error("unsupported tool type {kind:?}: this build does not run it")]
    UnsupportedTool {
        /// The tool's type or built-in key, verbatim.
        kind: String,
    },
}

/// Inbound wire -> canonical.
///
/// Generic over `In` so the impl is static: `OpenAiInbound::to_canonical(chat)`
pub trait ArTranslate<In> {
    /// Normalises one inbound request into canonical shape.
    fn to_canonical(input: In) -> Result<CanonicalChat, TranslateError>;
}

/// The P0 inbound adapter: OpenAI chat completions.
///
/// A zero-sized marker rather than a value, so the trait stays generic and
/// there is no vtable to build. Each additional dialect is the same shape: a
/// zero-sized marker and one `impl`.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiInbound;

/// The P2 inbound adapter: Anthropic Messages (`POST /v1/messages`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicInbound;

/// The P2 inbound adapter: OpenAI Responses (`POST /v1/responses`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ResponsesInbound;

/// The P2 inbound adapter: Ollama chat (`POST /api/chat`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OllamaInbound;

/// The Gemini inbound adapter: `generateContent`.
///
/// A fifth marker in the same shape as the other four — the dialect's model id
/// comes off the URL path rather than the body, which is why
/// [`gemini_to_canonical`] takes the extracted id rather than reading it from the
/// JSON.
#[derive(Debug, Clone, Copy, Default)]
pub struct GeminiInbound;

impl ArTranslate<OpenAIChat> for OpenAiInbound {
    fn to_canonical(input: OpenAIChat) -> Result<CanonicalChat, TranslateError> {
        if input.model.trim().is_empty() {
            return Err(TranslateError::EmptyModel);
        }
        if input.messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        let messages = input
            .messages
            .into_iter()
            .map(msg_to_canonical)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(CanonicalChat {
            model: input.model,
            messages,
            temperature: input.temperature,
            max_tokens: input.max_tokens.or(input.max_completion_tokens),
            stream: input.stream.unwrap_or(false),
            tools: crate::tools::openai_tools(&input.rest)?,
            tool_choice: crate::tools::openai_tool_choice(&input.rest)?,
            reasoning_effort: crate::tools::openai_reasoning_effort(&input.rest)?,
        })
    }
}

impl ArTranslate<AnthropicMessages> for AnthropicInbound {
    fn to_canonical(input: AnthropicMessages) -> Result<CanonicalChat, TranslateError> {
        require_model(&input.model)?;
        if input.messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        // Anthropic carries the system prompt outside the array, so canonical
        // needs a synthesised leading turn. A body whose system text is blank
        // gets no turn at all — an empty system turn is noise, not information.
        let mut messages = Vec::with_capacity(input.messages.len() + 1);
        if let Some(system) = input.system.as_ref() {
            let text = system.to_text();
            if !text.is_empty() {
                messages.push(Msg::new(Role::System, text));
            }
        }

        for msg in input.messages {
            let role = anthropic_role(&msg.role)?;
            let split = match &msg.content {
                AnthropicContent::Text(text) => AnthropicSplit {
                    tool_msgs: Vec::new(),
                    text: text.clone(),
                    media: Vec::new(),
                    tool_calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                AnthropicContent::Blocks(blocks) => anthropic_blocks(blocks)?,
            };
            // `tool_result` blocks become their own turns, emitted before the
            // parent so the correlation reads in order. A parent left with no
            // text *and* no media after that is dropped rather than sent as an
            // empty turn — unless it carries reasoning, which is content the
            // same-wire replay needs even when the turn said nothing visible.
            messages.extend(split.tool_msgs);
            if !split.text.is_empty()
                || !split.media.is_empty()
                || !split.tool_calls.is_empty()
                || !split.reasoning.is_empty()
            {
                messages.push(Msg {
                    role,
                    content: split.text,
                    media: split.media,
                    tool_calls: split.tool_calls,
                    tool_call_id: None,
                    reasoning: split.reasoning,
                });
            }
        }

        if messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        Ok(CanonicalChat {
            model: input.model,
            messages,
            temperature: input.temperature,
            max_tokens: input.max_tokens,
            stream: input.stream.unwrap_or(false),
            tools: crate::tools::anthropic_tools(&input.rest)?,
            tool_choice: crate::tools::anthropic_tool_choice(&input.rest)?,
            // Anthropic asks for thinking as a token budget, not an effort
            // level, so there is no effort to carry across. The build refuses
            // an inbound `thinking` block outright, so nothing is lost.
            reasoning_effort: None,
        })
    }
}

impl ArTranslate<ResponsesApi> for ResponsesInbound {
    fn to_canonical(input: ResponsesApi) -> Result<CanonicalChat, TranslateError> {
        require_model(&input.model)?;

        // `instructions` is the Responses spelling of a system prompt and
        // belongs at the front, matching the reference's message order.
        let mut messages = Vec::new();
        if let Some(instructions) = input.instructions.as_ref()
            && !instructions.is_empty()
        {
            messages.push(Msg::new(Role::System, instructions.clone()));
        }

        match input.input {
            // A bare string is a single user turn.
            ResponsesInput::Text(text) => {
                if !text.is_empty() {
                    messages.push(Msg::new(Role::User, text));
                }
            }
            ResponsesInput::Items(items) => {
                for item in items {
                    let msg = responses_item(item)?;
                    // A `reasoning` item normalises to an assistant message
                    // with empty text but a non-empty `reasoning` carrier, so
                    // the reasoning check keeps it; every other empty
                    // assistant turn is dropped here rather than pushed, so
                    // the canonical conversation carries no trace of prior
                    // thinking beyond its opaque carriers.
                    // A `function_call` item also normalises to an assistant
                    // turn with empty text, but it carries a tool call, so the
                    // same test keeps it.
                    if !(msg.role == Role::Assistant
                        && msg.content.is_empty()
                        && msg.tool_calls.is_empty()
                        && msg.reasoning.is_empty())
                    {
                        messages.push(msg);
                    }
                }
            }
        }

        if messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        Ok(CanonicalChat {
            model: input.model,
            messages,
            temperature: input.temperature,
            max_tokens: input.max_output_tokens,
            stream: input.stream.unwrap_or(false),
            tools: crate::tools::responses_tools(&input.rest)?,
            tool_choice: crate::tools::responses_tool_choice(&input.rest)?,
            reasoning_effort: crate::tools::responses_reasoning_effort(&input.rest)?,
        })
    }
}

impl ArTranslate<OllamaChat> for OllamaInbound {
    fn to_canonical(input: OllamaChat) -> Result<CanonicalChat, TranslateError> {
        require_model(&input.model)?;
        if input.messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        // Ollama's system prompt is a top-level string, but clients also send
        // `role:"system"` turns; both land as system turns and order is
        // preserved either way.
        let mut messages = Vec::with_capacity(input.messages.len() + 1);
        if let Some(system) = input.system.as_ref()
            && !system.is_empty()
        {
            messages.push(Msg::new(Role::System, system.clone()));
        }

        for msg in input.messages {
            let role = Role::from_wire(&msg.role).ok_or_else(|| TranslateError::UnknownRole {
                role: msg.role.clone(),
            })?;
            // Ollama carries vision as a sibling `images` array rather than a
            // content part, so it becomes a carried part directly.
            let media = match msg.images {
                Some(images) if !images.is_empty() => vec![MediaPart::new("images", json!(images))],
                _ => Vec::new(),
            };
            // The tool calls the model made, and the id of the call a tool
            // turn answers.
            //
            // Ollama's `tool_calls` arguments are a JSON **object**, where
            // OpenAI's are a JSON **string** — the canonical form is a value,
            // so both spellings read into it.
            let tool_calls = ollama_tool_calls(&msg.rest)?;
            let tool_call_id = msg
                .rest
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            messages.push(Msg {
                role,
                content: msg.content,
                media,
                tool_calls,
                tool_call_id,
                reasoning: Vec::new(),
            });
        }

        Ok(CanonicalChat {
            model: input.model,
            messages,
            temperature: input.options.as_ref().and_then(|o| o.temperature),
            max_tokens: input.options.as_ref().and_then(|o| o.num_predict),
            stream: input.stream.unwrap_or(false),
            tools: crate::tools::openai_tools(&input.rest)?,
            tool_choice: crate::tools::openai_tool_choice(&input.rest)?,
            reasoning_effort: crate::tools::openai_reasoning_effort(&input.rest)?,
        })
    }
}

/// Normalises one inbound OpenAI request.
///
/// Thin wrapper over [`ArTranslate::to_canonical`]; exists so call sites read
/// as `to_canonical(chat)` without a trait-qualified prefix. The other three
/// dialects get one named wrapper each rather than a generic function: a
/// single `to_canonical<In>` over four marker impls does not infer `In` from
/// the argument at a call site, and the wrappers are three lines each.
pub fn to_canonical(input: OpenAIChat) -> Result<CanonicalChat, TranslateError> {
    <OpenAiInbound as ArTranslate<OpenAIChat>>::to_canonical(input)
}

/// Normalises one inbound Anthropic Messages request.
pub fn anthropic_to_canonical(input: AnthropicMessages) -> Result<CanonicalChat, TranslateError> {
    <AnthropicInbound as ArTranslate<AnthropicMessages>>::to_canonical(input)
}

/// Normalises one inbound Responses request.
pub fn responses_to_canonical(input: ResponsesApi) -> Result<CanonicalChat, TranslateError> {
    <ResponsesInbound as ArTranslate<ResponsesApi>>::to_canonical(input)
}

/// Normalises one inbound Ollama chat request.
pub fn ollama_to_canonical(input: OllamaChat) -> Result<CanonicalChat, TranslateError> {
    <OllamaInbound as ArTranslate<OllamaChat>>::to_canonical(input)
}

impl ArTranslate<GeminiChat> for GeminiInbound {
    fn to_canonical(input: GeminiChat) -> Result<CanonicalChat, TranslateError> {
        require_model(&input.model)?;

        // `systemInstruction` is a content object outside the array, so canonical
        // needs the same synthesised leading turn Anthropic and Ollama get. A
        // prompt that is all whitespace gets no turn: an empty system turn is
        // noise, not information.
        let mut messages = Vec::with_capacity(input.contents.len() + 1);
        if let Some(system) = input.system_instruction.as_ref() {
            let text = gemini_text(&system.parts);
            if !text.is_empty() {
                messages.push(Msg::new(Role::System, text));
            }
        }

        for content in input.contents {
            messages.extend(gemini_content(content)?);
        }

        if messages.is_empty() {
            return Err(TranslateError::EmptyMessages);
        }

        let config = input.generation_config;
        Ok(CanonicalChat {
            model: input.model,
            messages,
            temperature: config.as_ref().and_then(|c| c.temperature),
            max_tokens: config.as_ref().and_then(|c| c.max_output_tokens),
            // `generateContent` streams, `generateContentStream` is a different
            // path — the model id the caller extracted already says which, so the
            // canonical flag mirrors the OpenAI one and the server decides. Kept
            // `false` because a body alone cannot distinguish them.
            stream: false,
            tools: crate::tools::gemini_tools(&input.rest)?,
            tool_choice: crate::tools::gemini_tool_choice(&input.rest)?,
            // Gemini asks for thinking as a token budget (`thinkingConfig`), not
            // an effort level, so there is no effort to carry across.
            reasoning_effort: None,
        })
    }
}

/// Normalises one inbound Gemini `generateContent` request.
///
/// `input.model` is the id the caller lifted off the URL path; the Gemini wire
/// carries it nowhere in the body. See [`crate::gemini`].
pub fn gemini_to_canonical(input: GeminiChat) -> Result<CanonicalChat, TranslateError> {
    <GeminiInbound as ArTranslate<GeminiChat>>::to_canonical(input)
}

/// Turns one Gemini turn into zero or more canonical turns.
///
/// Gemini has no `role: "tool"`, so tool turns come out of the *parts* rather
/// than the turn, and one turn can produce several: the reference's
/// `splitCoLocatedFunctionResponses` emits one tool message per `functionResponse`
/// and hoists it ahead of whatever else the turn carried, because a tool result
/// must be read before the text that answers it. That split is reproduced here.
///
/// An empty result means the turn carried nothing a canonical turn can hold.
fn gemini_content(content: GeminiContent) -> Result<Vec<Msg>, TranslateError> {
    let role = match content.role.as_deref() {
        Some("model") => Role::Assistant,
        // The reference maps anything that is not exactly `"user"` to assistant.
        // Matching that would turn a typo'd role into a fabricated assistant turn,
        // so only the two wire roles are accepted and the rest is an error.
        Some("user") | None => Role::User,
        Some(other) => {
            return Err(TranslateError::UnknownRole {
                role: other.to_owned(),
            });
        }
    };

    let Some(parts) = content.parts else {
        return Ok(Vec::new());
    };

    // Owned, not `&str`: `parts` is consumed by the loop, so a borrow of
    // `part.text` would not outlive the iteration.
    let mut text: Vec<String> = Vec::new();
    let mut media = Vec::new();
    let mut tool_msgs = Vec::new();
    let mut tool_calls = Vec::new();
    let mut reasoning: Vec<ReasoningBlock> = Vec::new();

    for part in parts {
        if let Some(call) = part.function_call.as_ref() {
            // The call is canonical, so every dialect can answer it. A call with no
            // name cannot be answered by name later, so it crosses as a carried part.
            match gemini_tool_call(call) {
                Some(mut canonical) => {
                    // The signature is a sibling of `functionCall` on the part,
                    // so it sits in `part.rest`; `call.rest` covers a client
                    // that nested it inside the call object instead.
                    canonical.thought_signature = gemini_part_signature(&part)
                        .map(str::to_owned)
                        .or(canonical.thought_signature);
                    tool_calls.push(canonical);
                }
                None => media.push(MediaPart::new("functionCall", json!(call))),
            }
            continue;
        }

        if let Some(response) = part.function_response.as_ref() {
            let mut turn = Msg::new(Role::Tool, gemini_function_response_text(response));
            turn.tool_call_id = response.id.clone().or_else(|| response.name.clone());
            tool_msgs.push(turn);
            continue;
        }

        if let Some(blob) = part.inline_data.as_ref() {
            // Carried verbatim as `inlineData`, Gemini's own spelling. The
            // reference rewrites this into an OpenAI `image_url` data URI; this
            // build does not, because `MediaPart` exists so a dialect's spelling
            // survives canonical rather than being re-encoded into a shape two of
            // the three dialects would then have to invent. See `MediaPart`.
            media.push(MediaPart::new("inlineData", json!(blob)));
            continue;
        }

        // A `thought: true` part is the model's own reasoning from a prior
        // turn. It is captured as an opaque carrier — the whole part,
        // `thoughtSignature` included — rather than folded into `content`
        // (which would leak private reasoning into the visible message) or
        // dropped (which is what this adapter used to do by rejecting it).
        // The Gemini renderer replays the payload verbatim; every other wire
        // strips it.
        if part.thought == Some(true) {
            reasoning.push(ReasoningBlock {
                source_wire: "gemini".to_owned(),
                source_provider: None,
                kind: ReasoningKind::Text,
                payload: serde_json::to_value(&part).unwrap_or(serde_json::Value::Null),
            });
            continue;
        }

        // A `thoughtSignature` on a non-thought, non-call part signs that
        // part for replay. The signature alone is carried — the part's own
        // text already joined `content` — and the Gemini renderer re-attaches
        // it to the turn's first unsigned part.
        if let Some(signature) = gemini_part_signature(&part) {
            reasoning.push(ReasoningBlock {
                source_wire: "gemini".to_owned(),
                source_provider: None,
                kind: ReasoningKind::Signature,
                payload: json!({ "thoughtSignature": signature }),
            });
        }

        if let Some(value) = part.text {
            text.push(value);
        }
    }

    // Tool results first, mirroring the reference, then the turn they shared.
    let mut out = tool_msgs;
    if !text.is_empty() || !media.is_empty() || !tool_calls.is_empty() || !reasoning.is_empty() {
        out.push(Msg {
            role,
            content: text.join("\n"),
            media,
            tool_calls,
            tool_call_id: None,
            reasoning,
        });
    }
    Ok(out)
}

/// The `thoughtSignature` a Gemini part carries, under either spelling the
/// wire has used. `rest` holds it because [`GeminiPart`] does not name the
/// field — the signature is opaque to every consumer but the Gemini renderer.
fn gemini_part_signature(part: &GeminiPart) -> Option<&str> {
    part.rest
        .get("thoughtSignature")
        .or_else(|| part.rest.get("thought_signature"))
        .and_then(serde_json::Value::as_str)
}

/// The canonical call a `functionCall` part makes, or `None` when it has no name.
///
/// Gemini numbers no calls, so the name is the correlation id unless the call
/// carries its own `id`. A `functionResponse` that names the call answers it, and
/// the outbound renderers pair by the same name.
pub(crate) fn gemini_tool_call(call: &crate::gemini::GeminiFunctionCall) -> Option<ToolCall> {
    let name = call.name.clone()?;
    let id = call
        .rest
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| name.clone(), str::to_owned);
    // Gemini 3 signs each `functionCall` part; the signature rides in `rest`
    // because [`crate::gemini::GeminiFunctionCall`] does not name it. It has
    // to travel with the call — see [`crate::ToolCall::thought_signature`].
    let thought_signature = call
        .rest
        .get("thoughtSignature")
        .or_else(|| call.rest.get("thought_signature"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Some(ToolCall {
        id,
        name,
        arguments: call.args.clone().unwrap_or_else(|| json!({})),
        namespace: None,
        thought_signature,
    })
}

/// Flattens a `functionResponse` payload to text.
///
/// The reference unwraps a `result` key when the response object has one and
/// stringifies the remainder otherwise. Canonical's [`Role::Tool`] turn carries
/// text only, so the JSON is stringified rather than parsed — a tool result that
/// reached the model as valid JSON text is what an OpenAI `tool` turn carries
/// anyway.
fn gemini_function_response_text(response: &crate::gemini::GeminiFunctionResponse) -> String {
    let payload = match response.response.as_ref() {
        Some(serde_json::Value::Object(fields)) if fields.contains_key("result") => fields
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        Some(other) => other.clone(),
        None => serde_json::json!({}),
    };
    payload.to_string()
}

/// Joins the text of a Gemini content object, skipping blank parts.
///
/// The reference concatenates with no separator (`map(p => p.text || "").join("")`).
/// A newline join is used here to match every other adapter in this crate, and
/// the two agree on every part that carries text — Gemini's `text` parts are
/// whole-paragraph units, not fragments of one string.
fn gemini_text(parts: &Option<Vec<GeminiPart>>) -> String {
    parts
        .iter()
        .flatten()
        .filter_map(|part| part.text.as_deref())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Renders a canonical response as OpenAI chat-completion JSON.
///
/// Returns `serde_json::Value` rather than a typed struct because the consumer
/// forwards it verbatim to the client: there is no second consumer to keep a
/// struct in sync with. `serde_json::Value` is the wire, not a shortcut.
pub fn to_openai(response: &CanonicalResponse) -> serde_json::Value {
    let mut message = json!({
        "role": response.message.role.as_wire(),
        "content": response.message.content,
    });
    if !response.message.tool_calls.is_empty() {
        message["tool_calls"] = response
            .message
            .tool_calls
            .iter()
            .map(crate::canonical::openai_tool_call)
            .collect();
    }
    json!({
        "id": response.id,
        "object": "chat.completion",
        "created": response.created,
        "model": response.model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": response.finish_reason.as_wire(),
        }],
        "usage": {
            "prompt_tokens": response.usage.prompt_tokens,
            "completion_tokens": response.usage.completion_tokens,
            "total_tokens": response.usage.total_tokens,
        },
    })
}

/// Renders a non-streamed Gemini `generateContent` reply as the OpenAI chat
/// completion it answers (docs/22, D6).
///
/// `None` when the body has no text candidate to render: a blocked prompt, or an
/// error object. Those relay unchanged. Thought parts are the model's reasoning
/// rather than its answer, so they stay out of the content — but they are not
/// lost: the reply's own `parts`, `usageMetadata` and `finishReason` ride the
/// completion under the origin carrier, which is what lets
/// [`crate::openai_reply_to_gemini`] hand a Gemini client back the reply it
/// actually sent. A function call is carried as a tool call, and an empty text
/// reply is still rendered, so the caller's empty-completion check can judge it.
pub fn gemini_response_to_openai(
    body: &serde_json::Value,
    model: &str,
) -> Option<serde_json::Value> {
    let candidate = body.pointer("/candidates/0")?;
    let parts = candidate.pointer("/content/parts")?.as_array()?;
    let calls: Vec<ToolCall> = parts
        .iter()
        .filter_map(|part| part.get("functionCall"))
        .filter_map(|call| {
            serde_json::from_value::<crate::gemini::GeminiFunctionCall>(call.clone()).ok()
        })
        .filter_map(|call| gemini_tool_call(&call))
        .collect();
    let content: String = parts
        .iter()
        .filter(|part| {
            !part
                .get("thought")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
        .collect();
    let finish_reason = match candidate
        .get("finishReason")
        .and_then(serde_json::Value::as_str)
    {
        _ if !calls.is_empty() => FinishReason::ToolCalls,
        Some("MAX_TOKENS") => FinishReason::Length,
        Some(
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "LANGUAGE",
        ) => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    };
    let count = |key: &str| {
        body.pointer(&format!("/usageMetadata/{key}"))
            .and_then(serde_json::Value::as_u64)
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let mut message = Msg::new(Role::Assistant, content);
    message.tool_calls = calls;
    let response = CanonicalResponse {
        id: body
            .get("responseId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        model: body
            .get("modelVersion")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(model)
            .to_owned(),
        created: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs()),
        message,
        finish_reason,
        usage: Usage {
            prompt_tokens: count("promptTokenCount"),
            completion_tokens: count("candidatesTokenCount"),
            total_tokens: count("totalTokenCount"),
        },
    };
    let mut value = to_openai(&response);
    attach_gemini_origin(&mut value, body, candidate, parts);
    Some(value)
}

/// Stores the Gemini reply's own `parts`, `usageMetadata` and `finishReason`
/// on the OpenAI completion under [`crate::gemini_response::GEMINI_ORIGIN_KEY`],
/// so [`crate::openai_reply_to_gemini`] can hand a Gemini client back exactly
/// what the upstream said.
///
/// The OpenAI normalisation drops what it cannot spell: `thought: true`
/// reasoning parts, the `thoughtSignature` siblings on text and
/// `functionCall` parts, and the usage fields (`cachedContentTokenCount`,
/// `thoughtsTokenCount`) the three-count usage map has no room for. The
/// carrier is the whole-reply equivalent of what `gemini_to_canonical`
/// already does for requests: keep the dialect's own bytes beside the
/// canonical rendering rather than re-deriving them lossily on the way back.
/// `ar-server` strips the key before the body reaches any non-Gemini client.
fn attach_gemini_origin(
    value: &mut serde_json::Value,
    body: &serde_json::Value,
    candidate: &serde_json::Value,
    parts: &[serde_json::Value],
) {
    value[crate::gemini_response::GEMINI_ORIGIN_KEY] = serde_json::json!({
        "parts": parts,
        "usageMetadata": body.get("usageMetadata").cloned().unwrap_or(serde_json::Value::Null),
        "finishReason": candidate.get("finishReason").cloned().unwrap_or(serde_json::Value::Null),
    });
}

/// Rejects a blank model, shared by all three new adapters.
fn require_model(model: &str) -> Result<(), TranslateError> {
    if model.trim().is_empty() {
        return Err(TranslateError::EmptyModel);
    }
    Ok(())
}

/// Normalises one message, splitting text from carried media parts.
///
/// Text parts join on a newline, matching `ar-llm`'s `extractTextContent`.
/// Everything else becomes a [`MediaPart`] so the media adapter can forward it
/// byte-for-byte; a part naming no modality is rejected rather than dropped.
fn msg_to_canonical(msg: crate::openai::OpenAIMessage) -> Result<Msg, TranslateError> {
    let role = Role::from_wire(&msg.role).ok_or_else(|| TranslateError::UnknownRole {
        role: msg.role.clone(),
    })?;

    let (content, media) = match msg.content {
        None => (String::new(), Vec::new()),
        Some(OpenAIContent::Text(text)) => (text, Vec::new()),
        Some(OpenAIContent::Parts(parts)) => {
            let mut text = Vec::new();
            let mut media = Vec::new();
            for part in parts {
                if part.kind == "text" {
                    text.push(part.text.unwrap_or_default());
                    continue;
                }
                require_routable(&part.kind)?;
                media.push(MediaPart::new(part.kind, part.rest));
            }
            (text.join("\n"), media)
        }
    };

    // Prior-turn reasoning rides the message as opaque carriers: the OpenAI
    // dialect's two spellings are `reasoning_content` (free text, DeepSeek /
    // Z.ai / Moonshot style) and `reasoning_details` (structured entries,
    // OpenRouter style). Both live in `rest` because the message struct does
    // not name them; capturing them here is what lets a same-wire replay put
    // them back and a cross-wire render strip them.
    let reasoning = openai_reasoning(&msg.rest);

    Ok(Msg {
        role,
        content,
        media,
        tool_calls: crate::tools::openai_tool_calls(&msg.rest)?,
        tool_call_id: msg.tool_call_id,
        reasoning,
    })
}

/// The reasoning carriers an OpenAI-dialect message carries in its `rest`.
///
/// `reasoning_content` maps to [`ReasoningKind::Text`] and `reasoning_details`
/// to [`ReasoningKind::Details`], each payload verbatim — the value is stored
/// untouched so the OpenAI renderer can put the same bytes back. A message
/// carrying neither yields an empty vec, which is every ordinary turn.
fn openai_reasoning(rest: &serde_json::Value) -> Vec<ReasoningBlock> {
    let mut reasoning = Vec::new();
    if let Some(payload) = rest.get("reasoning_content") {
        reasoning.push(ReasoningBlock {
            source_wire: "openai".to_owned(),
            source_provider: None,
            kind: ReasoningKind::Text,
            payload: payload.clone(),
        });
    }
    if let Some(payload) = rest.get("reasoning_details") {
        reasoning.push(ReasoningBlock {
            source_wire: "openai".to_owned(),
            source_provider: None,
            kind: ReasoningKind::Details,
            payload: payload.clone(),
        });
    }
    reasoning
}

/// Rejects a part that names no modality this build can route.
fn require_routable(kind: &str) -> Result<(), TranslateError> {
    if Modality::of_part(kind).is_some() {
        Ok(())
    } else {
        Err(TranslateError::UnsupportedPart {
            kind: kind.to_owned(),
        })
    }
}

/// Maps an Anthropic wire role onto canonical. `system` is accepted in-array as
/// well as in the `system` field: Claude Code posts its SessionStart hook output
/// as a `role:"system"` message, and the live API takes it, so refusing it would
/// refuse the whole request.
fn anthropic_role(raw: &str) -> Result<Role, TranslateError> {
    match raw {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "system" => Ok(Role::System),
        other => Err(TranslateError::UnknownRole {
            role: other.to_owned(),
        }),
    }
}

/// Splits one Anthropic turn's blocks into (tool turns, text, media).
///
/// `text` accumulates into the parent turn; `tool_use` becomes a canonical call on
/// that turn; `tool_result` becomes its own tool turn, correlated by id; `image`
/// crosses as a carried part. A block that names no modality — `thinking`,
/// `tool_addition`, `server_tool_use` and the rest of Anthropic's
/// client-side vocabulary — is dropped: see the `other` arm below.
fn anthropic_blocks(blocks: &[AnthropicBlock]) -> Result<AnthropicSplit, TranslateError> {
    let mut tool_msgs = Vec::new();
    let mut text_parts: Vec<&str> = Vec::new();
    let mut media = Vec::new();
    let mut tool_calls = Vec::new();
    let mut reasoning: Vec<ReasoningBlock> = Vec::new();

    for block in blocks {
        match block.kind.as_str() {
            "text" => text_parts.push(block.text.as_deref().unwrap_or_default()),
            // `thinking` and `redacted_thinking` are the model's own prior
            // reasoning, replayed by the client on later turns. They are
            // captured as opaque carriers — the whole block, signature
            // included — rather than dropped: the Anthropic renderer puts the
            // payload back verbatim, and every other wire strips it. This is
            // also the privacy-correct answer the old drop comment described:
            // the reasoning stays bound to its source wire and never leaks
            // into a visible `content` field on any dialect.
            "thinking" => reasoning.push(ReasoningBlock {
                source_wire: "anthropic".to_owned(),
                source_provider: None,
                kind: ReasoningKind::Text,
                payload: serde_json::to_value(block).unwrap_or(serde_json::Value::Null),
            }),
            "redacted_thinking" => reasoning.push(ReasoningBlock {
                source_wire: "anthropic".to_owned(),
                source_provider: None,
                kind: ReasoningKind::Redacted,
                payload: serde_json::to_value(block).unwrap_or(serde_json::Value::Null),
            }),
            "tool_result" => {
                let mut turn = Msg::new(
                    Role::Tool,
                    block
                        .content
                        .as_ref()
                        .map(tool_result_text)
                        .transpose()?
                        .unwrap_or_default(),
                );
                turn.tool_call_id = block.tool_use_id.clone();
                tool_msgs.push(turn);
            }
            "tool_use" => match anthropic_tool_call(block) {
                Some(call) => tool_calls.push(call),
                // A block with no id or name cannot be answered later, so it
                // crosses as a carried part rather than a call no result can find.
                None => media.push(MediaPart::new("tool_use", json!(block))),
            },
            other => {
                // A block that names no modality is **dropped** — not carried,
                // not rejected.
                //
                // Dropped, because carrying it does not work: a carried part is
                // re-spelled verbatim for the upstream wire
                // ([`MediaPart::to_wire`]), and an OpenAI-shaped upstream
                // answers an Anthropic-only part with its own 400. The failure
                // would move downstream, fail over the whole target chain, and
                // leave the client waiting.
                //
                // Not rejected, because the client, not the proxy, decides what
                // to send. Anthropic's vocabulary grows faster than any routing
                // table — `thinking`, `tool_addition`, `server_tool_use`,
                // `container_upload`, `web_search_tool_result` — and a client
                // that replays its history verbatim sends them on every later
                // request. Rejecting one 400'd the whole conversation over
                // bookkeeping the upstream never has to see, and the client had
                // no way to opt out: `CLAUDE_CODE_DISABLE_THINKING` suppresses
                // the request *field*, not the blocks already in the history.
                //
                // Dropping `thinking` in particular is also the privacy-correct
                // answer: it is a prior turn's private reasoning, and this
                // proxy never renders reasoning back to a client (see the
                // `reframe` module's note on `reasoning_content`), so there is
                // none of ours to preserve.
                if Modality::of_part(other).is_none() {
                    continue;
                }
                media.push(MediaPart::new(other, json!(block)));
            }
        }
    }

    Ok(AnthropicSplit {
        tool_msgs,
        text: text_parts.join("\n"),
        media,
        tool_calls,
        reasoning,
    })
}

/// The canonical call a `tool_use` block makes, or `None` when the block lacks the
/// `id` and `name` a later `tool_result` correlates by.
fn anthropic_tool_call(block: &AnthropicBlock) -> Option<ToolCall> {
    let id = block.rest.get("id")?.as_str()?;
    let name = block.rest.get("name")?.as_str()?;
    let arguments = block
        .rest
        .get("input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Some(ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
        namespace: None,
        thought_signature: None,
    })
}

/// One Anthropic turn split into its canonical projections.
struct AnthropicSplit {
    /// Turns lifted out of the parent by `tool_result` blocks.
    tool_msgs: Vec<Msg>,
    /// Joined text blocks.
    text: String,
    /// Carried non-text blocks, in order.
    media: Vec<MediaPart>,
    /// The calls the parent turn makes, in order.
    tool_calls: Vec<ToolCall>,
    /// The thinking / redacted-thinking carriers the parent turn replays.
    reasoning: Vec<ReasoningBlock>,
}

/// Flattens a `tool_result` payload to text, mirroring the reference: a string
/// verbatim, a block array walked for its text parts, anything else stringified.
fn tool_result_text(content: &AnthropicBlockContent) -> Result<String, TranslateError> {
    match content {
        AnthropicBlockContent::Text(text) => Ok(text.clone()),
        AnthropicBlockContent::Blocks(blocks) => Ok(anthropic_blocks(blocks)?.text),
        AnthropicBlockContent::Other(value) => Ok(value.to_string()),
    }
}

/// The `tool_calls` array on an Ollama message.
///
/// Ollama's shape is OpenAI's with the arguments as a JSON **object** rather
/// than a string: `{"id":…,"function":{"name":…,"arguments":{…}}}`. Both
/// spellings are read, because the canonical form is a JSON value and either
/// wire can carry it.
fn ollama_tool_calls(rest: &serde_json::Value) -> Result<Vec<ToolCall>, TranslateError> {
    let Some(calls) = rest.get("tool_calls").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let calls = calls
        .as_array()
        .ok_or_else(|| TranslateError::InvalidTool {
            reason: "`tool_calls` must be an array".to_owned(),
        })?;
    calls
        .iter()
        .map(|call| {
            let id = call.get("id").and_then(|v| v.as_str()).ok_or_else(|| {
                TranslateError::InvalidTool {
                    reason: "a tool call has no `id`".to_owned(),
                }
            })?;
            let function = call
                .get("function")
                .ok_or_else(|| TranslateError::InvalidTool {
                    reason: "a tool call has no `function`".to_owned(),
                })?;
            let name = function
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TranslateError::InvalidTool {
                    reason: "a tool call has no function `name`".to_owned(),
                })?;
            let arguments = match function.get("arguments") {
                Some(serde_json::Value::String(raw)) => serde_json::from_str(raw)
                    .unwrap_or_else(|_| serde_json::Value::String(raw.clone())),
                Some(value) => value.clone(),
                None => json!({}),
            };
            Ok(ToolCall {
                id: id.to_owned(),
                name: name.to_owned(),
                arguments,
                namespace: None,
                thought_signature: None,
            })
        })
        .collect()
}

/// Normalises one Responses input item into a canonical turn.
fn responses_item(item: ResponsesItem) -> Result<Msg, TranslateError> {
    // A `reasoning` item is a prior turn's thinking, carried back as history.
    // Codex keeps it in its transcript and re-sends it on the next turn (it
    // only clears the *encrypted* blob for non-OpenAI providers, and a summary
    // item carries none). It is captured as an opaque carrier — the whole item,
    // verbatim — rather than dropped: the Responses renderer replays it as a
    // `reasoning` input item, and every other wire strips it. The turn it
    // belonged to is empty, which is why it survives the caller's empty-turn
    // filter only through its `reasoning` vec.
    if item.kind.as_deref() == Some("reasoning") {
        let mut turn = Msg::new(Role::Assistant, String::new());
        turn.reasoning.push(ReasoningBlock {
            source_wire: "responses".to_owned(),
            source_provider: None,
            kind: ReasoningKind::Details,
            payload: serde_json::to_value(&item).unwrap_or(serde_json::Value::Null),
        });
        return Ok(turn);
    }
    // A `function_call` item is a tool call the model made in a PRIOR turn,
    // carried back as conversation history. It is not a message, and it is
    // not refused: a client that replays a tool-calling conversation sends
    // these, and a 400 for the whole request would make the Responses API
    // unusable for every agent that uses tools.
    if item.kind.as_deref() == Some("function_call") {
        return responses_function_call(item);
    }
    // A `function_call_output` item is the RESULT that answers a
    // `function_call`, so it is a **tool** turn, correlated by the same
    // `call_id` the call carried.
    if item.kind.as_deref() == Some("function_call_output") {
        return responses_function_call_output(item);
    }
    if !item.is_message() {
        return Err(TranslateError::UnsupportedPart {
            kind: item.kind_name().to_owned(),
        });
    }

    // `agent_message` is the reference's spelling for an assistant turn.
    let role = match item.role.as_deref() {
        Some("agent_message") => Role::Assistant,
        Some(raw) => Role::from_wire(raw).ok_or_else(|| TranslateError::UnknownRole {
            role: raw.to_owned(),
        })?,
        None => {
            return Err(TranslateError::UnknownRole {
                role: String::new(),
            });
        }
    };

    let mut reasoning: Vec<ReasoningBlock> = Vec::new();
    let (content, media) = match item.content {
        None => (String::new(), Vec::new()),
        Some(ResponsesItemContent::Text(text)) => (text, Vec::new()),
        Some(ResponsesItemContent::Parts(parts)) => {
            let mut text = Vec::new();
            let mut media = Vec::new();
            for part in parts {
                match part.kind.as_str() {
                    // `output_text` is the assistant's own prior output;
                    // `refusal` carries its text in `refusal` rather than `text`.
                    "input_text" | "output_text" => text.push(part.text.unwrap_or_default()),
                    "refusal" => text.push(part.refusal.unwrap_or_default()),
                    // A part that names no modality is client-side bookkeeping,
                    // not content the upstream has to see — with one exception:
                    // `reasoning` is the spelling Codex re-sends inside an
                    // assistant message's content array on every later turn,
                    // and rejecting it 400s the whole request (same outage
                    // shape as the Anthropic `thinking` block). It is captured
                    // as an opaque carrier instead: the Responses renderer
                    // replays it, every other wire strips it. Dropped, not
                    // carried as media: a carried part is re-spelled verbatim
                    // for the upstream wire, and an OpenAI-shaped upstream
                    // answers a Responses-only part with its own 400.
                    other => {
                        if other == "reasoning" {
                            // `Text` is the placement hint, not a shape claim:
                            // this part lived *inside* the message's content
                            // array, so the Responses renderer puts the payload
                            // back there rather than emitting a top-level
                            // `reasoning` item (that is what `Details` means).
                            reasoning.push(ReasoningBlock {
                                source_wire: "responses".to_owned(),
                                source_provider: None,
                                kind: ReasoningKind::Text,
                                payload: serde_json::to_value(&part)
                                    .unwrap_or(serde_json::Value::Null),
                            });
                            continue;
                        }
                        if Modality::of_part(other).is_none() {
                            continue;
                        }
                        media.push(MediaPart::new(other, part.rest));
                    }
                }
            }
            (text.join("\n"), media)
        }
    };

    Ok(Msg {
        role,
        content,
        media,
        tool_calls: Vec::new(),
        tool_call_id: None,
        reasoning,
    })
}

/// Normalises a Responses `function_call` item into a canonical turn.
///
/// The item is a call the model made, so it becomes an **assistant** turn
/// carrying a [`ToolCall`] — the same canonical shape an Anthropic `tool_use`
/// block or a Gemini `functionCall` produces. That is what makes the call
/// renderable back out on any wire that takes one, and what lets the
/// `function_call_output` that answers it be correlated.
///
/// The correlation id is `call_id`, and it is the id the **output** item
/// repeats — the Responses API names it `call_id` on the call and
/// `call_id` on the output, where the OpenAI chat dialect uses `tool_call_id`
/// on both. The canonical field is `tool_call_id`, and the id is what pairs
/// them.
///
/// The arguments arrive as a JSON **string** (`"{\"a\":1}"`), while the
/// canonical field is a JSON **value** — Anthropic and Gemini take an object.
/// A string that does not parse is carried as the raw text, because dropping
/// the arguments would make the call answerable with no arguments at all,
/// which is a different conversation.
fn responses_function_call(item: ResponsesItem) -> Result<Msg, TranslateError> {
    let name = item
        .rest
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let call_id = item
        .rest
        .get("call_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let arguments = match item.rest.get("arguments") {
        // A string is the wire's spelling: parse it into the value the
        // canonical form carries.
        Some(serde_json::Value::String(raw)) => {
            serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.clone()))
        }
        Some(value) => value.clone(),
        None => serde_json::json!({}),
    };

    let mut turn = Msg::new(Role::Assistant, "");
    turn.tool_calls = vec![ToolCall {
        id: call_id,
        name,
        arguments,
        namespace: item
            .rest
            .get("namespace")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        thought_signature: None,
    }];
    Ok(turn)
}

/// Normalises a Responses `function_call_output` item into a canonical turn.
///
/// The result of a tool call, so it is a **tool** turn whose
/// `tool_call_id` is the `call_id` the call carried. The output is the tool's
/// text, flattened to a string: the canonical form carries a tool result as
/// text, and the Responses output is a string already.
fn responses_function_call_output(item: ResponsesItem) -> Result<Msg, TranslateError> {
    let call_id = item
        .rest
        .get("call_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let output = match item.rest.get("output") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
        None => String::new(),
    };
    let mut turn = Msg::new(Role::Tool, output);
    turn.tool_call_id = Some(call_id);
    Ok(turn)
}

/// The modality a canonical request needs, decided by its parts.
///
/// The first media part wins, and the order is the client's — a prompt that
/// leads with text and trails an image is a vision request either way, so there
/// is nothing to arbitrate between them.
#[must_use]
pub fn chat_modality(chat: &CanonicalChat) -> Modality {
    chat.messages
        .iter()
        .flat_map(|msg| &msg.media)
        .find_map(Modality::of_media)
        .unwrap_or(Modality::Text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An OpenAI chat body, parsed.
    fn openai(raw: &str) -> OpenAIChat {
        serde_json::from_str(raw).expect("fixture is valid OpenAI chat")
    }

    /// A rendered body, parsed.
    fn parsed(raw: Vec<u8>) -> serde_json::Value {
        serde_json::from_slice(&raw).expect("renderer emits JSON")
    }

    #[test]
    fn reads_a_responses_function_call_as_a_canonical_call() {
        // The request side of a tool-calling conversation. A client that
        // replays one sends a `function_call` item, and a 400 for the whole
        // request would make the Responses API unusable for every agent that
        // uses tools.
        let raw = r#"{"model":"m","input":[
            {"role":"user","content":"add 2 and 3"},
            {"type":"function_call","call_id":"c1","name":"add","arguments":"{\"a\":2}"},
            {"type":"function_call_output","call_id":"c1","output":"5"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("fixture is translatable");

        // The call is an assistant turn carrying a canonical call, and the
        // output is a tool turn correlated by the SAME id.
        assert_eq!(canonical.messages.len(), 3, "{:?}", canonical.messages);
        let call_turn = &canonical.messages[1];
        assert_eq!(call_turn.role, Role::Assistant);
        assert_eq!(call_turn.tool_calls.len(), 1);
        assert_eq!(call_turn.tool_calls[0].id, "c1");
        assert_eq!(call_turn.tool_calls[0].name, "add");
        // The arguments arrive as a JSON string and cross as a value.
        assert_eq!(call_turn.tool_calls[0].arguments, json!({"a": 2}));

        let out_turn = &canonical.messages[2];
        assert_eq!(out_turn.role, Role::Tool);
        assert_eq!(out_turn.tool_call_id.as_deref(), Some("c1"));
        assert_eq!(out_turn.content, "5");
    }

    #[test]
    fn a_responses_reasoning_item_in_history_is_carried_not_refused() {
        // Codex keeps a `reasoning` item in its transcript and re-sends it on
        // the next turn (it clears only the encrypted blob for non-OpenAI
        // providers, and a summary item carries none). Refusing it 400'd the
        // whole conversation over bookkeeping; Contract B captures it as an
        // opaque carrier so the Responses wire can replay it and every other
        // wire strips it — never folded into the visible message.
        let raw = r#"{"model":"m","input":[
            {"role":"user","content":"hi"},
            {"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"prior thinking"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]},
            {"role":"user","content":"bye"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical =
            responses_to_canonical(req).expect("a reasoning item must not 400 the request");

        // The reasoning item survives as its own carrier-bearing turn between
        // the user turn and the assistant answer it produced.
        assert_eq!(canonical.messages.len(), 4, "{:?}", canonical.messages);
        let carrier_turn = &canonical.messages[1];
        assert_eq!(carrier_turn.role, Role::Assistant);
        assert!(carrier_turn.content.is_empty());
        assert_eq!(carrier_turn.reasoning.len(), 1);
        assert_eq!(carrier_turn.reasoning[0].source_wire, "responses");
        assert_eq!(carrier_turn.reasoning[0].kind, ReasoningKind::Details);
        assert_eq!(
            carrier_turn.reasoning[0].payload["id"],
            json!("rs_1"),
            "{:?}",
            carrier_turn.reasoning[0].payload
        );
        assert_eq!(canonical.messages[2].role, Role::Assistant);
        assert_eq!(canonical.messages[2].content, "hello");
        assert_eq!(canonical.messages[3].role, Role::User);
    }

    #[test]
    fn a_responses_reasoning_part_inside_a_message_is_carried_not_refused() {
        // The part form of the same bookkeeping: Codex also re-sends a
        // `reasoning` part inside an assistant message's content array. It
        // names no routable modality, so the old `require_routable` arm 400'd
        // the whole request with `unsupported content part type "reasoning":
        // not a routed modality`. Carried as a `Text`-kind block now — the
        // placement hint that puts it back inside `content` on the Responses
        // wire — and still never carried as media, because a carried part is
        // re-spelled verbatim for an OpenAI-shaped upstream, which answers it
        // with its own 400.
        let raw = r#"{"model":"m","input":[
            {"type":"message","role":"assistant","content":[
                {"type":"reasoning","text":"prior thought"},
                {"type":"output_text","text":"hello"}]},
            {"role":"user","content":"bye"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical =
            responses_to_canonical(req).expect("a reasoning part must not 400 the request");

        // The assistant turn survives with its text, no carried media, and the
        // reasoning part riding as a carrier.
        assert_eq!(canonical.messages.len(), 2, "{:?}", canonical.messages);
        assert_eq!(canonical.messages[0].role, Role::Assistant);
        assert_eq!(canonical.messages[0].content, "hello");
        assert!(
            canonical.messages[0].media.is_empty(),
            "{:?}",
            canonical.messages[0].media
        );
        assert_eq!(canonical.messages[0].reasoning.len(), 1);
        assert_eq!(canonical.messages[0].reasoning[0].kind, ReasoningKind::Text);
        assert_eq!(
            canonical.messages[0].reasoning[0].payload["text"],
            json!("prior thought")
        );
    }

    #[test]
    fn a_responses_function_call_should_leave_for_an_anthropic_upstream() {
        // The cross-dialect case, and the reason the inbound half matters: a
        // call read from a Responses client must leave for an Anthropic
        // upstream under the id its output names, or the upstream cannot pair
        // the result with the call it answers.
        let raw = r#"{"model":"m","input":[
            {"type":"function_call","call_id":"c1","name":"add","arguments":"{\"a\":2}"},
            {"type":"function_call_output","call_id":"c1","output":"5"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");
        let canonical = responses_to_canonical(req).expect("fixture is translatable");

        let body = crate::outbound::render_claude_body(&canonical);
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("the rendered body is JSON");
        let tool_use = &body["messages"][0]["content"][0];
        assert_eq!(tool_use["type"], "tool_use");
        assert_eq!(tool_use["id"], "c1");
        assert_eq!(tool_use["name"], "add");
        assert_eq!(tool_use["input"], json!({"a": 2}));
    }

    #[test]
    fn a_responses_function_call_should_survive_a_round_trip() {
        // Out and back: the canonical form renders to a Responses body and
        // reads back to the same call.
        let raw = r#"{"model":"m","input":[
            {"type":"function_call","call_id":"c1","name":"add","arguments":"{\"a\":2}"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");
        let canonical = responses_to_canonical(req).expect("fixture is translatable");

        let body = crate::outbound::render_openai_responses_body(&canonical);
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("the rendered body is JSON");
        assert_eq!(body["input"][0]["type"], "function_call");
        assert_eq!(body["input"][0]["call_id"], "c1");
        assert_eq!(body["input"][0]["name"], "add");
    }

    #[test]
    fn ollama_tool_calls_should_read_when_the_arguments_are_an_object() {
        // Ollama's `tool_calls` carry the arguments as a JSON **object**,
        // where OpenAI's are a JSON string. The canonical form is a value, so
        // both spellings read into it.
        let raw = r#"{"model":"m","messages":[
            {"role":"assistant","content":"",
             "tool_calls":[{"id":"c1","function":{"name":"add","arguments":{"a":2}}}]},
            {"role":"tool","content":"5","tool_call_id":"c1"}]}"#;
        let chat: crate::ollama::OllamaChat =
            serde_json::from_str(raw).expect("fixture is valid Ollama chat");
        let canonical = ollama_to_canonical(chat).expect("fixture is translatable");

        assert_eq!(canonical.messages[0].tool_calls.len(), 1);
        assert_eq!(canonical.messages[0].tool_calls[0].id, "c1");
        assert_eq!(canonical.messages[0].tool_calls[0].name, "add");
        assert_eq!(
            canonical.messages[0].tool_calls[0].arguments,
            json!({"a": 2})
        );
        // The tool turn is correlated by the same id.
        assert_eq!(canonical.messages[1].role, Role::Tool);
        assert_eq!(canonical.messages[1].tool_call_id.as_deref(), Some("c1"));
    }

    #[test]
    fn clova_should_carry_the_tool_declarations() {
        // CLOVA's function-calling mode is selected by the presence of
        // `tools`, and the declaration shape is OpenAI's.
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"get_weather",
                "description":"Current weather","parameters":{"type":"object"}}}]}"#;
        let chat = to_canonical(openai(raw)).expect("valid request");
        let body = parsed(crate::outbound::render_clova_body(&chat));
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "get_weather");
        assert_eq!(
            body["tools"][0]["function"]["description"],
            "Current weather"
        );
    }

    #[test]
    fn cursor_should_carry_the_tool_declarations_and_name_the_tool_in_a_result() {
        // Cursor's dialect IS the OpenAI one, so the declarations cross
        // unchanged; and the result block names the tool and the call it
        // answers, which is what lets the upstream pair them.
        let raw = r#"{"model":"m","messages":[
            {"role":"user","content":"weather in Oslo?"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"c1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Oslo\"}"}}]},
            {"role":"tool","tool_call_id":"c1","content":"4C"}],
            "tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}]}"#;
        let chat = to_canonical(openai(raw)).expect("valid request");
        let body = parsed(crate::outbound::render_cursor_body(&chat));

        assert_eq!(body["tools"][0]["function"]["name"], "get_weather");
        let result = body["messages"][2]["content"].as_str().unwrap_or_default();
        assert!(
            result.contains("<tool_name>get_weather</tool_name>"),
            "{result}"
        );
        assert!(
            result.contains("<tool_call_id>c1</tool_call_id>"),
            "{result}"
        );
        assert!(result.contains("4C"), "{result}");
    }

    #[test]
    fn kiro_should_carry_the_tool_declarations_as_tool_specifications() {
        // Kiro's spelling is `toolSpecification` with the schema under
        // `inputSchema.json`, and the whole array goes under the current
        // message's `userInputMessageContext.tools`.
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"get_weather",
                "description":"Current weather","parameters":{"type":"object"}}}]}"#;
        let chat = to_canonical(openai(raw)).expect("valid request");
        let body = parsed(crate::outbound::render_kiro_body(&chat));
        let spec = &body["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
            ["tools"][0]["toolSpecification"];
        assert_eq!(spec["name"], "get_weather");
        assert_eq!(spec["description"], "Current weather");
        assert_eq!(spec["inputSchema"]["json"], json!({"type": "object"}));
    }

    #[test]
    fn kiro_should_default_a_missing_tool_description() {
        // Kiro rejects an empty description, and the reference spells it
        // `Tool: <name>`.
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"f","parameters":{}}}]}"#;
        let chat = to_canonical(openai(raw)).expect("valid request");
        let body = parsed(crate::outbound::render_kiro_body(&chat));
        let spec = &body["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
            ["tools"][0]["toolSpecification"];
        assert_eq!(spec["description"], "Tool: f");
    }

    #[test]
    fn converts_openai_chat_when_valid() {
        let raw = r#"{"model":"gpt-5.4","messages":[{"role":"user","content":"hi"}],
                      "temperature":0.5,"max_tokens":64,"stream":true}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        let canonical = to_canonical(chat).expect("fixture is translatable");

        assert_eq!(canonical.model, "gpt-5.4");
        assert_eq!(canonical.messages, vec![Msg::new(Role::User, "hi")]);
        assert_eq!(canonical.temperature, Some(0.5));
        assert_eq!(canonical.max_tokens, Some(64));
        assert!(canonical.stream);
    }

    #[test]
    fn converts_anthropic_when_valid() {
        let raw = r#"{"model":"claude-sonnet-4-5","max_tokens":1024,
            "system":[{"type":"text","text":"be terse"},{"type":"text","text":"and kind"}],
            "messages":[
                {"role":"user","content":"add 2 and 3"},
                {"role":"assistant","content":[
                    {"type":"text","text":"calling"},
                    {"type":"tool_result","tool_use_id":"tu_1","content":"5"}]},
                {"role":"user","content":"thanks"}],
            "temperature":0.2,"stream":true}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("fixture is translatable");

        assert_eq!(
            canonical.messages,
            vec![
                Msg::new(Role::System, "be terse\nand kind"),
                Msg::new(Role::User, "add 2 and 3"),
                Msg {
                    tool_call_id: Some("tu_1".to_owned()),
                    ..Msg::new(Role::Tool, "5")
                },
                Msg::new(Role::Assistant, "calling"),
                Msg::new(Role::User, "thanks"),
            ]
        );
    }

    #[test]
    fn accepts_an_in_array_system_message_from_anthropic() {
        // Claude Code 2.1.301 posts its SessionStart hook output as a trailing
        // `role:"system"` message inside `messages`, and the live API accepts
        // it, so the parse folds it as a canonical system turn at its position
        // rather than refusing the whole request with `UnknownRole`.
        let raw = r#"{"model":"claude-sonnet-4-5","max_tokens":64,
            "system":"be terse",
            "messages":[
                {"role":"user","content":"hi"},
                {"role":"system","content":"SessionStart:startup hook success"}],
            "stream":true}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("in-array system is accepted");

        assert_eq!(
            canonical.messages,
            vec![
                Msg::new(Role::System, "be terse"),
                Msg::new(Role::User, "hi"),
                Msg::new(Role::System, "SessionStart:startup hook success"),
            ]
        );
    }

    #[test]
    fn converts_responses_when_valid() {
        let raw = r#"{"model":"gpt-5.4","instructions":"be terse",
            "input":[
                {"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]},
                {"type":"message","role":"agent_message","content":"hello"}],
            "max_output_tokens":256,"temperature":0.1,"stream":true}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("fixture is translatable");

        assert_eq!(
            canonical.messages,
            vec![
                Msg::new(Role::System, "be terse"),
                Msg::new(Role::User, "hi"),
                Msg::new(Role::Assistant, "hello"),
            ]
        );
    }

    #[test]
    fn preserves_a_developer_turn_from_openai_chat() {
        let raw = r#"{"model":"m","messages":[{"role":"developer","content":"always use Rust"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        let canonical = to_canonical(chat).expect("developer is an OpenAI role");

        assert_eq!(
            canonical.messages,
            vec![Msg::new(Role::Developer, "always use Rust")]
        );
    }

    #[test]
    fn preserves_a_developer_turn_from_responses() {
        let raw = r#"{"model":"m","input":[{"type":"message","role":"developer","content":"always use Rust"}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("developer is a Responses role");

        assert_eq!(
            canonical.messages,
            vec![Msg::new(Role::Developer, "always use Rust")]
        );
    }

    #[test]
    fn converts_ollama_when_valid() {
        let raw = r#"{"model":"llama3.2","system":"be terse",
            "messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"}],
            "options":{"temperature":0.4,"num_predict":128},"stream":true}"#;
        let req: OllamaChat = serde_json::from_str(raw).expect("fixture is valid Ollama chat");

        let canonical = ollama_to_canonical(req).expect("fixture is translatable");

        assert_eq!(canonical.max_tokens, Some(128));
    }

    #[test]
    fn defaults_stream_when_absent() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert!(!to_canonical(chat).expect("fixture is translatable").stream);
    }

    #[test]
    fn maps_max_completion_tokens_when_legacy_absent() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],
                      "max_completion_tokens":128}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert_eq!(
            to_canonical(chat)
                .expect("fixture is translatable")
                .max_tokens,
            Some(128)
        );
    }

    #[test]
    fn rejects_blank_model_when_missing() {
        let raw = r#"{"model":"  ","messages":[{"role":"user","content":"hi"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert!(matches!(
            to_canonical(chat),
            Err(TranslateError::EmptyModel)
        ));
    }

    #[test]
    fn rejects_request_when_messages_empty() {
        let raw = r#"{"model":"m","messages":[]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert!(matches!(
            to_canonical(chat),
            Err(TranslateError::EmptyMessages)
        ));
    }

    #[test]
    fn rejects_unrecognised_role() {
        let raw = r#"{"model":"m","messages":[{"role":"wizard","content":"hi"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert!(matches!(
            to_canonical(chat),
            Err(TranslateError::UnknownRole { role }) if role == "wizard"
        ));
    }

    #[test]
    fn carries_image_part_when_openai_uses_image_url() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":[
                      {"type":"text","text":"what?"},
                      {"type":"image_url","image_url":{"url":"http://x"}}]}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        let canonical = to_canonical(chat).expect("image parts are routable since P6");

        assert_eq!(canonical.messages[0].content, "what?");
    }

    #[test]
    fn rejects_content_part_when_modality_unknown() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":[
                      {"type":"realtime_audio","audio":"x"}]}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert!(matches!(
            to_canonical(chat),
            Err(TranslateError::UnsupportedPart { kind }) if kind == "realtime_audio"
        ));
    }

    #[test]
    fn accepts_null_content_when_tool_turn() {
        let raw =
            r#"{"model":"m","messages":[{"role":"tool","content":null,"tool_call_id":"c1"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        let canonical = to_canonical(chat).expect("fixture is translatable");
        let mut expected = Msg::new(Role::Tool, "");
        expected.tool_call_id = Some("c1".to_owned());
        assert_eq!(canonical.messages, vec![expected]);
    }

    #[test]
    fn reads_anthropic_tool_use_as_a_canonical_call() {
        let raw = r#"{"model":"m","messages":[{"role":"assistant","content":[
                      {"type":"tool_use","id":"tu_1","name":"add","input":{}}]}]}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("tool_use reads as a call");

        assert_eq!(canonical.messages[0].tool_calls[0].name, "add");
    }

    #[test]
    fn carries_responses_input_image_when_modality_routable() {
        let raw = r#"{"model":"m","input":[{"type":"message","role":"user",
                      "content":[{"type":"input_image","image_url":"http://x"}]}]}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("input_image is routable since P6");

        assert_eq!(canonical.messages[0].media[0].kind, "input_image");
    }

    #[test]
    fn carries_ollama_images_when_modality_routable() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi","images":["AAA"]}]}"#;
        let req: OllamaChat = serde_json::from_str(raw).expect("fixture is valid Ollama chat");

        let canonical = ollama_to_canonical(req).expect("images are routable since P6");

        assert_eq!(canonical.messages[0].media[0].kind, "images");
    }

    #[test]
    fn drops_anthropic_thinking_instead_of_rejecting_the_request() {
        // A session that spent a turn on a reasoning-capable model replays its
        // thinking blocks on every later request. Rejecting them 400'd the whole
        // conversation, with no client-side opt-out.
        let raw = r#"{"model":"m","messages":[{"role":"assistant","content":[
                      {"type":"thinking","thinking":"hmm"},
                      {"type":"text","text":"answer"},
                      {"type":"redacted_thinking","data":"xxx"}]}]}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("thinking is dropped, not fatal");

        assert_eq!(canonical.messages[0].content, "answer");
        assert!(canonical.messages[0].media.is_empty());
    }

    #[test]
    fn drops_anthropic_blocks_that_name_no_modality() {
        // Anthropic's block vocabulary grows faster than any routing table.
        // A client that replays its history sends these on every later
        // request, so rejecting one 400s the whole conversation — and
        // carrying one to the upstream 400s there instead, because a carried
        // part is re-spelled verbatim for a wire that has no place for it.
        let raw = r#"{"model":"m","messages":[{"role":"assistant","content":[
                      {"type":"tool_addition","name":"Bash"},
                      {"type":"server_tool_use","id":"s1","name":"web_search"},
                      {"type":"text","text":"answer"}]}]}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical =
            anthropic_to_canonical(req).expect("a non-modality block is dropped, not fatal");

        assert_eq!(canonical.messages[0].content, "answer");
        assert!(canonical.messages[0].media.is_empty());
    }

    #[test]
    fn drops_anthropic_thinking_inside_a_tool_result_payload() {
        let raw = r#"{"model":"m","messages":[
                      {"role":"user","content":[
                        {"type":"tool_result","tool_use_id":"t1","content":[
                          {"type":"thinking","thinking":"hmm"},
                          {"type":"text","text":"result"}]}]}]}"#;
        let req: AnthropicMessages =
            serde_json::from_str(raw).expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("thinking is dropped, not fatal");

        assert_eq!(canonical.messages[0].content, "result");
    }

    #[test]
    fn reports_vision_when_chat_carries_image_part() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":[
                      {"type":"image_url","image_url":{"url":"http://x"}}]}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        let canonical = to_canonical(chat).expect("image parts are routable since P6");

        assert_eq!(chat_modality(&canonical), Modality::Vision);
    }

    #[test]
    fn reports_text_when_chat_has_no_media_parts() {
        let raw = r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;
        let chat: OpenAIChat = serde_json::from_str(raw).expect("fixture is valid OpenAI chat");

        assert_eq!(
            chat_modality(&to_canonical(chat).expect("text is translatable")),
            Modality::Text
        );
    }

    #[test]
    fn converts_bare_string_input_when_responses_prompt_only() {
        let raw = r#"{"model":"m","input":"just this"}"#;
        let req: ResponsesApi = serde_json::from_str(raw).expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("fixture is translatable");
        assert_eq!(canonical.messages, vec![Msg::new(Role::User, "just this")]);
    }

    // ── Gemini inbound ──

    fn gemini(raw: &str) -> Result<CanonicalChat, TranslateError> {
        let mut req: GeminiChat =
            serde_json::from_str(raw).expect("fixture is valid Gemini generateContent");
        // The Gemini wire carries the model in the URL path, so the server fills
        // the field in; the fixtures omit it and set it here, as the server does.
        req.model = "gemini-2.5-flash".to_owned();
        gemini_to_canonical(req)
    }

    #[test]
    fn converts_gemini_when_valid() {
        let canonical = gemini(
            r#"{"systemInstruction":{"parts":[{"text":"be terse"}]},
                "contents":[
                  {"role":"user","parts":[{"text":"add 2 and 3"}]},
                  {"role":"model","parts":[{"text":"calling"}]}],
                "generationConfig":{"temperature":0.3,"maxOutputTokens":512}}"#,
        )
        .expect("fixture is translatable");

        assert_eq!(
            canonical.messages,
            vec![
                Msg::new(Role::System, "be terse"),
                Msg::new(Role::User, "add 2 and 3"),
                Msg::new(Role::Assistant, "calling"),
            ]
        );
    }

    #[test]
    fn reads_gemini_generation_config_when_present() {
        let canonical = gemini(
            r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],
                "generationConfig":{"temperature":0.3,"maxOutputTokens":512}}"#,
        )
        .expect("fixture is translatable");

        assert_eq!(canonical.temperature, Some(0.3));
        assert_eq!(canonical.max_tokens, Some(512));
    }

    /// A `functionResponse` is correlated by its name, since Gemini numbers no
    /// calls, so the name becomes the `tool_call_id`. The turn must still come out
    /// as a tool turn, ahead of the text it was co-located with — reading order,
    /// not wire order.
    #[test]
    fn hoists_gemini_function_response_ahead_of_its_turn() {
        let canonical = gemini(
            r#"{"contents":[{"role":"user","parts":[
                  {"text":"and now"},
                  {"functionResponse":{"name":"add","response":{"result":5}}}]}]}"#,
        )
        .expect("fixture is translatable");

        assert_eq!(
            canonical.messages,
            vec![
                Msg {
                    tool_call_id: Some("add".to_owned()),
                    ..Msg::new(Role::Tool, "5")
                },
                Msg::new(Role::User, "and now"),
            ]
        );
    }

    #[test]
    fn carries_gemini_inline_image_when_modality_routable() {
        let canonical = gemini(
            r#"{"contents":[{"role":"user","parts":[
                  {"text":"what?"},
                  {"inlineData":{"mimeType":"image/png","data":"AAA"}}]}]}"#,
        )
        .expect("inlineData is routable since P6");

        assert_eq!(canonical.messages[0].content, "what?");
        assert_eq!(canonical.messages[0].media[0].kind, "inlineData");
    }

    #[test]
    fn reads_gemini_function_call_as_a_canonical_call() {
        let canonical = gemini(
            r#"{"contents":[{"role":"model","parts":[
                  {"functionCall":{"name":"add","args":{"a":1}}}]}]}"#,
        )
        .expect("functionCall reads as a call");

        assert_eq!(canonical.messages[0].tool_calls[0].id, "add");
    }

    /// Thought parts are the model's own reasoning from a prior turn. They are
    /// captured as opaque [`ReasoningBlock`] carriers — never folded into
    /// `content`, which would leak private reasoning into the visible message.
    #[test]
    fn captures_gemini_thought_as_a_reasoning_carrier() {
        let canonical = gemini(
            r#"{"contents":[{"role":"model","parts":[
                  {"text":"hmm","thought":true},
                  {"text":"the answer"}]}]}"#,
        )
        .expect("a thought part is carried, not rejected");

        let msg = &canonical.messages[0];
        assert_eq!(msg.content, "the answer");
        assert_eq!(msg.reasoning.len(), 1);
        assert_eq!(msg.reasoning[0].source_wire, "gemini");
        assert_eq!(msg.reasoning[0].kind, ReasoningKind::Text);
        assert_eq!(msg.reasoning[0].payload["thought"], json!(true));
        assert_eq!(msg.reasoning[0].payload["text"], json!("hmm"));
    }

    /// A `thoughtSignature` on a `functionCall` part binds the signature to
    /// the call, so it travels on the [`ToolCall`] — the only canonical
    /// place that can say *which* call it belongs to.
    #[test]
    fn captures_gemini_function_call_signature_on_the_call() {
        let canonical = gemini(
            r#"{"contents":[{"role":"model","parts":[
                  {"functionCall":{"name":"add","args":{"a":1}},
                   "thoughtSignature":"sig-abc"}]}]}"#,
        )
        .expect("fixture is translatable");

        assert_eq!(
            canonical.messages[0].tool_calls[0].thought_signature.as_deref(),
            Some("sig-abc")
        );
    }

    /// A `thoughtSignature` on a plain part becomes a `Signature` carrier;
    /// the part's own text still joins `content`.
    #[test]
    fn captures_gemini_part_signature_as_a_signature_carrier() {
        let canonical = gemini(
            r#"{"contents":[{"role":"model","parts":[
                  {"text":"visible","thoughtSignature":"sig-xyz"}]}]}"#,
        )
        .expect("fixture is translatable");

        let msg = &canonical.messages[0];
        assert_eq!(msg.content, "visible");
        assert_eq!(msg.reasoning.len(), 1);
        assert_eq!(msg.reasoning[0].kind, ReasoningKind::Signature);
        assert_eq!(msg.reasoning[0].payload["thoughtSignature"], json!("sig-xyz"));
    }

    #[test]
    fn rejects_gemini_when_contents_empty() {
        assert!(matches!(
            gemini(r#"{"contents":[]}"#),
            Err(TranslateError::EmptyMessages)
        ));
    }

    #[test]
    fn rejects_gemini_when_role_unrecognised() {
        assert!(matches!(
            gemini(r#"{"contents":[{"role":"system","parts":[{"text":"hi"}]}]}"#),
            Err(TranslateError::UnknownRole { role }) if role == "system"
        ));
    }

    /// A body whose URL-path id was never lifted reaches the adapter with an empty
    /// model, and must fail there rather than at the upstream.
    #[test]
    fn rejects_gemini_when_model_never_lifted_from_the_path() {
        let req: GeminiChat =
            serde_json::from_str(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#)
                .expect("fixture is valid Gemini");

        assert!(matches!(
            gemini_to_canonical(req),
            Err(TranslateError::EmptyModel)
        ));
    }

    #[test]
    fn reports_vision_when_gemini_carries_inline_image() {
        let canonical = gemini(
            r#"{"contents":[{"role":"user","parts":[
                  {"inlineData":{"mimeType":"image/png","data":"AAA"}}]}]}"#,
        )
        .expect("inlineData is routable since P6");

        assert_eq!(chat_modality(&canonical), Modality::Vision);
    }

    // ── Pair registry ──

    /// Every cell the reference registers and this build does not implement must
    /// be missing *and* must error. A pair that quietly became supported without a
    /// conversion behind it is the exact defect the registry exists to prevent, so
    /// the assertion is on behaviour (`pair_named` errors) and not only on the
    /// list's contents.
    ///
    /// The count is deliberately not asserted as a literal. It is derived from
    /// the reference's `register(...)` calls minus the antigravity aliases of
    /// gemini (see [`missing_pairs`]), so pinning a number here would break on a
    /// legitimate reference change without saying anything about behaviour. What
    /// must hold is that the list is non-empty, every entry names the file that
    /// implements it, and every entry errors.
    #[test]
    fn errors_for_every_missing_pair_in_the_reference_matrix() {
        let missing = missing_pairs();
        assert!(
            !missing.is_empty(),
            "the matrix is not empty and this build misses cells"
        );

        for pair in missing {
            let err = pair_named(pair.name)
                .expect_err("a listed missing pair must not resolve to an implementation");
            assert!(
                matches!(&err, TranslateError::UnsupportedPair { pair: name } if name == pair.name)
            );
            assert!(
                !pair.reference.is_empty(),
                "{} names no reference file",
                pair.name
            );
        }
    }

    #[test]
    fn covers_the_whole_reference_matrix() {
        // Every name is listed exactly once. A duplicate would let one cell's
        // reference file drift from another's without any test noticing.
        let mut names: Vec<&str> = missing_pairs().iter().map(|m| m.name).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "a missing pair is listed twice");

        // The two lists partition what this build knows about: nothing is claimed
        // as implemented and missing at once, and nothing is supported without a
        // variant behind it.
        assert!(
            supported_pairs().len() == Pair::ALL.len(),
            "supported_pairs must be the whole enum, not a subset",
        );
    }

    #[test]
    fn resolves_every_supported_pair_by_name() {
        for pair in supported_pairs() {
            assert_eq!(
                pair_named(pair.as_str()).expect("a registered pair resolves"),
                *pair
            );
        }
    }

    /// The two lists must partition the reference matrix. A name in both means a
    /// conversion is claimed and missing at once, which is worse than either.
    #[test]
    fn supported_and_missing_pairs_never_overlap() {
        for pair in supported_pairs() {
            assert!(
                !missing_pairs().iter().any(|m| m.name == pair.as_str()),
                "{} is both implemented and listed as missing",
                pair.as_str()
            );
        }
    }

    #[test]
    fn errors_on_an_unknown_pair_name() {
        assert!(matches!(
            pair_named("no-such-dialect-to-canonical"),
            Err(TranslateError::UnsupportedPair { pair }) if pair == "no-such-dialect-to-canonical"
        ));
    }

    /// Every outbound renderer the dispatch table offers must be named here, or
    /// the registry would report a cell as missing while a provider dispatches on
    /// it. This is the one test that catches a renderer added to `OutboundWire`
    /// without a `Pair` behind it.
    ///
    /// `antigravity` is exempt because the reference registers one function under
    /// both names — implementing gemini implements it — and the next test holds
    /// that exemption to exactly one cell.
    #[test]
    fn names_every_outbound_renderer_in_the_pair_registry() {
        for wire in crate::OutboundWire::ALL {
            if *wire == crate::OutboundWire::Antigravity {
                continue;
            }
            let name = format!("canonical-to-{}", wire.as_str());
            assert!(
                pair_named(&name).is_ok(),
                "{name} has a renderer but no Pair: it would be reported missing while dispatching",
            );
        }
    }

    /// The antigravity and gemini renderers are one function, so the matrix claims
    /// one cell for it — naming both would count a cell twice, and the reference's
    /// own accounting does the same.
    #[test]
    fn keeps_one_pair_name_for_the_antigravity_gemini_twin() {
        assert!(pair_named("canonical-to-gemini").is_ok());
        assert!(
            pair_named("canonical-to-antigravity").is_err(),
            "the twin is one cell, not two"
        );
    }

    // --- Gemini non-streamed replies (docs/22, D6) ---------------------------

    fn gemini_reply(parts: &str, finish: &str) -> serde_json::Value {
        serde_json::from_str(&format!(
            r#"{{"candidates":[{{"content":{{"role":"model","parts":{parts}}},"finishReason":"{finish}"}}],"usageMetadata":{{"promptTokenCount":5,"candidatesTokenCount":1,"totalTokenCount":6}},"modelVersion":"gemini-3-pro"}}"#
        ))
        .expect("a test body")
    }

    #[test]
    fn renders_a_gemini_text_reply_as_an_openai_completion() {
        let value = gemini_reply(r#"[{"text":"64"}]"#, "STOP");
        let out = gemini_response_to_openai(&value, "requested").expect("text renders");
        assert_eq!(out["object"], "chat.completion");
        assert_eq!(
            out["model"], "gemini-3-pro",
            "the served model, not the request"
        );
        assert_eq!(out["choices"][0]["message"]["content"], "64");
        assert_eq!(out["choices"][0]["finish_reason"], "stop");
        assert_eq!(out["usage"]["prompt_tokens"], 5);
        assert_eq!(out["usage"]["completion_tokens"], 1);
        assert_eq!(out["usage"]["total_tokens"], 6);
    }

    #[test]
    fn joins_text_parts_and_leaves_thoughts_out_of_the_answer() {
        let value = gemini_reply(
            r#"[{"text":"reasoning","thought":true},{"text":"4"},{"text":" four"}]"#,
            "STOP",
        );
        let out = gemini_response_to_openai(&value, "m").expect("text renders");
        assert_eq!(out["choices"][0]["message"]["content"], "4 four");
    }

    #[test]
    fn maps_gemini_finish_reasons_onto_openai_ones() {
        let cut = gemini_response_to_openai(&gemini_reply(r#"[{"text":"x"}]"#, "MAX_TOKENS"), "m");
        assert_eq!(
            cut.expect("renders")["choices"][0]["finish_reason"],
            "length"
        );
        let blocked = gemini_response_to_openai(&gemini_reply(r#"[{"text":"x"}]"#, "SAFETY"), "m");
        assert_eq!(
            blocked.expect("renders")["choices"][0]["finish_reason"],
            "content_filter"
        );
    }

    #[test]
    fn keeps_an_empty_text_reply_so_the_empty_check_can_judge_it() {
        let value = gemini_reply(r#"[{"text":""}]"#, "STOP");
        let out = gemini_response_to_openai(&value, "m").expect("an empty reply still renders");
        assert_eq!(out["choices"][0]["message"]["content"], "");
    }

    #[test]
    fn renders_a_function_call_as_a_tool_call() {
        let call = gemini_reply(r#"[{"functionCall":{"name":"f","args":{"a":1}}}]"#, "STOP");
        let out = gemini_response_to_openai(&call, "m").expect("a call renders");
        let message = &out["choices"][0]["message"];

        assert_eq!(message["tool_calls"][0]["function"]["name"], "f", "{out}");
        assert_eq!(message["tool_calls"][0]["id"], "f", "{out}");
        assert_eq!(out["choices"][0]["finish_reason"], "tool_calls", "{out}");
    }

    #[test]
    fn leaves_a_blocked_prompt_untranslated() {
        let blocked = serde_json::json!({"promptFeedback": {"blockReason": "SAFETY"}});
        assert!(gemini_response_to_openai(&blocked, "m").is_none());
        let error = serde_json::json!({"error": {"code": 400, "message": "bad"}});
        assert!(gemini_response_to_openai(&error, "m").is_none());
    }

    #[test]
    fn a_chat_without_stream_decodes_as_non_streaming() {
        // A client that omits `stream` wants the whole reply. Before this default,
        // every non-OpenAI renderer refused such a request as "missing field stream".
        let chat: CanonicalChat =
            serde_json::from_str(r#"{"model":"m","messages":[]}"#).expect("a chat body");
        assert!(!chat.stream);
    }

    // ── Reasoning carriers (Contract B) ──

    #[test]
    fn captures_openai_reasoning_content_and_details_as_carriers() {
        let canonical = to_canonical(openai(
            r#"{"model":"m","messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"answer",
                 "reasoning_content":"thinking",
                 "reasoning_details":[{"type":"reasoning.text","text":"thinking"}]}]}"#,
        ))
        .expect("fixture is translatable");

        let msg = &canonical.messages[1];
        assert_eq!(msg.content, "answer");
        assert_eq!(msg.reasoning.len(), 2);
        assert_eq!(msg.reasoning[0].source_wire, "openai");
        assert_eq!(msg.reasoning[0].kind, ReasoningKind::Text);
        assert_eq!(msg.reasoning[0].payload, json!("thinking"));
        assert_eq!(msg.reasoning[1].kind, ReasoningKind::Details);
        assert_eq!(
            msg.reasoning[1].payload,
            json!([{"type":"reasoning.text","text":"thinking"}])
        );
    }

    #[test]
    fn captures_anthropic_thinking_and_redacted_blocks_as_carriers() {
        let req: AnthropicMessages = serde_json::from_str(
            r#"{"model":"claude","max_tokens":64,"messages":[
                {"role":"assistant","content":[
                    {"type":"thinking","thinking":"hmm","signature":"sig-1"},
                    {"type":"redacted_thinking","data":"blob"},
                    {"type":"text","text":"answer"}]}]}"#,
        )
        .expect("fixture is valid Anthropic Messages");

        let canonical = anthropic_to_canonical(req).expect("fixture is translatable");
        let msg = &canonical.messages[0];

        assert_eq!(msg.content, "answer");
        assert_eq!(msg.reasoning.len(), 2);
        assert_eq!(msg.reasoning[0].source_wire, "anthropic");
        assert_eq!(msg.reasoning[0].kind, ReasoningKind::Text);
        assert_eq!(msg.reasoning[0].payload["type"], json!("thinking"));
        assert_eq!(msg.reasoning[0].payload["signature"], json!("sig-1"));
        assert_eq!(msg.reasoning[1].kind, ReasoningKind::Redacted);
        assert_eq!(msg.reasoning[1].payload["data"], json!("blob"));
    }

    #[test]
    fn captures_a_responses_reasoning_item_as_a_carrier() {
        let req: ResponsesApi = serde_json::from_str(
            r#"{"model":"m","input":[
                {"type":"reasoning","summary":[{"type":"summary_text","text":"hmm"}]},
                {"type":"message","role":"agent_message",
                 "content":[{"type":"output_text","text":"answer"}]}]}"#,
        )
        .expect("fixture is valid Responses");

        let canonical = responses_to_canonical(req).expect("fixture is translatable");

        // The reasoning item survives as its own carrier-bearing turn rather
        // than being filtered out as an empty message.
        let reasoning_turn = canonical
            .messages
            .iter()
            .find(|m| !m.reasoning.is_empty())
            .expect("the reasoning item is carried");
        assert_eq!(reasoning_turn.reasoning[0].source_wire, "responses");
        assert_eq!(reasoning_turn.reasoning[0].kind, ReasoningKind::Details);
        assert_eq!(reasoning_turn.reasoning[0].payload["type"], json!("reasoning"));
    }
}
