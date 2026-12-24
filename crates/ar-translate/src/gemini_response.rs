//! OpenAI chat-completion replies rendered as Gemini `generateContent`
//! responses — the `canonical-to-gemini-response` pair — and the streaming
//! half that turns OpenAI chunks into `GenerateContentResponse` SSE frames.
//!
//! # The reply envelope
//!
//! [`openai_reply_to_gemini`] builds the whole `GenerateContentResponse` a
//! non-streaming `/v1beta/models/{model}:generateContent` client expects:
//! `candidates[0].content.{role:"model",parts[]}`, a `finishReason`, and
//! `usageMetadata`. [`GeminiSseEncoder`] is the stateful chunk converter the
//! stream path drives: text deltas become `parts:[{"text":…}]` frames as they
//! arrive, tool-call argument fragments accumulate into one `functionCall`
//! part each, and the terminal frame — emitted when the upstream closes, so a
//! trailing usage-only chunk still lands — carries `finishReason` and
//! `usageMetadata` together, the way the real API spells its last event.
//!
//! # The Gemini-origin carrier
//!
//! `ar-server`'s executor normalises every non-streaming upstream reply to
//! OpenAI JSON before the route layer sees it, and
//! [`crate::gemini_response_to_openai`] is where a Gemini reply becomes that
//! JSON. Gemini's `thought: true` reasoning parts and part-level
//! `thoughtSignature`s have no OpenAI spelling, so the normalisation stores
//! the reply's own `parts`, `usageMetadata` and `finishReason` verbatim under
//! [`GEMINI_ORIGIN_KEY`] on the completion object. A Gemini client gets them
//! back byte-for-byte through [`openai_reply_to_gemini`]; every other dialect
//! either builds a fresh envelope (which drops the key) or passes through
//! [`strip_gemini_carriers`], so the carrier never reaches a wire it does not
//! belong to.
//!
//! # Deliberate simplifications
//!
//! * Cross-provider reasoning (`reasoning_content` on the OpenAI message) is
//!   dropped, not rendered as `thought` parts: a `thought: true` part this
//!   build invented would be replayed into the client's next request as the
//!   model's own prior reasoning, which is a claim the upstream never made.
//!   Only parts the Gemini upstream itself signed or flagged survive, via the
//!   carrier.
//! * `functionCall` parts carry `name` and `args`; Gemini's optional `id`
//!   correlator has no OpenAI counterpart and is not invented.

use serde_json::{Map, Value, json};

/// The root key an OpenAI-normalised completion carries a Gemini reply's
/// verbatim parts, usage and finish reason under.
///
/// Written by [`crate::gemini_response_to_openai`], read by
/// [`openai_reply_to_gemini`], removed by [`strip_gemini_carriers`]. The `x_`
/// prefix keeps it clear of every OpenAI field a client could legitimately
/// send; it is internal state, never wire.
pub(crate) const GEMINI_ORIGIN_KEY: &str = "x_gemini_origin";

/// Re-frames a completed OpenAI chat-completion reply as a Gemini
/// `GenerateContentResponse`.
///
/// When the completion carries [`GEMINI_ORIGIN_KEY`] — the mark of a reply a
/// Gemini upstream produced — the response replays that reply's own `parts`,
/// `usageMetadata` and `finishReason` verbatim, so `thought: true` parts and
/// every `thoughtSignature` (on text parts and on `functionCall` parts
/// alike) round-trip exactly. Any other completion is synthesised: `content`
/// becomes one `text` part, each `tool_calls` entry becomes a `functionCall`
/// part, `finish_reason` maps onto Gemini's `finishReason` vocabulary, and
/// `usage` maps onto `usageMetadata`.
#[must_use]
pub fn openai_reply_to_gemini(reply: &Value) -> Value {
    let origin = reply.get(GEMINI_ORIGIN_KEY);
    let choice = reply.pointer("/choices/0");
    let message = choice.and_then(|c| c.get("message"));

    let parts = origin
        .and_then(|o| o.get("parts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| synthesized_parts(message));

    let finish = origin
        .and_then(|o| o.get("finishReason"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            gemini_finish_reason(
                choice
                    .and_then(|c| c.get("finish_reason"))
                    .and_then(Value::as_str),
            )
            .to_owned()
        });

    let usage_metadata = origin
        .and_then(|o| o.get("usageMetadata"))
        .filter(|u| u.is_object())
        .cloned()
        .or_else(|| reply.get("usage").and_then(gemini_usage_metadata));

    let mut frame = json!({
        "candidates": [{
            "content": { "role": "model", "parts": parts },
            "finishReason": finish,
            "index": 0,
        }],
    });
    if let Some(id) = reply
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        frame["responseId"] = json!(id);
    }
    if let Some(model) = reply
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
    {
        frame["modelVersion"] = json!(model);
    }
    if let Some(usage) = usage_metadata {
        frame["usageMetadata"] = usage;
    }
    frame
}

/// Removes the [`GEMINI_ORIGIN_KEY`] carrier from a completion bound for a
/// client that reads it as plain OpenAI.
///
/// The carrier is internal state for [`openai_reply_to_gemini`]; relaying it
/// to an OpenAI client would publish the upstream's reasoning parts inside a
/// field that client never asked for. Every other dialect builds a fresh
/// envelope and drops the key on its own — this exists for the one dialect
/// that passes the completion through.
#[must_use]
pub fn strip_gemini_carriers(mut reply: Value) -> Value {
    if let Some(object) = reply.as_object_mut() {
        object.remove(GEMINI_ORIGIN_KEY);
    }
    reply
}

/// The `parts` array a non-Gemini completion synthesises: one `text` part for
/// the answer, one `functionCall` part per tool call.
///
/// `reasoning_content` is deliberately not read: it is another provider's
/// private reasoning, and the only `thought: true` parts this build may emit
/// are ones a Gemini upstream itself produced (the carrier path above).
fn synthesized_parts(message: Option<&Value>) -> Vec<Value> {
    let Some(message) = message else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    if let Some(text) = message
        .get("content")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        parts.push(json!({ "text": text }));
    }
    let calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    parts.extend(calls.iter().filter_map(function_call_part));
    parts
}

/// One OpenAI `tool_calls` entry as a Gemini `functionCall` part, or `None`
/// when the call names no function.
///
/// A `thoughtSignature` the call carries — under either spelling, on the call
/// or inside `function` — is re-attached as the part-level sibling Gemini
/// expects. Calls arriving through the stream encoder take the same path.
fn function_call_part(call: &Value) -> Option<Value> {
    let name = call
        .pointer("/function/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())?;
    let args = call
        .pointer("/function/arguments")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or_else(|| json!({}));
    let mut part = json!({ "functionCall": { "name": name, "args": args } });
    if let Some(signature) = call_signature(call) {
        part["thoughtSignature"] = json!(signature);
    }
    Some(part)
}

/// The `thoughtSignature` an OpenAI-shaped tool call carries, under either
/// spelling and at either level the carrier writers use.
fn call_signature(call: &Value) -> Option<&str> {
    ["thoughtSignature", "thought_signature"]
        .iter()
        .find_map(|key| call.get(*key).and_then(Value::as_str))
        .or_else(|| {
            ["thoughtSignature", "thought_signature"].iter().find_map(|key| {
                call.pointer(&format!("/function/{key}"))
                    .and_then(Value::as_str)
            })
        })
}

/// OpenAI's `finish_reason` onto Gemini's `finishReason`.
///
/// Gemini has no tool-call finish: a reply that ends in calls finishes `STOP`,
/// which is also what the API itself reports for them. Spellings Gemini
/// already uses pass through unchanged — the carrier path can hand one back
/// verbatim when the upstream's own reason was unusual.
fn gemini_finish_reason(reason: Option<&str>) -> &str {
    const GEMINI_REASONS: &[&str] = &[
        "STOP",
        "MAX_TOKENS",
        "SAFETY",
        "RECITATION",
        "OTHER",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "SPII",
        "LANGUAGE",
        "MALFORMED_FUNCTION_CALL",
        "IMAGE_SAFETY",
        "UNEXPECTED_TOOL_CALL",
        "FINISH_REASON_UNSPECIFIED",
    ];
    match reason {
        Some("length") | Some("max_tokens") => "MAX_TOKENS",
        Some("content_filter") => "SAFETY",
        Some(reason) if GEMINI_REASONS.contains(&reason) => reason,
        _ => "STOP",
    }
}

/// OpenAI's `usage` object as Gemini's `usageMetadata`.
///
/// The three headline counts map by name; `prompt_tokens_details.cached_tokens`
/// and `completion_tokens_details.reasoning_tokens` — the spellings an
/// OpenAI-shaped usage carries cached and thinking counts under — map onto
/// `cachedContentTokenCount` and `thoughtsTokenCount` when present. Gemini's
/// own spellings are accepted too, so a usage object that already crossed the
/// boundary once still renders.
fn gemini_usage_metadata(usage: &Value) -> Option<Value> {
    if !usage.is_object() {
        return None;
    }
    let count = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| usage.get(*key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let thoughts = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let prompt = count(&["prompt_tokens", "promptTokenCount"]);
    let completion = count(&["completion_tokens", "candidatesTokenCount"]);
    // Gemini's total counts thoughts alongside candidates, so the reported
    // total wins when it is larger and the computed floor covers a usage
    // object that named no total at all.
    let total = count(&["total_tokens", "totalTokenCount"])
        .max(prompt.saturating_add(completion).saturating_add(thoughts));
    let mut metadata = json!({
        "promptTokenCount": prompt,
        "candidatesTokenCount": completion,
        "totalTokenCount": total,
    });
    if cached > 0 {
        metadata["cachedContentTokenCount"] = json!(cached);
    }
    if thoughts > 0 {
        metadata["thoughtsTokenCount"] = json!(thoughts);
    }
    Some(metadata)
}

/// One accumulated tool call inside [`GeminiSseEncoder`].
#[derive(Debug)]
struct StreamTool {
    /// OpenAI's `tool_calls[].index`, the correlation the deltas arrive under.
    key: u64,
    /// The function name, taken from the first delta that carries one.
    name: String,
    /// The JSON argument text, accumulated fragment by fragment.
    arguments: String,
    /// A `thoughtSignature` the call carried, when one arrived.
    thought_signature: Option<String>,
}

/// The streaming half of the pair: OpenAI `chat.completion.chunk`s in,
/// `GenerateContentResponse` frames out.
///
/// Feed every chunk through [`Self::push`]; each returned [`Value`] is one SSE
/// `data:` payload, framed by the caller as `data: {json}\n\n`. When the
/// upstream closes, [`Self::finish`] emits the terminal frame — the one
/// carrying `finishReason`, the accumulated `functionCall` parts and the last
/// `usageMetadata` seen. Terminal emission is deferred to that call on
/// purpose: an OpenAI stream reports usage on a chunk *after* its
/// `finish_reason`, and emitting at the finish chunk would lose it.
///
/// A stream that never named a finish reason produces no terminal frame, so
/// the relay's truncation marker is what the client sees — the same contract
/// every other dialect's re-framer keeps.
#[derive(Debug, Default)]
pub struct GeminiSseEncoder {
    /// The completion id the upstream named, for `responseId`.
    id: String,
    /// The served model, for `modelVersion`.
    model: String,
    /// Tool calls in arrival order, keyed by their OpenAI index.
    tools: Vec<StreamTool>,
    /// The `finishReason` (already Gemini-spelled) the stream closed with.
    finish: Option<String>,
    /// The last `usageMetadata` the stream carried.
    usage: Option<Value>,
    /// Whether the terminal frame already went out.
    terminal_sent: bool,
}

impl GeminiSseEncoder {
    /// An encoder that has seen no chunks yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The Gemini frames one OpenAI chunk lifts to. A chunk with no text and
    /// no calls contributes nothing; a `choices: []` usage-only chunk updates
    /// the stored `usageMetadata` and likewise emits nothing.
    pub fn push(&mut self, chunk: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if let Some(id) = chunk
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            self.id = id.to_owned();
        }
        if let Some(model) = chunk
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
        {
            self.model = model.to_owned();
        }
        if let Some(metadata) = chunk
            .get("usage")
            .filter(|usage| usage.is_object())
            .and_then(gemini_usage_metadata)
        {
            self.usage = Some(metadata);
        }
        let Some(choice) = chunk.pointer("/choices/0") else {
            return out;
        };
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
        {
            self.finish = Some(gemini_finish_reason(Some(reason)).to_owned());
        }
        let delta = choice.get("delta");
        if let Some(text) = delta
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            out.push(self.event(vec![json!({ "text": text })]));
        }
        if let Some(calls) = delta
            .and_then(|d| d.get("tool_calls"))
            .and_then(Value::as_array)
        {
            for call in calls {
                self.tool_call(call);
            }
        }
        out
    }

    /// The terminal `GenerateContentResponse`, or nothing when the stream
    /// never finished.
    ///
    /// `fallback` is the `finish_reason` the caller tracked independently —
    /// the `[DONE]` close path records `"stop"` without a chunk ever carrying
    /// one, and this maps it into Gemini's spelling like any other.
    pub fn finish(&mut self, fallback: Option<&str>) -> Vec<Value> {
        if self.terminal_sent {
            return Vec::new();
        }
        let reason = self.finish.take().or_else(|| {
            fallback.map(|reason| gemini_finish_reason(Some(reason)).to_owned())
        });
        let Some(reason) = reason else {
            return Vec::new();
        };
        self.terminal_sent = true;
        let parts: Vec<Value> = self
            .tools
            .iter()
            .filter(|tool| !tool.name.is_empty())
            .map(|tool| {
                let mut part = json!({
                    "functionCall": {
                        "name": tool.name,
                        "args": serde_json::from_str::<Value>(&tool.arguments)
                            .unwrap_or_else(|_| json!({})),
                    },
                });
                if let Some(signature) = &tool.thought_signature {
                    part["thoughtSignature"] = json!(signature);
                }
                part
            })
            .collect();
        // An empty `parts` array is how the API spells a reply that produced
        // only a finish — kept rather than dropped, matching the envelope.
        let candidate = json!({
            "content": { "role": "model", "parts": parts },
            "finishReason": reason,
            "index": 0,
        });
        let usage = self.usage.take();
        vec![self.event_with(candidate, usage)]
    }

    /// Accumulates one `tool_calls` delta into its slot.
    fn tool_call(&mut self, call: &Value) {
        let key = call
            .get("index")
            .and_then(Value::as_u64)
            .unwrap_or(self.tools.len() as u64);
        let slot = if let Some(slot) = self.tools.iter().position(|tool| tool.key == key) {
            slot
        } else {
            self.tools.push(StreamTool {
                key,
                name: String::new(),
                arguments: String::new(),
                thought_signature: None,
            });
            self.tools.len() - 1
        };
        let tool = &mut self.tools[slot];
        if tool.name.is_empty()
            && let Some(name) = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
        {
            tool.name = name.to_owned();
        }
        if let Some(arguments) = call
            .pointer("/function/arguments")
            .and_then(Value::as_str)
            .filter(|arguments| !arguments.is_empty())
        {
            tool.arguments.push_str(arguments);
        }
        if tool.thought_signature.is_none()
            && let Some(signature) = call_signature(call)
        {
            tool.thought_signature = Some(signature.to_owned());
        }
    }

    /// One `GenerateContentResponse` frame around `parts`.
    fn event(&self, parts: Vec<Value>) -> Value {
        self.event_with(
            json!({
                "content": { "role": "model", "parts": parts },
                "index": 0,
            }),
            None,
        )
    }

    /// One `GenerateContentResponse` frame around a ready candidate, with an
    /// optional `usageMetadata`.
    fn event_with(&self, candidate: Value, usage: Option<Value>) -> Value {
        let mut frame = Map::new();
        if !self.id.is_empty() {
            frame.insert("responseId".to_owned(), Value::from(self.id.as_str()));
        }
        if !self.model.is_empty() {
            frame.insert(
                "modelVersion".to_owned(),
                Value::from(self.model.as_str()),
            );
        }
        frame.insert("candidates".to_owned(), json!([candidate]));
        if let Some(usage) = usage {
            frame.insert("usageMetadata".to_owned(), usage);
        }
        Value::Object(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai_reply(message: Value, finish: &str) -> Value {
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1,
            "model": "served-model",
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish,
            }],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 7,
                "total_tokens": 18,
            },
        })
    }

    #[test]
    fn reply_should_render_text_finish_and_usage() {
        let reply = openai_reply(json!({"role": "assistant", "content": "hi"}), "stop");

        let out = openai_reply_to_gemini(&reply);

        assert_eq!(out["candidates"][0]["content"]["role"], "model");
        assert_eq!(out["candidates"][0]["content"]["parts"][0]["text"], "hi");
        assert_eq!(out["candidates"][0]["finishReason"], "STOP");
        assert_eq!(out["responseId"], "chatcmpl-1");
        assert_eq!(out["modelVersion"], "served-model");
        assert_eq!(out["usageMetadata"]["promptTokenCount"], 11);
        assert_eq!(out["usageMetadata"]["candidatesTokenCount"], 7);
        assert_eq!(out["usageMetadata"]["totalTokenCount"], 18);
    }

    #[test]
    fn reply_should_map_finish_reasons() {
        for (openai, gemini) in [
            ("stop", "STOP"),
            ("length", "MAX_TOKENS"),
            ("content_filter", "SAFETY"),
            ("tool_calls", "STOP"),
        ] {
            let reply = openai_reply(json!({"role": "assistant", "content": ""}), openai);
            assert_eq!(
                openai_reply_to_gemini(&reply)["candidates"][0]["finishReason"],
                gemini,
                "{openai}"
            );
        }
    }

    #[test]
    fn reply_should_render_tool_calls_as_function_call_parts() {
        let reply = openai_reply(
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "read", "arguments": "{\"path\":\"a\"}"},
                }],
            }),
            "tool_calls",
        );

        let out = openai_reply_to_gemini(&reply);
        let part = &out["candidates"][0]["content"]["parts"][0];

        assert_eq!(part["functionCall"]["name"], "read");
        assert_eq!(part["functionCall"]["args"]["path"], "a");
        assert_eq!(out["candidates"][0]["finishReason"], "STOP");
    }

    #[test]
    fn reply_should_replay_the_gemini_origin_verbatim() {
        let parts = json!([
            {"text": "pondering", "thought": true, "thoughtSignature": "sig-thought"},
            {"text": "answer", "thoughtSignature": "sig-text"},
            {"functionCall": {"name": "read", "args": {"p": 1}}, "thoughtSignature": "sig-call"},
        ]);
        let mut reply = openai_reply(
            json!({"role": "assistant", "content": "answer"}),
            "stop",
        );
        reply["x_gemini_origin"] = json!({
            "parts": parts,
            "usageMetadata": {
                "promptTokenCount": 3,
                "candidatesTokenCount": 4,
                "totalTokenCount": 7,
                "thoughtsTokenCount": 9,
                "cachedContentTokenCount": 2,
            },
            "finishReason": "MAX_TOKENS",
        });

        let out = openai_reply_to_gemini(&reply);

        assert_eq!(out["candidates"][0]["content"]["parts"], parts);
        assert_eq!(out["candidates"][0]["finishReason"], "MAX_TOKENS");
        assert_eq!(out["usageMetadata"]["thoughtsTokenCount"], 9);
        assert_eq!(out["usageMetadata"]["cachedContentTokenCount"], 2);
    }

    #[test]
    fn strip_should_remove_only_the_origin_key() {
        let mut reply = openai_reply(json!({"role": "assistant", "content": "hi"}), "stop");
        reply["x_gemini_origin"] = json!({"parts": []});

        let out = strip_gemini_carriers(reply);

        assert!(out.get("x_gemini_origin").is_none());
        assert!(out.get("choices").is_some());
    }

    #[test]
    fn encoder_should_stream_text_then_finish_with_usage() {
        let mut encoder = GeminiSseEncoder::new();

        let first = encoder.push(&json!({
            "id": "c1", "model": "m",
            "choices": [{"delta": {"role": "assistant", "content": "Hel"}}],
        }));
        let second = encoder.push(&json!({
            "choices": [{"delta": {"content": "lo"}, "finish_reason": "stop"}],
        }));
        let usage = encoder.push(&json!({
            "choices": [],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5},
        }));
        assert!(usage.is_empty(), "a usage-only chunk emits nothing yet");
        let terminal = encoder.finish(Some("stop"));

        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["candidates"][0]["content"]["parts"][0]["text"], "Hel");
        assert_eq!(second[0]["candidates"][0]["content"]["parts"][0]["text"], "lo");
        assert_eq!(terminal.len(), 1, "{terminal:?}");
        let frame = &terminal[0];
        assert_eq!(frame["candidates"][0]["finishReason"], "STOP");
        assert_eq!(frame["usageMetadata"]["totalTokenCount"], 5);
        assert_eq!(frame["responseId"], "c1");
        assert_eq!(frame["modelVersion"], "m");
    }

    #[test]
    fn encoder_should_accumulate_tool_calls_into_one_part_each() {
        let mut encoder = GeminiSseEncoder::new();
        encoder.push(&json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{\"pa"}},
                {"index": 1, "id": "c2", "function": {"name": "write", "arguments": "{}"}},
            ]}}],
        }));
        encoder.push(&json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"arguments": "th\":\"a\"}"}},
            ]}, "finish_reason": "tool_calls"}],
        }));

        let terminal = encoder.finish(None);

        assert_eq!(terminal.len(), 1);
        let parts = terminal[0]["candidates"][0]["content"]["parts"]
            .as_array()
            .expect("parts");
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(parts[0]["functionCall"]["name"], "read");
        assert_eq!(parts[0]["functionCall"]["args"]["path"], "a");
        assert_eq!(parts[1]["functionCall"]["name"], "write");
        assert_eq!(terminal[0]["candidates"][0]["finishReason"], "STOP");
    }

    #[test]
    fn encoder_should_emit_nothing_without_a_finish() {
        let mut encoder = GeminiSseEncoder::new();
        encoder.push(&json!({"choices": [{"delta": {"content": "hi"}}]}));

        assert!(encoder.finish(None).is_empty());
    }

    #[test]
    fn encoder_should_keep_a_call_signature_on_its_part() {
        let mut encoder = GeminiSseEncoder::new();
        encoder.push(&json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "read", "arguments": "{}"},
                 "thoughtSignature": "sig-call"},
            ]}, "finish_reason": "tool_calls"}],
        }));

        let terminal = encoder.finish(None);
        let part = &terminal[0]["candidates"][0]["content"]["parts"][0];

        assert_eq!(part["thoughtSignature"], "sig-call", "{part:?}");
    }
}
