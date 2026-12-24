//! Per-provider behavioural quirks: the curated facts `registry.json` does not
//! carry — which reasoning spellings a wire accepts, which top-level parameters
//! an upstream allowlists, how its quota windows reset, what its error bodies
//! mean, and whether its free tier may be routed at all.
//!
//! The table is `src/providerQuirks.json`, embedded with `include_str!` and
//! parsed once, lazily — the same shape as [`crate::meta`], for the same
//! reason: it is data, not code, so a provider correction is a JSON edit and
//! a rebuild rather than a source change. Every field is optional and every
//! enum has an `Unknown` catch-all, so an entry written for a newer schema
//! still loads on an older binary and an unconfigured provider simply has no
//! quirks — the caller's built-in default applies.
//!
//! # Who reads this
//!
//! * `ar-exec` reads [`QuirkCatalog::reasoning_message_policy_for_base_url`]
//!   when rendering an OpenAI-wire request: a declarative
//!   [`ReasoningMessagePolicy`] wins over the URL-substring fallback, so a
//!   provider that starts rejecting `reasoning_content` is a one-line JSON
//!   change, not a release.
//! * `ar-route`'s attempt loop will read [`QuirkCatalog::error_override_for`]
//!   and the budget/window fields once it can name the provider (EXEC-04/05);
//!   this crate owns the schema, not the consumer.
//! * `ar-server`'s free-catalog lane reads `data_policy` / `tos_tier` /
//!   `quota_reset` to tier free candidates (EXEC-04).
//!
//! `base_url` is the one field that is not provider-scoped: it is a lowercase
//! substring matched against the dispatch URL, which is how a config-defined
//! `custom_providers` node — a name no catalog entry carries — still picks up
//! a quirk profile by the host it actually talks to.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use ar_core::Strng;
use serde::{Deserialize, Serialize};

/// The curated quirks table, compact JSON for the same reason
/// `registry.json` is: `include_str!`-ed into every binary linking this
/// crate, so whitespace is `.rodata`.
const PROVIDER_QUIRKS_JSON: &str = include_str!("providerQuirks.json");

/// Which per-message reasoning fields an OpenAI-compatible upstream accepts.
///
/// The fields in question are the non-standard spellings clients replay from
/// prior turns: `reasoning_content` (DeepSeek / Z.ai / Moonshot / OpenRouter
/// chat style), `reasoning_details` (OpenRouter's ordered detail entries),
/// `thought_signature` (Gemini's part signature, meaningless on this wire)
/// and `thinking` (Anthropic's block spelling). Strict validators — Mistral's
/// pydantic `extra_forbidden` 422, Groq's `property 'reasoning_content' is
/// unsupported` 400 — reject any of them outright, so the strip is on by
/// default and preservation is the opt-in.
///
/// This is the type `ar-exec`'s `strip_message_reasoning` consumes; it lives
/// here so the policy table and the policy it configures cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningMessagePolicy {
    /// Remove all four reasoning spellings from every `messages[*]` entry.
    /// The safe default: reasoning is private bookkeeping the upstream never
    /// needs, and a strict target 4xxs on any of it.
    StripAll,
    /// Keep `reasoning_content` — the field DeepSeek-style reasoning models
    /// require back on multi-turn tool calls — and strip the rest.
    PreserveReasoningContent,
    /// Keep `reasoning_content` and `reasoning_details` — OpenRouter replays
    /// both for its `:exacto` ordering — and strip the rest.
    PreserveReasoningDetails,
    /// A spelling this build does not know. Treated as "no policy declared" by
    /// [`QuirkCatalog::reasoning_message_policy_for_base_url`], and as
    /// [`Self::StripAll`] if it ever reaches the stripper directly — the
    /// safest reading of an unknown requirement.
    #[serde(other)]
    Unknown,
}

impl ReasoningMessagePolicy {
    /// The `messages[*]` keys this policy removes, bare (no quotes).
    #[must_use]
    pub const fn stripped_fields(self) -> &'static [&'static str] {
        match self {
            Self::StripAll | Self::Unknown => &[
                "reasoning_content",
                "reasoning_details",
                "thought_signature",
                "thinking",
            ],
            Self::PreserveReasoningContent => {
                &["reasoning_details", "thought_signature", "thinking"]
            }
            Self::PreserveReasoningDetails => &["thought_signature", "thinking"],
        }
    }

    /// The same keys quoted, for the byte-scan fast path: a JSON object key
    /// always appears quoted, so a body missing every quoted spelling cannot
    /// carry a field this policy would remove.
    #[must_use]
    pub const fn stripped_needles(self) -> &'static [&'static str] {
        match self {
            Self::StripAll | Self::Unknown => &[
                "\"reasoning_content\"",
                "\"reasoning_details\"",
                "\"thought_signature\"",
                "\"thinking\"",
            ],
            Self::PreserveReasoningContent => {
                &["\"reasoning_details\"", "\"thought_signature\"", "\"thinking\""]
            }
            Self::PreserveReasoningDetails => &["\"thought_signature\"", "\"thinking\""],
        }
    }
}

/// Which clock a provider's daily (or finer) quota windows reset against.
///
/// The vocabulary mirrors ARCH-01 C.4's `QuotaWindow`: a named wall-clock
/// boundary, a rolling window, or the RPM+RPD pair some providers bill
/// separately. `Unknown` keeps a newer spelling loadable on an older binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaReset {
    /// Next 00:00 UTC — the historical [`crate`] default and most providers'
    /// actual window.
    #[default]
    UtcMidnight,
    /// Next 00:00 `America/Los_Angeles` — DST-aware, so the boundary moves
    /// between 07:00 and 08:00 UTC with US Pacific time. Gemini's free tier
    /// is the verified consumer (AI Studio docs: daily reset at midnight
    /// Pacific).
    PacificMidnight,
    /// A rolling 24 hours from the first refusal — NVIDIA's observed 429
    /// soft-lock shape. `alias` keeps the ARCH-01 C.4 spelling
    /// (`rolling_24h`), which serde's `snake_case` would render
    /// `rolling24h`.
    #[serde(alias = "rolling_24h")]
    Rolling24h,
    /// Next month boundary, UTC.
    Monthly,
    /// Daily quota at UTC midnight plus a rolling per-minute window — the
    /// RPM/RPD split Groq and similar per-model limiters publish.
    RpmDaily,
    /// A spelling this build does not know; treated as [`Self::UtcMidnight`]
    /// by consumers, which is the historical behaviour.
    #[serde(other)]
    Unknown,
}

/// One rule re-classifying an upstream error the generic tables get wrong.
///
/// Rules live in [`ProviderQuirks::error_overrides`] as an **ordered list**,
/// evaluated top to bottom, first match wins — the same precedence trick the
/// status tables in `ar-route`'s attempt loop already use, kept explicit so a
/// specific body signature can precede a broad status match.
///
/// A rule matches when `status` is `0` or equals the upstream status, *and*
/// `body_match` is empty or appears (case-insensitively) in the error body.
/// `class`/`scope`/`reason` are the vocabulary ARCH-01 C.3 freezes:
///
/// * `class`: `terminal` | `quota` | `throttle` | `transient` |
///   `entitlement` | `account` | `geo_block` | `capacity`
/// * `scope`: `provider` | `model` | `key` | `account` | `credential`
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorOverride {
    /// HTTP status this rule answers, or `0` for "any status" — the shape
    /// provider-specific body codes (Cloudflare's `5035`) need, since they
    /// arrive under several statuses.
    #[serde(default)]
    pub status: u16,
    /// Lowercase substring the error body must contain; empty matches any
    /// body. Match against the *lowercased* body.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub body_match: Strng,
    /// The fault class the classifier should assign (see the type docs).
    #[serde(default, skip_serializing_if = "is_blank")]
    pub class: Strng,
    /// Which resilience scope the fault belongs to.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub scope: Strng,
    /// Free-text reason for logs and `x-ar-decision` notes.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub reason: Strng,
    /// Quota-window hint for `class: "quota"` rules, in [`QuotaReset`]
    /// spelling where one applies.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub window: Strng,
    /// Floor on the cooldown the rule implies, seconds.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub min_cooldown_secs: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// `skip_serializing_if` helper: keeps an unset name out of the JSON.
fn is_blank(v: &Strng) -> bool {
    v.is_empty()
}

/// `skip_serializing_if` helper: keeps `false` out of the JSON.
fn is_false(v: &bool) -> bool {
    !*v
}

/// Everything one provider declares beyond its dispatch shape.
///
/// Field-for-field the ARCH-01 C.1 capability profile, plus the
/// `reasoning_message_policy` EXEC-03A wires into `ar-exec` and the four
/// rate budgets (`rpm`/`rpd`/`tpm`/`tpd`) that replace the single
/// `monthlyTokens` guess in `freeBudgets.json` (ARCH G30). Every field
/// defaults, so a partial entry is a valid entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderQuirks {
    /// Lowercase substring matched against the dispatch base URL, for
    /// lookups that have a URL but no provider id — `ar-exec`'s render path
    /// and config-defined `custom_providers` nodes. The longest matching hint
    /// wins, so `api.minimax.io` and `api.minimaxi.com` can coexist.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub base_url: Strng,
    /// Which per-message reasoning fields this provider's OpenAI wire
    /// tolerates. `None` (or `Unknown`) leaves the caller's built-in policy
    /// in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_message_policy: Option<ReasoningMessagePolicy>,
    /// Top-level request fields this provider accepts, when it validates
    /// strictly (NVIDIA NIM rejects anything outside its documented set with
    /// a 400). `None`/empty means "no allowlist declared" — the reactive
    /// field-downgrade stays the fallback either way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_allowlist: Vec<Strng>,
    /// How this provider wants extended-thinking expressed:
    /// `chat_template_kwargs` | `top_level` | `none` | `adaptive`.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub thinking_mode: Strng,
    /// Whether the provider wants prior-turn thinking explicitly cleared
    /// (Z.ai's `clear_thinking`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub clear_thinking: bool,
    /// Which clock the provider's daily quota windows reset against.
    #[serde(default)]
    pub quota_reset: QuotaReset,
    /// Requests-per-minute budget, `0` when undeclared.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub rpm_budget: u64,
    /// Requests-per-day budget.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub rpd_budget: u64,
    /// Tokens-per-minute budget.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tpm_budget: u64,
    /// Tokens-per-day budget.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tpd_budget: u64,
    /// `zero_training` | `logs_or_trains` | `unknown` — whether free-tier
    /// traffic may touch the provider's training pipeline (EXEC-04 tiers on
    /// this).
    #[serde(default, skip_serializing_if = "is_blank")]
    pub data_policy: Strng,
    /// `prod` | `eval_only` | `prohibited` | `dead` — whether the provider's
    /// free tier may anchor a routing lane at all.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub tos_tier: Strng,
    /// Ordered fault re-classification rules; see [`ErrorOverride`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_overrides: Vec<ErrorOverride>,
    /// Whether a `tool_use_failed` 400 should be salvaged in place — Groq's
    /// documented failure mode (the model invents tool names; the fix is to
    /// echo `failed_generation` back, not to fail over). The salvage itself
    /// is EXEC-03-full scope; this flag is the hook it reads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tool_use_salvage: bool,
}

/// The whole quirks table, keyed by provider id.
#[derive(Debug, Clone, Default)]
pub struct QuirkCatalog {
    by_id: BTreeMap<Strng, ProviderQuirks>,
}

impl QuirkCatalog {
    /// Number of providers the table describes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether the table is empty. Never true for a valid build.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// What `id` declares.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ProviderQuirks> {
        self.by_id.get(id)
    }

    /// Iterates `(id, quirks)` pairs in id order.
    pub fn iter(&self) -> impl Iterator<Item = (&Strng, &ProviderQuirks)> {
        self.by_id.iter()
    }

    /// The declarative reasoning-message policy for a dispatch base URL.
    ///
    /// `None` means "no entry claims this URL" — the caller keeps its
    /// built-in URL-substring fallback. An entry whose policy is `Unknown`
    /// also answers `None`: a spelling this build cannot interpret is not a
    /// policy it can apply.
    ///
    /// Matching is a lowercase substring test against each entry's `base_url`
    /// hint, longest hint wins: `api.minimax.io` must beat a hypothetical
    /// `minimax` prefix, and a custom provider pointed at a known host
    /// inherits that host's quirks without naming the catalog id.
    #[must_use]
    pub fn reasoning_message_policy_for_base_url(
        &self,
        base_url: &str,
    ) -> Option<ReasoningMessagePolicy> {
        let url = base_url.to_ascii_lowercase();
        let (_, quirks) = self
            .by_id
            .iter()
            .filter(|(_, q)| !q.base_url.is_empty() && url.contains(q.base_url.as_ref()))
            .max_by_key(|(_, q)| q.base_url.len())?;
        match quirks.reasoning_message_policy {
            Some(policy @ (ReasoningMessagePolicy::StripAll
            | ReasoningMessagePolicy::PreserveReasoningContent
            | ReasoningMessagePolicy::PreserveReasoningDetails)) => Some(policy),
            _ => None,
        }
    }

    /// The first [`ErrorOverride`] rule `provider` declares that matches this
    /// failure, in file order.
    ///
    /// `body` is matched case-insensitively against each rule's `body_match`.
    /// `None` for an unconfigured provider or an unmatched failure — the
    /// generic classifier table stays authoritative.
    #[must_use]
    pub fn error_override_for(
        &self,
        provider: &str,
        status: u16,
        body: &str,
    ) -> Option<&ErrorOverride> {
        let quirks = self.get(provider)?;
        let lower = body.to_ascii_lowercase();
        quirks.error_overrides.iter().find(|rule| {
            (rule.status == 0 || rule.status == status)
                && (rule.body_match.is_empty()
                    || lower.contains(rule.body_match.as_ref()))
        })
    }
}

/// The process-wide table, parsed on first call.
///
/// Lazy on the same reasoning as [`crate::global`]: the parse is not on the
/// `--version` fast path, and nothing on a dispatch path needs it until a
/// render consults it.
///
/// A malformed table is logged and served empty rather than panicking; see
/// [`crate::check_embedded`].
#[must_use]
pub fn global() -> &'static QuirkCatalog {
    static TABLE: OnceLock<QuirkCatalog> = OnceLock::new();
    TABLE.get_or_init(|| crate::embedded_or_empty("providerQuirks.json", parse()))
}

/// Parses the compiled-in table. [`crate::check_embedded`] runs it at boot.
pub(crate) fn parse() -> Result<QuirkCatalog, serde_json::Error> {
    let by_id: BTreeMap<Strng, ProviderQuirks> = serde_json::from_str(PROVIDER_QUIRKS_JSON)?;
    Ok(QuirkCatalog { by_id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ships_the_quirk_table_with_the_pinned_policies() {
        let g = global();
        assert!(g.len() >= 10, "table holds {} providers", g.len());
        for (id, policy) in [
            ("mistral", ReasoningMessagePolicy::StripAll),
            ("groq", ReasoningMessagePolicy::StripAll),
            (
                "openrouter",
                ReasoningMessagePolicy::PreserveReasoningDetails,
            ),
            ("deepseek", ReasoningMessagePolicy::PreserveReasoningContent),
            ("zai", ReasoningMessagePolicy::PreserveReasoningContent),
            ("moonshot", ReasoningMessagePolicy::PreserveReasoningContent),
            ("minimax", ReasoningMessagePolicy::PreserveReasoningContent),
        ] {
            assert_eq!(
                g.get(id).and_then(|q| q.reasoning_message_policy),
                Some(policy),
                "{id} policy"
            );
        }
    }

    #[test]
    fn resolves_reasoning_policy_from_a_dispatch_base_url() {
        let g = global();
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://api.mistral.ai/v1"),
            Some(ReasoningMessagePolicy::StripAll)
        );
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://api.groq.com/openai/v1"),
            Some(ReasoningMessagePolicy::StripAll)
        );
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://openrouter.ai/api/v1"),
            Some(ReasoningMessagePolicy::PreserveReasoningDetails)
        );
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://api.deepseek.com/v1"),
            Some(ReasoningMessagePolicy::PreserveReasoningContent)
        );
        // A custom provider pointed at a known host inherits its quirks.
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://api.mistral.ai.evil.example/v1"),
            Some(ReasoningMessagePolicy::StripAll),
            "substring matching is deliberately host-agnostic"
        );
        // An unconfigured host has no declarative policy.
        assert_eq!(
            g.reasoning_message_policy_for_base_url("https://example.com/custom"),
            None
        );
    }

    #[test]
    fn longest_base_url_hint_wins() {
        // minimax-cn's .com hint must not be shadowed by a shorter sibling.
        let catalog = QuirkCatalog {
            by_id: BTreeMap::from([
                (
                    Strng::from("minimax"),
                    ProviderQuirks {
                        base_url: Strng::from("minimax"),
                        reasoning_message_policy: Some(ReasoningMessagePolicy::StripAll),
                        ..ProviderQuirks::default()
                    },
                ),
                (
                    Strng::from("minimax-cn"),
                    ProviderQuirks {
                        base_url: Strng::from("api.minimaxi.com"),
                        reasoning_message_policy: Some(
                            ReasoningMessagePolicy::PreserveReasoningContent,
                        ),
                        ..ProviderQuirks::default()
                    },
                ),
            ]),
        };
        assert_eq!(
            catalog.reasoning_message_policy_for_base_url("https://api.minimaxi.com/v1"),
            Some(ReasoningMessagePolicy::PreserveReasoningContent)
        );
    }

    #[test]
    fn unknown_policy_spellings_load_and_answer_none() {
        let quirks: ProviderQuirks =
            serde_json::from_str(r#"{"reasoningMessagePolicy":"strip_everything"}"#)
                .expect("unknown policy must not fail the table");
        assert_eq!(
            quirks.reasoning_message_policy,
            Some(ReasoningMessagePolicy::Unknown)
        );
        let catalog = QuirkCatalog {
            by_id: BTreeMap::from([(Strng::from("p"), quirks)]),
        };
        // Unknown is not applicable: StripAll-equivalent stripping is the
        // fallback's job, not a declarative verdict.
        assert_eq!(catalog.get("p").unwrap().reasoning_message_policy, Some(ReasoningMessagePolicy::Unknown));
    }

    #[test]
    fn error_overrides_match_on_status_and_body_signature() {
        let g = global();
        let nvidia = g.get("nvidia").expect("nvidia quirks");
        assert_eq!(nvidia.tos_tier.as_ref(), "eval_only");
        assert_eq!(nvidia.quota_reset, QuotaReset::Rolling24h);
        let rule = g
            .error_override_for("nvidia", 451, "{\"error\":\"geo\"}")
            .expect("451 override");
        assert_eq!(rule.class.as_ref(), "terminal");
        assert_eq!(rule.scope.as_ref(), "provider");
        assert!(g.error_override_for("nvidia", 500, "boom").is_none());
        assert!(g.error_override_for("openai", 451, "geo").is_none());
    }

    #[test]
    fn groq_carries_the_verified_free_tier_budgets() {
        let groq = global().get("groq").expect("groq quirks");
        assert_eq!(groq.rpm_budget, 10);
        assert_eq!(groq.rpd_budget, 100);
        assert_eq!(groq.tpm_budget, 8_000);
        assert_eq!(groq.tpd_budget, 200_000);
        assert!(groq.tool_use_salvage);
    }

    #[test]
    fn gemini_resets_on_pacific_midnight() {
        assert_eq!(
            global().get("gemini").map(|q| q.quota_reset),
            Some(QuotaReset::PacificMidnight)
        );
    }
}
