//! Incremental, content-free telemetry for one inbound streaming completion.
//!
//! The scanner observes wire bytes without changing or retaining their payload.
//! Callers supply a monotonic offset for every chunk and for end-of-input, so
//! tests and production callers share exactly the same clock semantics. Only a
//! bounded partial line is retained; parsed JSON and output text are discarded
//! after their counts and phase flags have been recorded.

// Phase 3 relay integration is intentionally separate from Phase 0. The
// deterministic scanner is compiled and tested now, but not yet called by the
// response relay.
#![allow(dead_code)]

use std::time::Duration;

use serde_json::Value;

/// Maximum bytes retained for one incomplete SSE or NDJSON line.
///
/// This matches the existing usage scanner's bound. An oversized line is
/// discarded through its newline, then scanning resumes at the next line.
pub(crate) const MAX_PENDING_LINE_BYTES: usize = 64 * 1024;

/// Inbound wire dialect whose raw stream bytes the scanner consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamDialect {
    /// OpenAI chat completions SSE chunks.
    OpenAiChat,
    /// Anthropic Messages SSE events.
    AnthropicMessages,
    /// OpenAI Responses SSE events.
    OpenAiResponses,
    /// Ollama chat NDJSON frames.
    Ollama,
}

/// Normalized reason carried by a protocol-terminal frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamFinishReason {
    /// The model reached a natural stopping point.
    Stop,
    /// An output-token limit ended the answer.
    Length,
    /// The model ended the answer to request tool execution.
    ToolCalls,
    /// A provider safety filter ended the answer.
    ContentFilter,
    /// A terminal reason outside the normalized categories.
    Other,
}

/// Why a visible decode-window measurement is not currently valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeWindowInvalidReason {
    /// No non-empty visible output delta has been observed.
    NoVisibleOutput,
    /// Visible output started, but its latest-offset endpoint is unavailable.
    MissingLastVisibleOutput,
    /// The supplied monotonic offsets put the last output before the first.
    NonMonotonicVisibleEndpoints,
}

/// Validity of the derived visible decode-window measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeWindowValidity {
    /// Both endpoints and non-empty visible output exist, in monotonic order.
    Valid,
    /// The measurement must not be used for the contained reason.
    Invalid(DecodeWindowInvalidReason),
}

/// Content-free state observed at one point in a stream.
///
/// Timestamps are absolute caller-supplied monotonic offsets, not wall-clock
/// times. `None` means the corresponding phase has not been observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StreamTelemetrySnapshot {
    /// Offset of the first non-empty raw chunk.
    pub first_chunk_at: Option<Duration>,
    /// Offset of the first non-empty visible answer delta.
    pub first_visible_output_at: Option<Duration>,
    /// Offset of the first non-empty reasoning delta.
    pub first_reasoning_output_at: Option<Duration>,
    /// Offset of the first tool name or non-empty tool-argument delta.
    pub first_tool_output_at: Option<Duration>,
    /// Offset of the chunk carrying the latest non-empty visible delta.
    pub last_visible_output_at: Option<Duration>,
    /// Offset of the first protocol-terminal frame, if one arrived.
    pub completed_at: Option<Duration>,
    /// Offset at which end-of-input was declared without protocol completion.
    pub truncated_at: Option<Duration>,
    /// Normalized reason from the first terminal frame that carried one.
    pub finish_reason: Option<StreamFinishReason>,
    /// Whether a provider explicitly declared the output incomplete.
    pub declared_incomplete: bool,
    /// Number of UTF-8 bytes in visible answer deltas.
    pub visible_output_bytes: u64,
    /// Number of Unicode scalar values in visible answer deltas.
    pub visible_output_chars: u64,
    /// Number of UTF-8 bytes in reasoning deltas.
    pub reasoning_output_bytes: u64,
    /// Number of Unicode scalar values in reasoning deltas.
    pub reasoning_output_chars: u64,
    /// Number of UTF-8 bytes in tool names and argument deltas.
    pub tool_output_bytes: u64,
    /// Number of Unicode scalar values in tool names and argument deltas.
    pub tool_output_chars: u64,
    /// Whether any incomplete line was dropped for exceeding the byte cap.
    pub oversized_line_dropped: bool,
    /// Why the visible decode window is valid or invalid.
    pub decode_window_validity: DecodeWindowValidity,
    /// Last visible offset minus first visible offset, only when valid.
    pub visible_decode_window: Option<Duration>,
}

impl StreamTelemetrySnapshot {
    /// Whether end-of-input arrived without a protocol-terminal frame.
    #[must_use]
    pub(crate) fn is_truncated(&self) -> bool {
        self.truncated_at.is_some()
    }

    /// Whether the visible decode-window measurement is valid.
    #[must_use]
    pub(crate) fn decode_window_is_valid(&self) -> bool {
        self.decode_window_validity == DecodeWindowValidity::Valid
    }
}

/// Bounded incremental classifier for one inbound completion stream.
///
/// Feed raw chunks in arrival order, then call [`Self::finish`] exactly once at
/// end-of-input. A protocol-terminal frame records completion immediately. If
/// no such frame exists, `finish` records truncation instead. Calling `feed`
/// after completion leaves the completion timestamp unchanged, but later
/// visible output still updates its count and last-output endpoint. Call
/// `finish` only after the final feed.
#[derive(Debug)]
pub(crate) struct StreamTelemetryScanner {
    dialect: StreamDialect,
    pending: Vec<u8>,
    dropping_oversized_line: bool,
    first_chunk_at: Option<Duration>,
    first_visible_output_at: Option<Duration>,
    first_reasoning_output_at: Option<Duration>,
    first_tool_output_at: Option<Duration>,
    last_visible_output_at: Option<Duration>,
    completed_at: Option<Duration>,
    truncated_at: Option<Duration>,
    finish_reason: Option<StreamFinishReason>,
    declared_incomplete: bool,
    visible_output_bytes: u64,
    visible_output_chars: u64,
    reasoning_output_bytes: u64,
    reasoning_output_chars: u64,
    tool_output_bytes: u64,
    tool_output_chars: u64,
    oversized_line_dropped: bool,
}

impl StreamTelemetryScanner {
    /// Creates a scanner for `dialect`, with no phases observed.
    #[must_use]
    pub(crate) fn new(dialect: StreamDialect) -> Self {
        Self {
            dialect,
            pending: Vec::new(),
            dropping_oversized_line: false,
            first_chunk_at: None,
            first_visible_output_at: None,
            first_reasoning_output_at: None,
            first_tool_output_at: None,
            last_visible_output_at: None,
            completed_at: None,
            truncated_at: None,
            finish_reason: None,
            declared_incomplete: false,
            visible_output_bytes: 0,
            visible_output_chars: 0,
            reasoning_output_bytes: 0,
            reasoning_output_chars: 0,
            tool_output_bytes: 0,
            tool_output_chars: 0,
            oversized_line_dropped: false,
        }
    }

    /// Consumes one raw chunk observed at `offset`.
    ///
    /// Empty chunks do not establish the first-chunk phase. Complete lines may
    /// contain multiple frames; a partial final line remains bounded until a
    /// later chunk or [`Self::finish`] supplies its ending.
    pub(crate) fn feed(&mut self, chunk: &[u8], offset: Duration) {
        if chunk.is_empty() {
            return;
        }
        self.first_chunk_at.get_or_insert(offset);

        let mut rest = chunk;
        while let Some(newline) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, remainder) = rest.split_at(newline);
            rest = &remainder[1..];
            if self.dropping_oversized_line {
                self.dropping_oversized_line = false;
                self.pending.clear();
                continue;
            }
            if self.pending.len().saturating_add(line.len()) > MAX_PENDING_LINE_BYTES {
                self.pending.clear();
                self.oversized_line_dropped = true;
                continue;
            }
            self.pending.extend_from_slice(line);
            let complete = std::mem::take(&mut self.pending);
            self.scan_line(&complete, offset);
            self.pending = complete;
            self.pending.clear();
        }

        if self.dropping_oversized_line {
            return;
        }
        if self.pending.len().saturating_add(rest.len()) > MAX_PENDING_LINE_BYTES {
            self.pending.clear();
            self.dropping_oversized_line = true;
            self.oversized_line_dropped = true;
            return;
        }
        self.pending.extend_from_slice(rest);
    }

    /// Declares end-of-input at `offset` and classifies an unterminated stream.
    ///
    /// A final line without a newline is scanned before truncation is decided.
    /// A clean terminal frame wins over EOF truncation. A provider-declared
    /// incomplete response is still protocol-complete and is not EOF-truncated.
    pub(crate) fn finish(&mut self, offset: Duration) {
        if self.truncated_at.is_some() {
            return;
        }
        if !self.dropping_oversized_line && !self.pending.is_empty() {
            let complete = std::mem::take(&mut self.pending);
            self.scan_line(&complete, offset);
            self.pending = complete;
            self.pending.clear();
        }
        self.dropping_oversized_line = false;
        self.pending.clear();
        if self.completed_at.is_none() {
            self.truncated_at.get_or_insert(offset);
        }
    }

    /// Returns a content-free snapshot of all phases observed so far.
    #[must_use]
    pub(crate) fn snapshot(&self) -> StreamTelemetrySnapshot {
        let decode_window_validity = decode_window_validity(
            self.visible_output_bytes,
            self.first_visible_output_at,
            self.last_visible_output_at,
        );
        let visible_decode_window = match (
            decode_window_validity,
            self.first_visible_output_at,
            self.last_visible_output_at,
        ) {
            (DecodeWindowValidity::Valid, Some(first), Some(last)) => last.checked_sub(first),
            _ => None,
        };
        StreamTelemetrySnapshot {
            first_chunk_at: self.first_chunk_at,
            first_visible_output_at: self.first_visible_output_at,
            first_reasoning_output_at: self.first_reasoning_output_at,
            first_tool_output_at: self.first_tool_output_at,
            last_visible_output_at: self.last_visible_output_at,
            completed_at: self.completed_at,
            truncated_at: self.truncated_at,
            finish_reason: self.finish_reason,
            declared_incomplete: self.declared_incomplete,
            visible_output_bytes: self.visible_output_bytes,
            visible_output_chars: self.visible_output_chars,
            reasoning_output_bytes: self.reasoning_output_bytes,
            reasoning_output_chars: self.reasoning_output_chars,
            tool_output_bytes: self.tool_output_bytes,
            tool_output_chars: self.tool_output_chars,
            oversized_line_dropped: self.oversized_line_dropped,
            decode_window_validity,
            visible_decode_window,
        }
    }

    fn scan_line(&mut self, line: &[u8], offset: Duration) {
        let line = trim_ascii(line);
        if line.is_empty() || is_sse_comment(line) {
            return;
        }
        match self.dialect {
            StreamDialect::Ollama => {
                if let Some(frame) = json_line(line) {
                    self.scan_ollama(&frame, offset);
                }
            }
            StreamDialect::OpenAiChat
            | StreamDialect::AnthropicMessages
            | StreamDialect::OpenAiResponses => {
                let Some(payload) = sse_data(line) else {
                    return;
                };
                let payload = trim_ascii(payload);
                if payload == b"[DONE]" {
                    self.completed_at.get_or_insert(offset);
                    return;
                }
                let Some(frame) = json_line(payload) else {
                    return;
                };
                match self.dialect {
                    StreamDialect::OpenAiChat => self.scan_openai_chat(&frame, offset),
                    StreamDialect::AnthropicMessages => self.scan_anthropic(&frame, offset),
                    StreamDialect::OpenAiResponses => self.scan_responses(&frame, offset),
                    StreamDialect::Ollama => {}
                }
            }
        }
    }

    fn scan_openai_chat(&mut self, frame: &Value, offset: Duration) {
        if let Some(choices) = frame.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    self.scan_openai_delta(delta, offset);
                }
                self.record_finish(choice.get("finish_reason"), offset);
            }
        }
        // Some providers put the terminal reason beside an empty choices
        // array rather than inside a choice.
        self.record_finish(frame.get("finish_reason"), offset);
        self.record_finish(frame.pointer("/delta/stop_reason"), offset);
    }

    fn record_finish(&mut self, reason: Option<&Value>, offset: Duration) {
        if !non_null(reason) {
            return;
        }
        self.completed_at.get_or_insert(offset);
        let reason = reason.and_then(Value::as_str).unwrap_or("unknown");
        self.finish_reason.get_or_insert(match reason {
            "stop" | "end_turn" | "stop_sequence" => StreamFinishReason::Stop,
            "length" | "max_tokens" | "max_output_tokens" => StreamFinishReason::Length,
            "tool_calls" | "tool_use" => StreamFinishReason::ToolCalls,
            "content_filter" | "refusal" => StreamFinishReason::ContentFilter,
            _ => StreamFinishReason::Other,
        });
        if matches!(
            self.finish_reason,
            Some(StreamFinishReason::Length | StreamFinishReason::ContentFilter)
        ) {
            self.declared_incomplete = true;
        }
    }

    fn scan_openai_delta(&mut self, delta: &Value, offset: Duration) {
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            self.record_visible(text, offset);
        }
        for field in ["reasoning_content", "reasoning"] {
            if let Some(text) = delta.get(field).and_then(Value::as_str) {
                self.record_reasoning(text, offset);
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                self.scan_openai_tool_call(call, offset);
            }
        }
        // Ollama-shaped deltas are accepted only on the Ollama dialect. This
        // keeps an unrelated provider's extension field out of chat telemetry.
    }

    fn scan_openai_tool_call(&mut self, call: &Value, offset: Duration) {
        if let Some(function) = call.get("function") {
            if let Some(name) = function.get("name").and_then(Value::as_str) {
                self.record_tool(name, offset);
            }
            if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                self.record_tool(arguments, offset);
            }
        }
        // A few OpenAI-compatible providers flatten name/arguments onto the
        // call. Count only string payload fields, never ids or indices.
        for field in ["name", "arguments"] {
            if let Some(text) = call.get(field).and_then(Value::as_str) {
                self.record_tool(text, offset);
            }
        }
    }

    fn scan_anthropic(&mut self, frame: &Value, offset: Duration) {
        match frame.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let block = frame.get("content_block").unwrap_or(&Value::Null);
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        if let Some(name) = block.get("name").and_then(Value::as_str) {
                            self.record_tool(name, offset);
                        }
                        if let Some(input) = block.get("input").and_then(Value::as_str) {
                            self.record_tool(input, offset);
                        }
                    }
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            self.record_visible(text, offset);
                        }
                    }
                    Some("thinking" | "reasoning") => {
                        for field in ["thinking", "text"] {
                            if let Some(text) = block.get(field).and_then(Value::as_str) {
                                self.record_reasoning(text, offset);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("content_block_delta") => {
                let delta = frame.get("delta").unwrap_or(&Value::Null);
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            self.record_visible(text, offset);
                        }
                    }
                    Some("thinking_delta" | "reasoning_delta") => {
                        for field in ["thinking", "text"] {
                            if let Some(text) = delta.get(field).and_then(Value::as_str) {
                                self.record_reasoning(text, offset);
                            }
                        }
                    }
                    Some("input_json_delta" | "tool_use_delta") => {
                        for field in ["partial_json", "input", "arguments"] {
                            if let Some(text) = delta.get(field).and_then(Value::as_str) {
                                self.record_tool(text, offset);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                self.record_finish(frame.pointer("/delta/stop_reason"), offset);
            }
            Some("message_stop") => {
                self.completed_at.get_or_insert(offset);
            }
            _ => {}
        }
    }

    fn scan_responses(&mut self, frame: &Value, offset: Duration) {
        match frame.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta") => {
                if let Some(text) = frame.get("delta").and_then(Value::as_str) {
                    self.record_visible(text, offset);
                }
            }
            Some("response.reasoning_text.delta" | "response.reasoning_summary_text.delta") => {
                for field in ["delta", "text"] {
                    if let Some(text) = frame.get(field).and_then(Value::as_str) {
                        self.record_reasoning(text, offset);
                    }
                }
                if let Some(part) = frame.get("part")
                    && let Some(text) = part.get("text").and_then(Value::as_str)
                {
                    self.record_reasoning(text, offset);
                }
            }
            Some("response.function_call_arguments.delta") => {
                if let Some(arguments) = frame.get("delta").and_then(Value::as_str) {
                    self.record_tool(arguments, offset);
                }
            }
            Some("response.output_item.added") => {
                // `added` opens an item and normally has empty payloads. Only
                // its function name is new output; arguments arrive as deltas.
                if let Some(item) = frame.get("item")
                    && matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("function_call" | "custom_tool_call")
                    )
                    && let Some(name) = item.get("name").and_then(Value::as_str)
                {
                    self.record_tool(name, offset);
                }
            }
            // `output_item.done` and terminal responses repeat cumulative
            // content. Counting those snapshots would double every delta.
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                self.completed_at.get_or_insert(offset);
                let event_type = frame.get("type").and_then(Value::as_str);
                let status = frame.pointer("/response/status").and_then(Value::as_str);
                let reason = frame
                    .pointer("/response/incomplete_details/reason")
                    .and_then(Value::as_str);
                self.finish_reason.get_or_insert_with(|| match reason {
                    Some("max_output_tokens") => StreamFinishReason::Length,
                    Some("content_filter") => StreamFinishReason::ContentFilter,
                    _ if event_type == Some("response.failed") => StreamFinishReason::Other,
                    _ => StreamFinishReason::Stop,
                });
                if event_type == Some("response.incomplete")
                    || event_type == Some("response.failed")
                    || status == Some("incomplete")
                {
                    self.declared_incomplete = true;
                }
            }
            _ => {}
        }
    }

    fn scan_ollama(&mut self, frame: &Value, offset: Duration) {
        if let Some(message) = frame.get("message") {
            if let Some(text) = message.get("content").and_then(Value::as_str) {
                self.record_visible(text, offset);
            }
            for field in ["thinking", "reasoning", "reasoning_content"] {
                if let Some(text) = message.get(field).and_then(Value::as_str) {
                    self.record_reasoning(text, offset);
                }
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    self.scan_ollama_tool_call(call, offset);
                }
            }
        }
        // Ollama's non-chat generate API puts output at the frame root.
        if frame.get("message").is_none() {
            if let Some(text) = frame.get("response").and_then(Value::as_str) {
                self.record_visible(text, offset);
            }
            if let Some(text) = frame.get("thinking").and_then(Value::as_str) {
                self.record_reasoning(text, offset);
            }
        }
        if frame.get("done").and_then(Value::as_bool) == Some(true) {
            self.completed_at.get_or_insert(offset);
            self.record_finish(frame.get("done_reason"), offset);
        }
    }

    fn scan_ollama_tool_call(&mut self, call: &Value, offset: Duration) {
        let Some(function) = call.get("function") else {
            return;
        };
        if let Some(name) = function.get("name").and_then(Value::as_str) {
            self.record_tool(name, offset);
        }
        match function.get("arguments") {
            Some(Value::String(arguments)) => self.record_tool(arguments, offset),
            // Ollama renders arguments as a JSON object, unlike OpenAI's
            // string. Its compact encoding is a byte count, not retained text.
            Some(arguments @ Value::Object(_)) => {
                if let Ok(encoded) = serde_json::to_string(arguments) {
                    self.record_tool(&encoded, offset);
                }
            }
            _ => {}
        }
    }

    fn record_visible(&mut self, text: &str, offset: Duration) {
        if text.is_empty() {
            return;
        }
        self.first_visible_output_at.get_or_insert(offset);
        self.last_visible_output_at = Some(offset);
        add_text_counts(
            text,
            &mut self.visible_output_bytes,
            &mut self.visible_output_chars,
        );
    }

    fn record_reasoning(&mut self, text: &str, offset: Duration) {
        if text.is_empty() {
            return;
        }
        self.first_reasoning_output_at.get_or_insert(offset);
        add_text_counts(
            text,
            &mut self.reasoning_output_bytes,
            &mut self.reasoning_output_chars,
        );
    }

    fn record_tool(&mut self, text: &str, offset: Duration) {
        if text.is_empty() {
            return;
        }
        self.first_tool_output_at.get_or_insert(offset);
        add_text_counts(
            text,
            &mut self.tool_output_bytes,
            &mut self.tool_output_chars,
        );
    }
}

fn decode_window_validity(
    visible_bytes: u64,
    first: Option<Duration>,
    last: Option<Duration>,
) -> DecodeWindowValidity {
    if visible_bytes == 0 {
        return DecodeWindowValidity::Invalid(DecodeWindowInvalidReason::NoVisibleOutput);
    }
    let (Some(first), Some(last)) = (first, last) else {
        return DecodeWindowValidity::Invalid(DecodeWindowInvalidReason::MissingLastVisibleOutput);
    };
    if last < first {
        return DecodeWindowValidity::Invalid(
            DecodeWindowInvalidReason::NonMonotonicVisibleEndpoints,
        );
    }
    DecodeWindowValidity::Valid
}

fn add_text_counts(text: &str, bytes: &mut u64, chars: &mut u64) {
    *bytes = bytes.saturating_add(text.len() as u64);
    *chars = chars.saturating_add(text.chars().count() as u64);
}

fn non_null(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn is_sse_comment(line: &[u8]) -> bool {
    line.first() == Some(&b':')
}

fn sse_data(line: &[u8]) -> Option<&[u8]> {
    const PREFIX: &[u8] = b"data:";
    (line.len() >= PREFIX.len() && line[..PREFIX.len()].eq_ignore_ascii_case(PREFIX))
        .then_some(&line[PREFIX.len()..])
}

fn json_line(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn openai(content: &str) -> String {
        format!("data: {{\"choices\":[{{\"delta\":{{\"content\":{content:?}}}}}]}}\n\n")
    }

    #[test]
    fn feed_should_record_first_chunk_when_bytes_arrive() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(b": keepalive\n\n", at(10));
        assert_eq!(scanner.snapshot().first_chunk_at, Some(at(10)));
    }

    #[test]
    fn feed_should_ignore_empty_chunk_for_first_chunk_phase() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(b"", at(10));
        assert_eq!(scanner.snapshot().first_chunk_at, None);
    }

    #[test]
    fn feed_should_classify_visible_reasoning_and_tool_phases_independently() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            at(20),
        );
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"lookup\",\"arguments\":\"{}\"}}]}}]}\n\n",
            at(30),
        );
        scanner.feed(openai("answer").as_bytes(), at(40));
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.first_reasoning_output_at,
                snapshot.first_tool_output_at,
                snapshot.first_visible_output_at
            ),
            (Some(at(20)), Some(at(30)), Some(at(40)))
        );
    }

    #[test]
    fn feed_should_count_visible_bytes_and_chars_separately() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("A🦀").as_bytes(), at(1));
        let snapshot = scanner.snapshot();
        assert_eq!(
            (snapshot.visible_output_bytes, snapshot.visible_output_chars),
            (5, 2)
        );
    }

    #[test]
    fn feed_should_not_count_empty_or_metadata_deltas_as_output() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"reasoning\":\"\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"total_tokens\":3}}\n\n",
            at(1),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.visible_output_bytes,
                snapshot.reasoning_output_bytes,
                snapshot.tool_output_bytes,
                snapshot.completed_at
            ),
            (0, 0, 0, None)
        );
    }

    #[test]
    fn feed_should_count_reasoning_and_tool_chars_separately() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"\\uD83E\\uDD14\",\"tool_calls\":[{\"function\":{\"arguments\":\"\\uD83E\\uDD80\"}}]}}]}\n\n",
            at(1),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.reasoning_output_bytes,
                snapshot.reasoning_output_chars,
                snapshot.tool_output_bytes,
                snapshot.tool_output_chars
            ),
            (4, 1, 4, 1)
        );
    }

    #[test]
    fn feed_should_resync_frames_split_across_chunks() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        let frame = openai("split");
        let (first, second) = frame.split_at(17);
        scanner.feed(first.as_bytes(), at(1));
        scanner.feed(second.as_bytes(), at(2));
        assert_eq!(scanner.snapshot().visible_output_bytes, 5);
    }

    #[test]
    fn feed_should_scan_multiple_frames_in_one_chunk() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        let frames = format!("{}{}", openai("one"), openai("two"));
        scanner.feed(frames.as_bytes(), at(1));
        assert_eq!(scanner.snapshot().visible_output_bytes, 6);
    }

    #[test]
    fn feed_should_accept_crlf_and_case_insensitive_data_prefix() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"Data: {\"choices\":[{\"delta\":{\"content\":\"crlf\"}}]}\r\n\r\n",
            at(1),
        );
        assert_eq!(scanner.snapshot().visible_output_bytes, 4);
    }

    #[test]
    fn feed_should_ignore_keepalives_and_event_metadata() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(b": ping\n\nevent: message\nid: 7\n\n", at(1));
        assert_eq!(scanner.snapshot().visible_output_bytes, 0);
    }

    #[test]
    fn feed_should_complete_on_done_sentinel() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(b"data: [DONE]\n\n", at(9));
        assert_eq!(scanner.snapshot().completed_at, Some(at(9)));
    }

    #[test]
    fn feed_should_complete_on_finish_reason_without_done() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            at(9),
        );
        assert_eq!(scanner.snapshot().completed_at, Some(at(9)));
    }

    #[test]
    fn feed_should_record_normalized_length_finish_reason() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            b"data: {\"choices\":[],\"finish_reason\":\"length\"}\n\n",
            at(9),
        );
        assert_eq!(
            scanner.snapshot().finish_reason,
            Some(StreamFinishReason::Length)
        );
    }

    #[test]
    fn feed_should_complete_ollama_done_without_a_reason() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::Ollama);
        scanner.feed(b"{\"message\":{\"content\":\"\"}}\n", at(8));
        scanner.feed(b"{\"done\":true}\n", at(9));
        assert_eq!(scanner.snapshot().completed_at, Some(at(9)));
    }

    #[test]
    fn finish_should_not_mark_protocol_completed_stream_truncated() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("done").as_bytes(), at(1));
        scanner.feed(b"data: [DONE]\n\n", at(2));
        scanner.finish(at(3));
        assert_eq!(scanner.snapshot().truncated_at, None);
    }

    #[test]
    fn finish_should_mark_unterminated_stream_truncated() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("partial").as_bytes(), at(1));
        scanner.finish(at(8));
        assert_eq!(scanner.snapshot().truncated_at, Some(at(8)));
    }

    #[test]
    fn finish_should_scan_final_line_without_newline() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(
            br#"data: {"choices":[{"delta":{"content":"tail"}}]}"#,
            at(1),
        );
        scanner.finish(at(2));
        assert_eq!(scanner.snapshot().visible_output_bytes, 4);
    }

    #[test]
    fn snapshot_should_compute_decode_window_from_visible_endpoints() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("a").as_bytes(), at(10));
        scanner.feed(
            b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"between\"}}]}\n\n",
            at(15),
        );
        scanner.feed(openai("b").as_bytes(), at(25));
        assert_eq!(scanner.snapshot().visible_decode_window, Some(at(15)));
    }

    #[test]
    fn snapshot_should_reject_decode_window_without_visible_output() {
        let scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        assert_eq!(
            scanner.snapshot().decode_window_validity,
            DecodeWindowValidity::Invalid(DecodeWindowInvalidReason::NoVisibleOutput)
        );
    }

    #[test]
    fn snapshot_should_expose_decode_window_validity_helper() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("visible").as_bytes(), at(1));
        assert!(scanner.snapshot().decode_window_is_valid());
    }

    #[test]
    fn snapshot_should_expose_truncation_helper() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.finish(at(1));
        assert!(scanner.snapshot().is_truncated());
    }

    #[test]
    fn snapshot_should_reject_decode_window_when_offsets_regress() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(openai("a").as_bytes(), at(20));
        scanner.feed(openai("b").as_bytes(), at(10));
        assert_eq!(
            scanner.snapshot().decode_window_validity,
            DecodeWindowValidity::Invalid(DecodeWindowInvalidReason::NonMonotonicVisibleEndpoints)
        );
    }

    #[test]
    fn feed_should_drop_oversized_line_and_resync_at_next_newline() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(&vec![b'x'; MAX_PENDING_LINE_BYTES + 1], at(1));
        scanner.feed(b"\n", at(2));
        scanner.feed(openai("after").as_bytes(), at(3));
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.oversized_line_dropped,
                snapshot.visible_output_bytes
            ),
            (true, 5)
        );
    }

    #[test]
    fn feed_should_not_grow_pending_buffer_beyond_cap() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(&vec![b'x'; MAX_PENDING_LINE_BYTES * 3], at(1));
        assert!(scanner.pending.len() <= MAX_PENDING_LINE_BYTES);
    }

    #[test]
    fn finish_should_drop_oversized_pending_line_and_mark_truncated() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiChat);
        scanner.feed(&vec![b'x'; MAX_PENDING_LINE_BYTES + 1], at(1));
        scanner.finish(at(2));
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.oversized_line_dropped,
                snapshot.visible_output_bytes,
                snapshot.truncated_at
            ),
            (true, 0, Some(at(2)))
        );
    }

    #[test]
    fn feed_should_classify_anthropic_text_thinking_and_tool_deltas() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::AnthropicMessages);
        scanner.feed(
            b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"name\":\"lookup\"}}\n\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"answer\"}}\n\n",
            at(4),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.tool_output_bytes,
                snapshot.reasoning_output_bytes,
                snapshot.visible_output_bytes
            ),
            (8, 3, 6)
        );
    }

    #[test]
    fn feed_should_complete_anthropic_on_message_stop() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::AnthropicMessages);
        scanner.feed(b"data: {\"type\":\"message_stop\"}\n\n", at(7));
        assert_eq!(scanner.snapshot().completed_at, Some(at(7)));
    }

    #[test]
    fn feed_should_mark_anthropic_max_tokens_as_declared_incomplete() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::AnthropicMessages);
        scanner.feed(
            b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\n",
            at(7),
        );
        assert!(scanner.snapshot().declared_incomplete);
    }

    #[test]
    fn feed_should_classify_responses_output_reasoning_and_tool_deltas() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiResponses);
        scanner.feed(
            b"data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"think\"}\n\ndata: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{}\"}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"answer\"}\n\n",
            at(4),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.reasoning_output_bytes,
                snapshot.tool_output_bytes,
                snapshot.visible_output_bytes
            ),
            (5, 2, 6)
        );
    }

    #[test]
    fn feed_should_not_double_count_responses_cumulative_item_snapshots() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiResponses);
        scanner.feed(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"answer\"}\n\ndata: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"answer\"}]}}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"answer\"}]}]}}\n\n",
            at(4),
        );
        assert_eq!(scanner.snapshot().visible_output_bytes, 6);
    }

    #[test]
    fn feed_should_record_responses_tool_name_when_item_opens() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiResponses);
        scanner.feed(
            b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"name\":\"lookup\",\"arguments\":\"\"}}\n\n",
            at(4),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (snapshot.first_tool_output_at, snapshot.tool_output_bytes),
            (Some(at(4)), 6)
        );
    }

    #[test]
    fn feed_should_mark_responses_incomplete_without_eof_truncation() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::OpenAiResponses);
        scanner.feed(
            b"data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\"}}\n\n",
            at(7),
        );
        scanner.finish(at(8));
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.declared_incomplete,
                snapshot.completed_at,
                snapshot.truncated_at
            ),
            (true, Some(at(7)), None)
        );
    }

    #[test]
    fn feed_should_classify_ollama_ndjson_output_and_done() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::Ollama);
        scanner.feed(
            b"{\"message\":{\"role\":\"assistant\",\"thinking\":\"hmm\",\"content\":\"answer\",\"tool_calls\":[{\"function\":{\"name\":\"lookup\",\"arguments\":{}}}]}}\r\n{\"message\":{\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\r\n",
            at(4),
        );
        let snapshot = scanner.snapshot();
        assert_eq!(
            (
                snapshot.reasoning_output_bytes,
                snapshot.visible_output_bytes,
                snapshot.tool_output_bytes,
                snapshot.completed_at
            ),
            (3, 6, 8, Some(at(4)))
        );
    }

    #[test]
    fn feed_should_mark_ollama_length_done_as_declared_incomplete() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::Ollama);
        scanner.feed(
            b"{\"message\":{\"content\":\"partial\"},\"done\":true,\"done_reason\":\"length\"}\n",
            at(4),
        );
        assert!(scanner.snapshot().declared_incomplete);
    }

    #[test]
    fn feed_should_support_ollama_generate_response_frames() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::Ollama);
        scanner.feed(b"{\"response\":\"generated\",\"done\":false}\n", at(4));
        assert_eq!(scanner.snapshot().visible_output_bytes, 9);
    }

    #[test]
    fn feed_should_resync_ollama_frame_split_across_chunks() {
        let mut scanner = StreamTelemetryScanner::new(StreamDialect::Ollama);
        scanner.feed(b"{\"message\":{\"content\":\"sp", at(1));
        scanner.feed(b"lit\"}}\n", at(2));
        assert_eq!(scanner.snapshot().visible_output_bytes, 5);
    }
}
