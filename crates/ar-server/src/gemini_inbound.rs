//! `POST /v1beta/models/{model}:{action}` — native Gemini inbound.
//!
//! One wildcard route serves both Gemini methods because the action is a
//! literal suffix on the model segment, not a path segment of its own: axum
//! matches whole segments, so `/v1beta/models/{model}:generateContent` is not
//! expressible and `/v1beta/models/{*rest}` is the mount. [`split_action`]
//! then reads the pair back the way the Google API spells it — everything
//! before the **last** `:` is the model id (which may itself contain `/`,
//! `-` and `.`, and may carry a redundant `models/` prefix), everything after
//! it is the action.
//!
//! | action | stream | client reads |
//! |---|---|---|
//! | `generateContent` | no | one `GenerateContentResponse` JSON body |
//! | `streamGenerateContent` | yes | `text/event-stream`, `data: <GenerateContentResponse>\n\n` |
//!
//! `?alt=sse` is accepted and ignored on the stream action: SSE is the only
//! stream encoding the Gemini API defines, so the query parameter changes
//! nothing a correct client can observe. Any other action — including a path
//! with no `:` at all — is a Gemini-shaped 404, because the *route* does not
//! exist rather than the request being malformed.
//!
//! Everything after the path parse is the shared [`crate::routes`] pipeline:
//! the same fail-closed `authorize` gate (Bearer or `x-goog-api-key`, never
//! `?key=`), the same `x-ar-session` bound, the same CORS and error scrub
//! layers, and the same `Dialect::Gemini` re-framing every other dialect
//! gets. The only thing this module owns is the path split and the error
//! envelope, which is Google's `{"error":{"code","message","status"}}` rather
//! than the OpenAI one the rest of the pipeline speaks.

use axum::{
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};

use crate::routes::{self, Dialect};
use crate::translate::to_canonical_for_gemini;
use crate::AppState;

/// The path prefix the wildcard route is mounted under.
const PREFIX: &str = "/v1beta/models/";

/// `POST /v1beta/models/{*rest}` — both Gemini methods on one handler.
///
/// The wildcard is the whole path after `models/`; [`split_action`] decides
/// whether it names a method this server serves. `handle_chat` owns
/// everything else, so auth, session, guard, route, cache and accounting are
/// the same code every dialect runs.
pub async fn models(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    trace: Option<axum::Extension<crate::app::RequestTraceId>>,
    body: Bytes,
) -> Response {
    routes::handle_chat(
        &state,
        &headers,
        uri.path(),
        body,
        Dialect::Gemini,
        routes::trace_id(trace),
    )
    .await
}

/// The `(model, stream)` a `/v1beta/models/` path names, or the Gemini-shaped
/// refusal it earns instead.
///
/// Split once from the right on `:`: the action is a single token Google
/// defines, so a model id containing `:` cannot exist on this wire and the
/// last colon is unambiguous. A leading `models/` on the id is the SDK's own
/// spelling of the same resource and is stripped — `models/gemini-2.5-flash`
/// and `gemini-2.5-flash` name one model.
fn split_action(path: &str) -> Result<(String, bool), (StatusCode, &'static str)> {
    let Some(rest) = path.strip_prefix(PREFIX) else {
        return Err((
            StatusCode::NOT_FOUND,
            "the path is not /v1beta/models/{model}:{action}",
        ));
    };
    let Some((model, action)) = rest.rsplit_once(':') else {
        return Err((
            StatusCode::NOT_FOUND,
            "the path names no action; expected :generateContent or :streamGenerateContent",
        ));
    };
    let stream = match action {
        "generateContent" => false,
        // `?alt=sse` is the only query the real API defines for this method
        // and SSE is the only encoding it has, so the suffix alone decides.
        "streamGenerateContent" => true,
        _ => {
            return Err((
                StatusCode::NOT_FOUND,
                "unknown action; expected :generateContent or :streamGenerateContent",
            ));
        }
    };
    let model = model.strip_prefix("models/").unwrap_or(model);
    if model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "the path names an empty model id",
        ));
    }
    Ok((model.to_owned(), stream))
}

/// The canonical request for one `/v1beta` call, or the refusal to send as
/// `(status, message)` for the caller to render in Google's envelope.
///
/// Called from [`routes::handle_chat_inner`] in place of
/// `to_canonical_for_route`, because the model and the stream flag live in
/// the path rather than the body — the four fixed routes can name their
/// dialect selector as a constant; this one cannot. The error is a small
/// pair rather than a built `Response` so the `Result` stays cheap.
pub(crate) fn canonical_for(
    path: &str,
    body: &[u8],
) -> Result<ar_route::CanonicalRequest, (StatusCode, String)> {
    let (model, stream) = match split_action(path) {
        Ok(pair) => pair,
        Err((status, reason)) => return Err((status, reason.to_owned())),
    };
    to_canonical_for_gemini(&model, stream, body)
        .map_err(|reason| (StatusCode::BAD_REQUEST, reason))
}

/// Google's error envelope: `{"error":{"code":<int>,"message","status"}}`.
///
/// `code` is the HTTP status as an integer and `status` its canonical reason
/// — the pair the Gemini SDKs branch on. The message is always
/// router-authored, same rule as the OpenAI envelope: an upstream body never
/// reaches a client through this path.
pub(crate) fn gemini_error(status: StatusCode, message: &str) -> Response {
    use axum::response::IntoResponse;
    use axum::Json;

    let mut resp = Json(serde_json::json!({
        "error": {
            "code": status.as_u16(),
            "message": message,
            "status": gemini_status(status),
        }
    }))
    .into_response();
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        axum::http::HeaderName::from_static(routes::DECISION_HEADER),
        axum::http::HeaderValue::from_static("strategy=none"),
    );
    resp
}

/// The `status` spelling Google's error envelope uses — `NOT_FOUND`, not the
/// HTTP reason phrase `canonical_reason` would give.
fn gemini_status(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "INVALID_ARGUMENT",
        StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
        StatusCode::FORBIDDEN => "PERMISSION_DENIED",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
        StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
        s if s.is_server_error() => "INTERNAL",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `split_action`'s refusal as a status, so assertions never need to
    /// render a `Response`.
    fn status_of(path: &str) -> StatusCode {
        split_action(path).err().map_or(StatusCode::OK, |(status, _)| status)
    }

    #[test]
    fn reads_model_and_action_from_the_last_colon() {
        let (model, stream) = split_action("/v1beta/models/gemini-2.5-flash:generateContent")
            .expect("generateContent splits");
        assert_eq!((model.as_str(), stream), ("gemini-2.5-flash", false));

        // `uri.path()` never carries the query, so `?alt=sse` cannot reach the
        // split — the action is exactly the suffix.
        let (model, stream) =
            split_action("/v1beta/models/gemini-2.5-flash:streamGenerateContent")
                .expect("streamGenerateContent splits");
        assert_eq!((model.as_str(), stream), ("gemini-2.5-flash", true));
    }

    #[test]
    fn keeps_slashes_dashes_and_dots_inside_the_model() {
        let (model, _) = split_action("/v1beta/models/auto/free:generateContent")
            .expect("a combo alias splits");
        assert_eq!(model, "auto/free");

        let (model, _) = split_action("/v1beta/models/models/gemini-2.5-flash:generateContent")
            .expect("a models/ prefix splits");
        assert_eq!(model, "gemini-2.5-flash");
    }

    #[test]
    fn refuses_an_unknown_action_with_a_gemini_404() {
        assert_eq!(
            status_of("/v1beta/models/gemini-2.5-flash:bogusAction"),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn refuses_a_missing_colon_and_an_empty_model() {
        assert_eq!(
            status_of("/v1beta/models/gemini-2.5-flash"),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status_of("/v1beta/models/:generateContent"),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn canonical_for_lifts_the_model_off_the_path() {
        let body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
        let canonical = canonical_for("/v1beta/models/gemini-x:streamGenerateContent", body)
            .expect("canonical request");
        assert_eq!(canonical.model.as_ref(), "gemini-x");
        assert!(canonical.stream);
    }
}
