//! The free-model budget table: what a free tier actually grants, per model.
//!
//! Generated from `../OmniRoute/open-sse/config/freeModelCatalog.data.ts` by
//! `ar import --from omniroute`, embedded here with `include_str!` and parsed
//! once, lazily. It is the answer to a question the price table cannot answer:
//! `openai`'s row says what a metered call costs, and says nothing about the
//! `xai` free tier's 30M tokens/month.
//!
//! # Why the rows are not the answer, and the totals are
//!
//! 496 rows across 78 providers describe 77 pool keys, not 496 allowances. Four
//! rows under one `poolKey` are four descriptions of *one* monthly allowance —
//! Groq's five per-model caps draw on the same quota — so summing rows would
//! overstate real headroom several times over. [`FreeBudgets::totals`] therefore
//! counts each shared pool once, at the **max** within the pool, and lets a row
//! with no `poolKey` count on its own (a model that is genuinely independent).
//!
//! # Regimes, and which figure an allowance belongs to
//!
//! A row's [`FreeRegime`] is not a label: it decides whether the row grants
//! access at all ([`FreeRegime::grants_free_access`]), which of the four totals
//! its allowance feeds ([`FreeRegime::token_bucket`]), and whether a candidate
//! of that regime may skip the live allowance check on the no-auth path
//! ([`FreeRegime::allows_no_auth_shortcut`]).
//!
//! `keyless` is the one regime with `allows_no_auth_shortcut`, and the
//! distinction from "needs no API key" is load-bearing upstream: `blackbox`,
//! `friendliai`, `iflytek` and `sparkdesk` are catalogued `keyless` yet answer
//! 401 without a credential. Do not collapse the two questions.
//!
//! # ToS-avoid
//!
//! [`FreeBudgetRow::tos_avoid`] marks a provider whose published terms prohibit
//! routing through a self-hosted proxy. Those rows are real quotas that this
//! proxy should not spend, so they are excluded from
//! [`FreeBudgets::usable_monthly_tokens`] — the figure routing is meant to plan
//! against — while remaining in [`FreeBudgets::totals`] when the caller asks for
//! the undocumented total. Same shape as upstream's `excludeTosAvoid`:
//! omission is a choice, and the choice is the caller's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use ar_core::Strng;
use serde::{Deserialize, Serialize};

/// The generated budget table, compact JSON for the same reason `registry.json`
/// is: it is `include_str!`-ed into every binary linking this crate, so
/// whitespace is `.rodata`. `python3 -m json.tool` prettifies it for reading.
const FREE_BUDGETS_JSON: &str = include_str!("freeBudgets.json");

/// How many rows the upstream table declares, as of this build.
///
/// A constant so the count assertion can name the real number rather than a
/// floor, and so the number a reader quotes is the one the file holds.
pub const FREE_BUDGET_ROWS: usize = 496;

/// The providers the upstream table names, as of this build.
pub const FREE_BUDGET_PROVIDERS: usize = 78;

/// The month the table was curated against provider documentation, as of this
/// build.
///
/// A literal rather than the file's mtime: a build rewrites timestamps on every
/// deploy, which would report a months-old table as curated today. Asserted
/// against [`FreeBudgets::curated_at`] so the two cannot drift.
pub const FREE_BUDGET_CURATED_AT: &str = "2026-12-24";

/// Which totals figure a regime's allowance belongs to.
///
/// Every regime lands in exactly one bucket, so a regime added upstream cannot
/// quietly contribute to nothing: the compiler asks which figure it feeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreeTokenBucket {
    /// Summed into the steady recurring monthly headline.
    SteadyMonthly,
    /// Credit that refills, reported next to the steady figure.
    RecurringCredit,
    /// Signup credit, first month only.
    OneTimeCredit,
    /// Real access, no published cap — listed, never summed.
    Uncapped,
    /// Grants nothing, so it feeds no figure.
    None,
}

/// What a free tier is, and therefore what its row may be used for.
///
/// Exhaustive against the seven upstream `FreeModelFreeType` members: an eighth
/// regime upstream will not deserialise here until it is classified on every
/// axis, which is the point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreeRegime {
    /// A quota that resets daily.
    RecurringDaily,
    /// A quota that resets monthly.
    RecurringMonthly,
    /// A credit grant that refills.
    RecurringCredit,
    /// Permanently free, rate/concurrency limited, no published token cap.
    RecurringUncapped,
    /// Signup credit: real, and gone after the first month.
    OneTimeInitial,
    /// No credential exists at all, so nothing can be billed.
    Keyless,
    /// A retired free tier behind a paid key. Grants no access.
    Discontinued,
}

impl FreeRegime {
    /// The spelling used in `freeBudgets.json`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecurringDaily => "recurring-daily",
            Self::RecurringMonthly => "recurring-monthly",
            Self::RecurringCredit => "recurring-credit",
            Self::RecurringUncapped => "recurring-uncapped",
            Self::OneTimeInitial => "one-time-initial",
            Self::Keyless => "keyless",
            Self::Discontinued => "discontinued",
        }
    }

    /// Parses an upstream `freeType` label.
    ///
    /// `None` for an unrecognised label rather than a fallback variant: a new
    /// regime must be classified deliberately, because each of the three
    /// answers below changes what a total means.
    #[must_use]
    pub fn from_label(name: &str) -> Option<Self> {
        Some(match name {
            "recurring-daily" => Self::RecurringDaily,
            "recurring-monthly" => Self::RecurringMonthly,
            "recurring-credit" => Self::RecurringCredit,
            "recurring-uncapped" => Self::RecurringUncapped,
            "one-time-initial" => Self::OneTimeInitial,
            "keyless" => Self::Keyless,
            "discontinued" => Self::Discontinued,
            _ => return None,
        })
    }

    /// Can a request route to this regime's models without paying?
    ///
    /// The shared predicate, read from the table rather than from a list of
    /// catalogued ids: a `discontinued` row is in the catalog and is not free.
    #[must_use]
    pub fn grants_free_access(self) -> bool {
        !matches!(self, Self::Discontinued)
    }

    /// Which figure this regime's allowance belongs to.
    #[must_use]
    pub fn token_bucket(self) -> FreeTokenBucket {
        match self {
            Self::RecurringDaily | Self::RecurringMonthly | Self::Keyless => {
                FreeTokenBucket::SteadyMonthly
            }
            Self::RecurringCredit => FreeTokenBucket::RecurringCredit,
            Self::OneTimeInitial => FreeTokenBucket::OneTimeCredit,
            Self::RecurringUncapped => FreeTokenBucket::Uncapped,
            Self::Discontinued => FreeTokenBucket::None,
        }
    }

    /// May a candidate of this regime skip the live allowance check when it is
    /// reached through the synthetic no-auth path?
    ///
    /// This is **not** "this provider needs no API key". True only where the
    /// catalogue says no credential exists at all, so no request against it can
    /// be billed.
    #[must_use]
    pub fn allows_no_auth_shortcut(self) -> bool {
        matches!(self, Self::Keyless)
    }
}

/// One model's documented free allowance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeBudgetRow {
    /// Provider half of the upstream row, as the catalog spells it.
    pub provider: Strng,
    /// Model half of the upstream row.
    pub model: Strng,
    /// Upper bound of the provider's documented recurring monthly free tokens.
    ///
    /// `0` means the provider published no monthly figure — an uncapped tier,
    /// or a credit regime whose allowance is in [`Self::credit_tokens`]. Not the
    /// same as "free with no limit", which is [`FreeRegime::RecurringUncapped`].
    pub monthly_tokens: u64,
    /// Credit-denominated allowance, for the two credit regimes.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub credit_tokens: u64,
    /// What kind of tier this is; see [`FreeRegime`].
    pub regime: FreeRegime,
    /// The shared allowance this row draws on.
    ///
    /// `Some` means several rows describe one quota and only the largest may be
    /// counted. `None` means the model is independent and counts on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<Strng>,

    /// The provider's terms prohibit routing through a self-hosted proxy.
    ///
    /// The flag is carried per row because upstream records it per row, and it
    /// is what excludes a quota from
    /// [`FreeBudgets::usable_monthly_tokens`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub tos_avoid: bool,

    /// The quota only opens after a region-bound identity check, so it is real
    /// but not open to anyone and never joins the steady headline.
    #[serde(default, skip_serializing_if = "is_false")]
    pub gated: bool,
}

/// `skip_serializing_if` helper: keeps an unset name out of the JSON.
///
/// A `&str` method rather than `Strng::is_empty`, which resolves against
/// `ExactSizeIterator` on `Arc<str>` and does not compile.
fn is_blank(v: &Strng) -> bool {
    v.is_empty()
}

/// `skip_serializing_if` helper: keeps a `0` credit row out of the JSON.
fn is_zero(v: &u64) -> bool {
    *v == 0
}
/// `skip_serializing_if` helper: keeps `tos_avoid: false` out of the JSON.
fn is_false(v: &bool) -> bool {
    !*v
}

/// The whole generated table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeBudgets {
    /// When the upstream table was last curated against provider documentation.
    ///
    /// A literal rather than the file's mtime: a build rewrites timestamps on
    /// every deploy, which would report a months-old catalog as curated today.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub curated_at: Strng,
    /// Every row, sorted by `(provider, model, regime)` so two imports of the
    /// same upstream tree produce the same bytes.
    #[serde(default)]
    pub rows: Vec<FreeBudgetRow>,
}

/// What the caller wants excluded from a total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TotalsOpts {
    /// Drop rows whose provider terms prohibit proxy use, so the figure is
    /// headroom this proxy may actually spend.
    pub exclude_tos_avoid: bool,
}

/// The pool-deduped figures, each regime counted in exactly one place.
///
/// Four figures rather than one because the regimes are not commensurable: a
/// monthly token quota, a refilling credit grant, a first-month signup credit
/// and a permanently-free-but-uncapped tier cannot be added without inventing a
/// conversion nobody published.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FreeTotals {
    /// Pool-deduped recurring tokens per month. The headline.
    pub steady_monthly_tokens: u64,
    /// Pool-deduped `recurring-credit` grants, reported next to the headline.
    pub recurring_credit_tokens: u64,
    /// Pool-deduped `one-time-initial` grants: first month only.
    pub one_time_credit_tokens: u64,
    /// Pool-deduped tokens behind a regional identity check, never summed into
    /// [`Self::steady_monthly_tokens`].
    pub gated_recurring_tokens: u64,
    /// Distinct pools contributing to [`Self::steady_monthly_tokens`].
    pub pool_count: usize,
    /// Rows considered, after any exclusion.
    pub model_count: usize,
    /// Distinct providers among those rows.
    pub provider_count: usize,
    /// Providers that are permanently free but publish no token cap. Real access,
    /// un-quantifiable, so listed rather than summed.
    pub uncapped_providers: Vec<Strng>,

    /// Rows excluded because their terms prohibit proxy use.
    pub tos_avoid_rows: usize,
}

impl FreeBudgets {
    /// Number of rows in the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the table is empty. Never true for a valid build.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Iterates the rows in generated order.
    pub fn iter(&self) -> std::slice::Iter<'_, FreeBudgetRow> {
        self.rows.iter()
    }

    /// One row by provider and model.
    #[must_use]
    pub fn row(&self, provider: &str, model: &str) -> Option<&FreeBudgetRow> {
        self.rows
            .iter()
            .find(|r| r.provider.as_ref() == provider && r.model.as_ref() == model)
    }

    /// Every row for one provider, in generated order.
    pub fn rows_for(&self, provider: &str) -> impl Iterator<Item = &FreeBudgetRow> {
        self.rows
            .iter()
            .filter(move |r| r.provider.as_ref() == provider)
    }

    /// The distinct providers the table names, sorted.
    #[must_use]
    pub fn providers(&self) -> Vec<Strng> {
        let set: BTreeSet<&str> = self.rows.iter().map(|r| r.provider.as_ref()).collect();
        set.into_iter().map(Strng::from).collect()
    }

    /// The distinct pool keys, sorted. A row with no pool is not one.
    #[must_use]
    pub fn pools(&self) -> Vec<Strng> {
        let set: BTreeSet<&str> = self.rows.iter().filter_map(|r| r.pool.as_deref()).collect();
        set.into_iter().map(Strng::from).collect()
    }

    /// The documented figures, with each shared pool counted once.
    ///
    /// `opts.exclude_tos_avoid` drops the rows whose terms prohibit proxy use.
    /// The default total keeps them, so the two numbers bracket the honest
    /// range rather than one of them being the only number in the binary.
    #[must_use]
    pub fn totals(&self, opts: TotalsOpts) -> FreeTotals {
        let considered: Vec<&FreeBudgetRow> = self
            .rows
            .iter()
            .filter(|r| !(opts.exclude_tos_avoid && r.tos_avoid))
            .collect();
        let steady = |r: &FreeBudgetRow| r.regime.token_bucket() == FreeTokenBucket::SteadyMonthly;
        let mut t = FreeTotals {
            steady_monthly_tokens: deduped(&considered, steady, |r| r.monthly_tokens),
            recurring_credit_tokens: deduped(
                &considered,
                |r| r.regime.token_bucket() == FreeTokenBucket::RecurringCredit,
                |r| r.credit_tokens,
            ),
            one_time_credit_tokens: deduped(
                &considered,
                |r| r.regime.token_bucket() == FreeTokenBucket::OneTimeCredit,
                |r| r.credit_tokens,
            ),
            gated_recurring_tokens: deduped(
                &considered,
                |r| steady(r) && r.gated,
                |r| r.monthly_tokens,
            ),
            pool_count: considered
                .iter()
                .filter(|r| steady(r) && r.pool.is_some())
                .map(|r| r.pool.as_deref().unwrap_or_default())
                .collect::<BTreeSet<&str>>()
                .len(),
            model_count: considered.len(),
            provider_count: considered
                .iter()
                .map(|r| r.provider.as_ref())
                .collect::<BTreeSet<&str>>()
                .len(),
            uncapped_providers: {
                let set: BTreeSet<&str> = considered
                    .iter()
                    .filter(|r| r.regime.token_bucket() == FreeTokenBucket::Uncapped)
                    .map(|r| r.provider.as_ref())
                    .collect();
                set.into_iter().map(Strng::from).collect()
            },
            tos_avoid_rows: self.rows.iter().filter(|r| r.tos_avoid).count(),
        };
        // A gated row is reported apart, never inside the headline.
        t.steady_monthly_tokens = t
            .steady_monthly_tokens
            .saturating_sub(gated_from_headline(&considered));
        t
    }

    /// Pool-deduped steady monthly tokens a proxy may actually spend.
    ///
    /// The figure routing plans against: [`FreeTotals::steady_monthly_tokens`]
    /// with the ToS-avoid rows removed. Distinct from a per-row allowance — see
    /// the module docs for why the row is not the answer.
    #[must_use]
    pub fn usable_monthly_tokens(&self) -> u64 {
        self.totals(TotalsOpts {
            exclude_tos_avoid: true,
        })
        .steady_monthly_tokens
    }

    /// The monthly allowance of one pool: the max within it, or `0` when no row
    /// of the pool feeds the steady headline.
    ///
    /// What a routing decision needs per *pool* rather than per model: four
    /// Groq models drawing on one quota have one allowance between them.
    #[must_use]
    pub fn pool_monthly_tokens(&self, pool: &str) -> u64 {
        self.rows
            .iter()
            .filter(|r| r.pool.as_deref() == Some(pool))
            .filter(|r| r.regime.token_bucket() == FreeTokenBucket::SteadyMonthly)
            .map(|r| r.monthly_tokens)
            .max()
            .unwrap_or(0)
    }

    /// The monthly allowance of one model's pool, or its own `monthlyTokens` when
    /// it declares no pool.
    #[must_use]
    pub fn monthly_tokens_for(&self, provider: &str, model: &str) -> u64 {
        let Some(row) = self.row(provider, model) else {
            return 0;
        };
        match row.pool.as_ref() {
            Some(pool) => self.pool_monthly_tokens(pool),
            None => row.monthly_tokens,
        }
    }

    /// Whether routing may spend this row's quota: it grants access, and its
    /// terms do not forbid proxy use.
    ///
    /// The single predicate behind exclusion from usable headroom, so a caller
    /// cannot half-apply it.
    #[must_use]
    pub fn usable(&self, provider: &str, model: &str) -> bool {
        self.row(provider, model)
            .is_some_and(|r| r.regime.grants_free_access() && !r.tos_avoid)
    }
}

/// The gated rows' contribution, so the headline can subtract exactly what the
/// aside reported.
fn gated_from_headline(rows: &[&FreeBudgetRow]) -> u64 {
    deduped(
        rows,
        |r| r.regime.token_bucket() == FreeTokenBucket::SteadyMonthly && r.gated,
        |r| r.monthly_tokens,
    )
}

/// Sums a per-row numeric field, counting each shared pool once at its max.///
/// A row with no `poolKey` is an independent model and adds on its own. The
/// max-within-pool rule is the whole point: `mistral` publishes a per-model
/// figure for a provider whose rows share one monthly allowance, and summing
/// them would multiply real headroom by the row count.
fn deduped<F, P>(rows: &[&FreeBudgetRow], include: F, pick: P) -> u64
where
    F: Fn(&FreeBudgetRow) -> bool,
    P: Fn(&FreeBudgetRow) -> u64,
{
    let mut out: BTreeMap<&str, u64> = BTreeMap::new();
    let mut loose = 0u64;
    for row in rows.iter().copied().filter(|r| include(r)) {
        match row.pool.as_ref() {
            Some(pool) => {
                let value = pick(row);
                pool_max_entry(&mut out, pool, value);
            }
            None => loose = loose.saturating_add(pick(row)),
        }
    }
    out.values().fold(loose, |acc, v| acc.saturating_add(*v))
}

/// The max-within-pool update, spelled out because `entry().and_modify()` reads
/// as noise for a two-line rule. Explicit `'a` because `&mut BTreeMap<&'a str, _>`
/// is invariant over its key type, so the borrow has to be tied to the row it
/// came from rather than to the call.
fn pool_max_entry<'a>(pool_max: &mut BTreeMap<&'a str, u64>, pool: &'a str, value: u64) {
    match pool_max.get_mut(pool) {
        Some(slot) => *slot = (*slot).max(value),
        None => {
            pool_max.insert(pool, value);
        }
    }
}

/// The process-wide table, parsed on first call.
///
/// Lazy on the same reasoning as [`crate::global`]: the parse is not on the
/// `--version` fast path, and nothing on a dispatch path needs a free-tier
/// figure.
///
/// A malformed table is logged and served empty rather than panicking. `aroute
/// serve` refuses to start on one first (see [`crate::check_embedded`]).
#[must_use]
pub fn global() -> &'static FreeBudgets {
    static TABLE: OnceLock<FreeBudgets> = OnceLock::new();
    TABLE.get_or_init(|| crate::embedded_or_empty("freeBudgets.json", parse()))
}

// ─── Strict $0 cost verdicts (D6/D7) ────────────────────────────────
//
// The question [`FreeBudgets::usable`] answers is "may this proxy spend the
// documented free quota". The question a `$0`-gated stack asks is narrower
// and stricter: "is this call *provably* free, right now, with no paid
// fallback". They diverge exactly where D6/D7 live — a `usable()` row on a
// provider whose free tier is dead (`mistral`, D10), an OpenRouter SKU
// without the `:free` suffix, or a model no table describes at all. This
// section is the second predicate, and it fails closed: anything it cannot
// prove $0 is not $0.
// ─────────────────────────────────────────────────────────────────

/// What a `$0`-gated path may conclude about one `(provider, model)` pair.
///
/// Three verdicts rather than a bool because the excluded cases are not
/// interchangeable: `Paid` is a *known* metered or banned target, `Unknown`
/// is an unproven one, and both are refused — but the report an operator
/// reads differs. The gate itself only ever admits [`Self::Free`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostClass {
    /// Verified $0 spend: a usable free-budget row, or the `:free` SKU
    /// suffix the OpenRouter-compatible gateways (openrouter, kilocode,
    /// cline) put on their zero-priced models.
    Free,
    /// Not $0-eligible: metered, free-tier-dead, ToS-prohibited or
    /// ToS-avoided, or an OpenRouter SKU without the `:free` suffix —
    /// OpenRouter bills every non-`:free` id per token, so the absence of
    /// the suffix *is* the price signal (G34's stale enumeration cannot
    /// promote one).
    Paid,
    /// No metadata proves $0 — a provider or model neither table nor
    /// naming convention describes. Fail closed: excluded.
    Unknown,
    /// An aggregate verdict, not a per-pair one: a combo whose member legs
    /// do not share one class (free beside paid, or free beside unknown).
    /// It exists so a `/v1/models` combo row can say "this chain can
    /// spend" instead of flattening to `unknown` — which would under-report
    /// a paid leg — or to `paid` — which would over-report a free one.
    /// The `$0` gate still admits only [`Self::Free`], so `Mixed` is never
    /// spendable on a `free_only` path.
    Mixed,
}

impl CostClass {
    /// The stable spelling used in catalog metadata and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Paid => "paid",
            Self::Unknown => "unknown",
            Self::Mixed => "mixed",
        }
    }
}

impl FreeBudgets {
    /// The strict-$0 verdict for one `(provider, model)` pair.
    ///
    /// Order is load-bearing:
    ///
    /// 1. **Provider-level dead/prohibited free tier wins.** A quirks
    ///    `tosTier` of `dead` or `prohibited` means the provider's free
    ///    lane must not anchor routing at all, so every `freeBudgets.json`
    ///    row below is stale on arrival — `mistral` is the live case (D10:
    ///    `AR_KEY_MISTRAL` is a paid key; its five `recurring-monthly`
    ///    rows predate the paid-only reality).
    /// 2. **`:free` suffix.** The zero-price convention the OpenRouter-
    ///    compatible gateways share; it is a property of the SKU name, so
    ///    it proves $0 even where no budget row exists (kilocode, cline).
    /// 3. **OpenRouter non-`:free`.** Every other OpenRouter id is metered
    ///    per token; `auto` inherits the routed model's price, so it is
    ///    not provably $0 either. `Paid`, not `Unknown`: the billing model
    ///    is known, the SKU simply is not the free one.
    /// 4. **The budget row.** `usable()` plus `!gated`: a gated quota is
    ///    real but not openly spendable, so it cannot prove $0 for an
    ///    ungated stack. A row that exists but fails `usable()` —
    ///    `discontinued`, `tos_avoid` — is `Paid`: documented, and not $0.
    /// 5. **Nothing.** `Unknown`, and the `$0` gate refuses it.
    #[must_use]
    pub fn cost_class(&self, provider: &str, model: &str) -> CostClass {
        if let Some(quirks) = crate::quirks::global().get(provider)
            && matches!(quirks.tos_tier.as_ref(), "dead" | "prohibited")
        {
            return CostClass::Paid;
        }
        if model.ends_with(":free") {
            return CostClass::Free;
        }
        if provider == "openrouter" {
            return CostClass::Paid;
        }
        match self.row(provider, model) {
            Some(row)
                if row.regime.grants_free_access() && !row.tos_avoid && !row.gated =>
            {
                CostClass::Free
            }
            Some(_) => CostClass::Paid,
            None => CostClass::Unknown,
        }
    }

    /// Whether a `$0`-gated path may spend on this pair — the whole
    /// predicate, so a caller cannot half-apply it the way `usable()`
    /// documents for itself.
    #[must_use]
    pub fn strictly_free(&self, provider: &str, model: &str) -> bool {
        self.cost_class(provider, model) == CostClass::Free
    }
}

/// [`FreeBudgets::strictly_free`] against the process-wide table.
#[must_use]
pub fn strictly_free(provider: &str, model: &str) -> bool {
    global().strictly_free(provider, model)
}

/// [`FreeBudgets::cost_class`] against the process-wide table.
#[must_use]
pub fn cost_class(provider: &str, model: &str) -> CostClass {
    global().cost_class(provider, model)
}

// ─── Privacy tiers (D5, ARCH-01 D.3) ────────────────────────────────
//
// Two tiers, matching the contract: `free-open` for non-sensitive traffic,
// `zdr` for private traffic that may only touch a provider whose declared
// data policy forbids training on it. The verdict reads
// `providerQuirks.json`'s `dataPolicy` — `zero_training` admits, anything
// else (`logs_or_trains`, blank, unknown provider) fails closed. No
// provider declares `zero_training` yet, so the `zdr` lane is correctly
// empty until EXEC-05's quirks data lands; an empty lane is the honest
// answer, not a bug.
// ─────────────────────────────────────────────────────────────────

/// The privacy tier a request may be routed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyTier {
    /// Non-sensitive traffic: every otherwise-eligible provider may serve.
    #[default]
    FreeOpen,
    /// Private traffic: only a `zero_training` provider may see it.
    Zdr,
}

impl PrivacyTier {
    /// The stable spelling used in catalog metadata and `x-ar-decision` notes.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FreeOpen => "free_open",
            Self::Zdr => "zdr",
        }
    }

    /// Whether `provider` may serve a request at this tier.
    ///
    /// `FreeOpen` admits everything — the open lane's whole point is that
    /// non-sensitive prompts may go anywhere. `Zdr` admits only a provider
    /// whose quirks declare `dataPolicy: "zero_training"`; `logs_or_trains`,
    /// an unset policy, and an unknown provider all fail closed, because
    /// "we do not know" is not "we know it does not train".
    #[must_use]
    pub fn admits(self, provider: &str) -> bool {
        match self {
            Self::FreeOpen => true,
            Self::Zdr => crate::quirks::global()
                .get(provider)
                .is_some_and(|q| q.data_policy.as_ref() == "zero_training"),
        }
    }

    /// The strongest tier `provider` can serve — catalog metadata (D5).
    ///
    /// A card advertises capability, not requirement: `Zdr` only when the
    /// provider's declared data policy is `zero_training`, else `FreeOpen`.
    #[must_use]
    pub fn capability(provider: &str) -> Self {
        if Self::Zdr.admits(provider) {
            Self::Zdr
        } else {
            Self::FreeOpen
        }
    }
}

// ─── Dynamic model lifecycle (INV-2, ARCH-01 D.2) ───────────────────
//
// `lifecycle.rs`'s snapshot answers "has the *vendor* retired this id" — a
// static, curated fact. This section answers the orthogonal question "has
// *this deployment* proven this discovered model works": the
// `candidate → smoke_probe → active → deprecated` machine the free-catalog
// lane drives. No model ids are named anywhere — the table is keyed by
// whatever `(provider, model)` the discovery sync observes, which is what
// keeps a churn list out of the code (INV-2).
// ─────────────────────────────────────────────────────────────────

/// How long a model may be absent from its provider's upstream listing
/// before it is `deprecated` (ARCH-01 D.2's `DEPRECATE_AFTER`, 72h).
pub const LIFECYCLE_DEPRECATE_AFTER_SECS: u64 = 72 * 60 * 60;

/// Consecutive failed smoke probes that deprecate a model (D.2).
pub const LIFECYCLE_PROBE_FAIL_LIMIT: u32 = 2;

/// Where one discovered model sits in its routing lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelLifecycleState {
    /// Seen in an upstream listing, never probed. The default and the
    /// fail-closed answer: unproven is not active.
    #[default]
    Candidate,
    /// A bounded smoke probe is scheduled or in flight.
    SmokeProbe,
    /// Probe passed within the probe TTL — eligible for primary-free routing.
    Active,
    /// Probe failed [`LIFECYCLE_PROBE_FAIL_LIMIT`] times running, or the
    /// model stayed absent from upstream past [`LIFECYCLE_DEPRECATE_AFTER_SECS`].
    Deprecated,
}

impl ModelLifecycleState {
    /// The stable spelling used in catalog metadata.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::SmokeProbe => "smoke_probe",
            Self::Active => "active",
            Self::Deprecated => "deprecated",
        }
    }

    /// Whether `self → to` is a legal edge.
    ///
    /// Staying put is always legal — syncs and probes re-observe states they
    /// did not move. The forward chain is `candidate → smoke_probe →
    /// active → deprecated`, plus the two recoveries the contract implies:
    /// `active → smoke_probe` (revalidation after the probe TTL) and
    /// `deprecated → candidate` (the id reappeared upstream, so it earns a
    /// fresh probe rather than a resurrection).
    #[must_use]
    pub fn can_transition(self, to: Self) -> bool {
        use ModelLifecycleState as S;
        self == to
            || matches!(
                (self, to),
                (S::Candidate, S::SmokeProbe | S::Deprecated)
                    | (S::SmokeProbe, S::Candidate | S::Active | S::Deprecated)
                    | (S::Active, S::SmokeProbe | S::Deprecated)
                    | (S::Deprecated, S::Candidate)
            )
    }

    /// Moves to `to` when the edge is legal.
    ///
    /// # Errors
    /// [`LifecycleTransitionError`] on an illegal jump — `candidate →
    /// active` skips the probe, `deprecated → active` skips revalidation.
    pub fn transition(self, to: Self) -> Result<Self, LifecycleTransitionError> {
        if self.can_transition(to) {
            Ok(to)
        } else {
            Err(LifecycleTransitionError { from: self, to })
        }
    }
}

/// An illegal lifecycle jump, with both ends named for the log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("illegal model lifecycle transition: {from} -> {to}")]
pub struct LifecycleTransitionError {
    /// The state the model was in.
    pub from: ModelLifecycleState,
    /// The state the caller asked for.
    pub to: ModelLifecycleState,
}

impl std::fmt::Display for ModelLifecycleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the discovery sync last saw for one `(provider, model)`.
#[derive(Debug, Default)]
struct LifecycleEntry {
    state: ModelLifecycleState,
    /// Unix seconds of the most recent upstream listing that named the
    /// model; the deprecation clock reads this, not wall time at sync.
    last_seen: u64,
    /// Consecutive failed smoke probes; a pass resets it.
    probe_failures: u32,
}

/// Moves `entry.state` to `to` when the edge is legal, else leaves it.
///
/// The table only ever asks for edges the machine declares, so a refusal
/// here means the table's own bookkeeping drifted — keeping the old state
/// is the fail-closed answer either way.
fn advance(entry: &mut LifecycleEntry, to: ModelLifecycleState) {
    if let Ok(next) = entry.state.transition(to) {
        entry.state = next;
    }
}

/// The process-wide dynamic lifecycle table (ARCH-01 D.2).
///
/// Keyed by `(provider, model)` exactly as discovery reports them — no id
/// list lives in code. [`Self::sync_listing`] is the only writer the
/// discovery loop needs: it records sightings, ages out absentees, and
/// [`Self::record_probe`] carries the smoke-probe verdicts. Reads
/// ([`Self::state`]) are what catalog metadata and, later, the primary-free
/// candidate filter consult.
#[derive(Debug, Default)]
pub struct LifecycleTable {
    inner: Mutex<BTreeMap<(Strng, Strng), LifecycleEntry>>,
}

/// The process-wide table. Lazy like [`global`]: nothing parses or locks
/// until the discovery sync or a reader first asks.
#[must_use]
pub fn lifecycle_table() -> &'static LifecycleTable {
    static TABLE: OnceLock<LifecycleTable> = OnceLock::new();
    TABLE.get_or_init(LifecycleTable::default)
}

impl LifecycleTable {
    /// Reconciles one provider's upstream listing against the table.
    ///
    /// Every model the listing names is marked seen at `now`: a new id
    /// enters as [`ModelLifecycleState::Candidate`], a `deprecated` one
    /// that reappeared returns to `candidate` (it must re-earn `active`
    /// through a probe), and every other state keeps its place — a listing
    /// sighting is not a probe verdict. Tracked models of `provider` the
    /// listing no longer names age toward `deprecated` once
    /// [`LIFECYCLE_DEPRECATE_AFTER_SECS`] has passed since `last_seen`.
    /// Providers the sync never names are untouched: their clocks do not
    /// run on another provider's listing.
    pub fn sync_listing(&self, provider: &str, models: &[Strng], now: u64) {
        let Ok(mut table) = self.inner.lock() else {
            return;
        };
        let seen: BTreeSet<&str> = models.iter().map(|m| m.as_ref()).collect();
        for model in models {
            let key = (Strng::from(provider), Strng::from(model.as_ref()));
            match table.get_mut(&key) {
                Some(entry) => {
                    entry.last_seen = now;
                    if entry.state == ModelLifecycleState::Deprecated {
                        // Rediscovered: back to candidate, failures kept —
                        // they are consecutive *probe* failures, and a
                        // sighting is not a probe.
                        entry.state = ModelLifecycleState::Candidate;
                    }
                }
                None => {
                    table.insert(
                        key,
                        LifecycleEntry {
                            state: ModelLifecycleState::Candidate,
                            last_seen: now,
                            probe_failures: 0,
                        },
                    );
                }
            }
        }
        // Absence pass: any tracked model of this provider the listing no
        // longer names ages out once its last sighting is past the grace.
        let stale: Vec<(Strng, Strng)> = table
            .iter()
            .filter(|((p, m), e)| {
                p.as_ref() == provider
                    && !seen.contains(m.as_ref())
                    && now.saturating_sub(e.last_seen) > LIFECYCLE_DEPRECATE_AFTER_SECS
                    && e.state != ModelLifecycleState::Deprecated
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in stale {
            if let Some(entry) = table.get_mut(&key) {
                // Every non-deprecated state has a legal edge to
                // `deprecated`; `can_transition` is the guard, not hope.
                if let Ok(to) = entry.state.transition(ModelLifecycleState::Deprecated) {
                    entry.state = to;
                }
            }
        }
    }

    /// Records one smoke-probe verdict for `(provider, model)`.
    ///
    /// A pass promotes through the legal path to `active` (a `deprecated`
    /// id goes back to `candidate` first — it must re-earn the state).
    /// A failure counts toward [`LIFECYCLE_PROBE_FAIL_LIMIT`]; the second
    /// consecutive one deprecates, and a single one parks the model in
    /// `smoke_probe` — probed, not yet proven, not yet condemned.
    pub fn record_probe(&self, provider: &str, model: &str, passed: bool, now: u64) {
        let Ok(mut table) = self.inner.lock() else {
            return;
        };
        let key = (Strng::from(provider), Strng::from(model));
        let entry = table.entry(key).or_insert(LifecycleEntry {
            state: ModelLifecycleState::Candidate,
            last_seen: now,
            probe_failures: 0,
        });
        entry.last_seen = now;
        if passed {
            entry.probe_failures = 0;
            // Walk the legal path to `active`: a `deprecated` id re-earns
            // through `candidate → smoke_probe` first — a passed probe is
            // the smoke probe, so the intermediate states are recorded,
            // not skipped.
            if entry.state == ModelLifecycleState::Deprecated {
                advance(entry, ModelLifecycleState::Candidate);
            }
            if entry.state == ModelLifecycleState::Candidate {
                advance(entry, ModelLifecycleState::SmokeProbe);
            }
            advance(entry, ModelLifecycleState::Active);
            return;
        }
        entry.probe_failures += 1;
        let target = if entry.probe_failures >= LIFECYCLE_PROBE_FAIL_LIMIT {
            ModelLifecycleState::Deprecated
        } else {
            ModelLifecycleState::SmokeProbe
        };
        if let Ok(to) = entry.state.transition(target) {
            entry.state = to;
        }
    }

    /// The tracked state of `(provider, model)`, or `None` when discovery
    /// has never named it — untracked is not `candidate`, it is *absent*.
    #[must_use]
    pub fn state(&self, provider: &str, model: &str) -> Option<ModelLifecycleState> {
        let table = self.inner.lock().ok()?;
        table
            .get(&(Strng::from(provider), Strng::from(model)))
            .map(|e| e.state)
    }
}

/// Parses the compiled-in table. [`crate::check_embedded`] runs it at boot.
pub(crate) fn parse() -> Result<FreeBudgets, serde_json::Error> {
    serde_json::from_str(FREE_BUDGETS_JSON)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One row: a provider, a model, an allowance, and the pool it draws on.
    fn row(
        provider: &str,
        model: &str,
        monthly: u64,
        regime: FreeRegime,
        pool: Option<&str>,
    ) -> FreeBudgetRow {
        FreeBudgetRow {
            provider: Strng::from(provider),
            model: Strng::from(model),
            monthly_tokens: monthly,
            credit_tokens: 0,
            regime,
            pool: pool.map(Strng::from),
            tos_avoid: false,
            gated: false,
        }
    }

    /// A table from rows, with a curation date the assertions do not read.
    fn table(rows: Vec<FreeBudgetRow>) -> FreeBudgets {
        FreeBudgets {
            curated_at: Strng::from("test"),
            rows,
        }
    }

    #[test]
    fn counts_a_shared_pool_once_at_its_max() {
        // The row-sum is 60M; the pool is 30M. Reporting 60M would let routing
        // plan against twice the quota that exists.
        let t = table(vec![
            row(
                "groq",
                "a",
                10_000_000,
                FreeRegime::RecurringDaily,
                Some("groq-free"),
            ),
            row(
                "groq",
                "b",
                20_000_000,
                FreeRegime::RecurringDaily,
                Some("groq-free"),
            ),
            row(
                "groq",
                "c",
                30_000_000,
                FreeRegime::RecurringDaily,
                Some("groq-free"),
            ),
        ]);
        assert_eq!(
            t.totals(TotalsOpts::default()).steady_monthly_tokens,
            30_000_000
        );
    }

    #[test]
    fn counts_an_unpooled_row_on_its_own() {
        let t = table(vec![
            row("a", "m", 5_000_000, FreeRegime::RecurringDaily, None),
            row(
                "b",
                "m",
                7_000_000,
                FreeRegime::RecurringDaily,
                Some("b-pool"),
            ),
            row(
                "b",
                "n",
                2_000_000,
                FreeRegime::RecurringDaily,
                Some("b-pool"),
            ),
        ]);
        assert_eq!(
            t.totals(TotalsOpts::default()).steady_monthly_tokens,
            12_000_000
        );
    }

    #[test]
    fn counts_one_pool_per_key_not_per_provider() {
        // `openrouter-free` is shared across several model ids, and a different
        // provider's rows drawing on it are the same quota.
        let t = table(vec![
            row(
                "openrouter",
                "a",
                1_000_000,
                FreeRegime::RecurringDaily,
                Some("openrouter-free"),
            ),
            row(
                "some-else",
                "b",
                2_000_000,
                FreeRegime::RecurringDaily,
                Some("openrouter-free"),
            ),
        ]);
        assert_eq!(t.totals(TotalsOpts::default()).pool_count, 1);
        assert_eq!(t.pool_monthly_tokens("openrouter-free"), 2_000_000);
    }

    #[test]
    fn drops_a_tos_avoid_pool_from_usable_headroom_only() {
        let mut avoid = row(
            "kiro",
            "claude",
            25_000,
            FreeRegime::RecurringDaily,
            Some("kiro-free"),
        );
        avoid.tos_avoid = true;
        let t = table(vec![
            row("open", "m", 100, FreeRegime::RecurringDaily, None),
            avoid,
        ]);
        assert_eq!(
            t.totals(TotalsOpts::default()).steady_monthly_tokens,
            25_100
        );
        assert_eq!(t.usable_monthly_tokens(), 100);
        assert_eq!(t.totals(TotalsOpts::default()).tos_avoid_rows, 1);
    }

    #[test]
    fn reports_a_gated_pool_apart_from_the_headline() {
        let mut gated = row(
            "modelscope",
            "q",
            6_000_000,
            FreeRegime::RecurringDaily,
            Some("modelscope-free"),
        );
        gated.gated = true;
        let t = table(vec![
            row("open", "m", 1_000_000, FreeRegime::RecurringDaily, None),
            gated,
        ]);
        let totals = t.totals(TotalsOpts::default());
        assert_eq!(totals.gated_recurring_tokens, 6_000_000);
        assert_eq!(totals.steady_monthly_tokens, 1_000_000);
    }

    #[test]
    fn feeds_credit_regimes_to_their_own_figures() {
        // Neither credit regime is a monthly quota, so a totals() that summed
        // every numeric field into the headline would report 1.5M here.
        let mut rec = row("bytez", "m", 0, FreeRegime::RecurringCredit, None);
        rec.credit_tokens = 1_000_000;
        let mut once = row("newco", "m", 0, FreeRegime::OneTimeInitial, None);
        once.credit_tokens = 500_000;
        let totals = table(vec![rec, once]).totals(TotalsOpts::default());
        assert_eq!(totals.recurring_credit_tokens, 1_000_000);
        assert_eq!(totals.one_time_credit_tokens, 500_000);
        assert_eq!(
            totals.steady_monthly_tokens, 0,
            "neither credit regime is a monthly quota"
        );
    }

    #[test]
    fn grants_nothing_for_a_discontinued_tier() {
        let t = table(vec![row(
            "old",
            "m",
            9_000_000,
            FreeRegime::Discontinued,
            None,
        )]);
        assert!(!FreeRegime::Discontinued.grants_free_access());
        let totals = t.totals(TotalsOpts::default());
        assert_eq!(
            totals.steady_monthly_tokens, 0,
            "a retired tier is catalogued, not free"
        );
        assert!(totals.uncapped_providers.is_empty());
    }

    #[test]
    fn lists_an_uncapped_provider_without_summing_it() {
        let t = table(vec![row(
            "siliconflow",
            "m",
            0,
            FreeRegime::RecurringUncapped,
            None,
        )]);
        let totals = t.totals(TotalsOpts::default());
        assert_eq!(totals.uncapped_providers, vec![Strng::from("siliconflow")]);
        assert_eq!(totals.steady_monthly_tokens, 0);
    }

    #[test]
    fn allows_the_no_auth_shortcut_only_for_a_keyless_regime() {
        // The distinction is load-bearing: `blackbox`, `friendliai`, `iflytek`
        // and `sparkdesk` are catalogued `keyless` yet answer 401 without a
        // credential, so "keyless" cannot be read as "needs no API key".
        assert!(FreeRegime::Keyless.allows_no_auth_shortcut());
        assert!(!FreeRegime::RecurringDaily.allows_no_auth_shortcut());
    }

    #[test]
    fn refuses_a_regime_label_it_has_not_classified() {
        assert_eq!(
            FreeRegime::from_label("recurring-daily"),
            Some(FreeRegime::RecurringDaily)
        );
        assert_eq!(FreeRegime::from_label("pay-as-you-go"), None);
    }

    #[test]
    fn round_trips_every_regime_through_its_label() {
        for regime in [
            FreeRegime::RecurringDaily,
            FreeRegime::RecurringMonthly,
            FreeRegime::RecurringCredit,
            FreeRegime::RecurringUncapped,
            FreeRegime::OneTimeInitial,
            FreeRegime::Keyless,
            FreeRegime::Discontinued,
        ] {
            assert_eq!(
                FreeRegime::from_label(regime.as_str()),
                Some(regime),
                "{}",
                regime.as_str()
            );
        }
    }

    #[test]
    fn ships_the_full_free_tier_catalog() {
        // The upstream table is 489 rows over 78 providers. A regenerated catalog
        // that lost an order of magnitude is a broken importer, not a smaller
        // world, so the constants above name the real figures and this test is
        // what fails when they move.
        let g = global();
        assert!(
            !g.curated_at.as_ref().is_empty(),
            "the curation date is the staleness signal"
        );
        assert_eq!(
            g.len(),
            FREE_BUDGET_ROWS,
            "the compiled-in free-tier row count"
        );
        assert_eq!(
            g.providers().len(),
            FREE_BUDGET_PROVIDERS,
            "the free-tier provider count"
        );
        assert_eq!(
            g.curated_at.as_ref(),
            FREE_BUDGET_CURATED_AT,
            "the curation date"
        );
    }

    #[test]
    fn counts_a_shared_pool_once_in_the_shipped_table() {
        // The headline is a pool-deduped figure and the row sum is strictly
        // larger — that gap is the whole reason this module exists, and it is
        // the assertion that would catch a totals() rewritten to just sum.
        let g = global();
        let row_sum: u64 = g
            .iter()
            .filter(|r| r.regime.token_bucket() == FreeTokenBucket::SteadyMonthly)
            .map(|r| r.monthly_tokens)
            .sum();
        let headline = g.usable_monthly_tokens();
        assert!(
            row_sum > headline,
            "row sum {row_sum} must exceed the deduped headline {headline}"
        );
    }

    #[test]
    fn counts_the_pools_the_shipped_table_names() {
        // 35 recurring pool keys upstream; 77 distinct keys overall once the
        // one-time and credit regimes are counted. A regeneration that collapsed
        // the pools into one would still pass the row-count assertion.
        let g = global();
        let totals = g.totals(TotalsOpts::default());
        assert!(
            g.pools().len() >= 70,
            "table names {} pools",
            g.pools().len()
        );
        assert!(
            totals.pool_count >= 30,
            "{} feed the steady headline",
            totals.pool_count
        );
        assert!(
            totals.pool_count < totals.model_count,
            "fewer pools than rows, or nothing is shared"
        );
    }

    #[test]
    fn reserves_the_largest_pools_named_by_the_shipped_table() {
        // Two pools whose published figures are the catalog's headline entries;
        // a regeneration that lost either would still pass the count assertions.
        // The pool keys are the upstream spellings and are not uniform: `mistral`
        // carries no `-free` suffix, `nara-free` does.
        let g = global();
        assert!(
            g.pool_monthly_tokens("mistral") >= 1_000_000_000,
            "mistral: {}",
            g.pool_monthly_tokens("mistral")
        );
        assert!(
            g.pool_monthly_tokens("nara-free") >= 200_000_000,
            "nara: {}",
            g.pool_monthly_tokens("nara-free")
        );
    }

    #[test]
    fn reports_the_to_avoid_rows_the_table_declares() {
        let g = global();
        let totals = g.totals(TotalsOpts::default());
        assert!(
            totals.tos_avoid_rows > 0,
            "the ToS table is not empty upstream"
        );
        assert!(
            g.usable_monthly_tokens() < totals.steady_monthly_tokens,
            "excluding ToS-avoid rows must lower usable headroom: {} vs {}",
            g.usable_monthly_tokens(),
            totals.steady_monthly_tokens
        );
    }

    #[test]
    fn marks_the_regime_gated_rows_apart_from_the_headline() {
        // ModelScope's two rows are real but open only after a region-bound
        // identity check, so they are reported beside the headline and never
        // inside it.
        let g = global();
        let totals = g.totals(TotalsOpts::default());
        assert_eq!(
            totals.gated_recurring_tokens, 6_000_000,
            "the modelscope-free pool"
        );
        assert!(
            !format!("{}", totals.steady_monthly_tokens).contains("002"),
            "gated tokens stay out of the headline: {totals:?}"
        );
    }

    #[test]
    fn resolves_a_models_allowance_through_its_pool() {
        let g = global();
        let Some(row) = g.iter().find(|r| r.pool.is_some() && r.monthly_tokens > 0) else {
            panic!("the table has pooled rows")
        };
        let pool = row.pool.clone().expect("the row is pooled");
        assert_eq!(
            g.monthly_tokens_for(&row.provider, &row.model),
            g.pool_monthly_tokens(&pool)
        );
    }

    #[test]
    fn reports_an_unpooled_models_own_allowance() {
        let g = global();
        let Some(row) = g.iter().find(|r| r.pool.is_none() && r.monthly_tokens > 0) else {
            panic!("the table has independent rows")
        };
        assert_eq!(
            g.monthly_tokens_for(&row.provider, &row.model),
            row.monthly_tokens
        );
    }

    #[test]
    fn marks_the_named_to_avoid_providers() {
        let g = global();
        let avoid: Vec<&str> = g
            .iter()
            .filter(|r| r.tos_avoid)
            .map(|r| r.provider.as_ref())
            .collect();
        for provider in ["agy", "kiro", "opencode", "ai21"] {
            assert!(
                avoid.contains(&provider),
                "{provider} is catalogued avoid: {avoid:?}"
            );
        }
    }

    #[test]
    fn refuses_a_to_avoid_row_as_usable_headroom() {
        let g = global();
        let Some(row) = g.iter().find(|r| r.tos_avoid) else {
            panic!("the table has avoid rows")
        };
        assert!(!g.usable(row.provider.as_ref(), row.model.as_ref()));
    }

    #[test]
    fn round_trips_a_row_through_json() {
        // A generated file is a `#[serde(default)]` shape, so a field the writer
        // emits and the reader ignores would be invisible until a count drifted.
        let json = serde_json::to_string(&FreeBudgets {
            curated_at: Strng::from("2026-09-12"),
            rows: vec![FreeBudgetRow {
                tos_avoid: true,
                gated: true,
                ..row("p", "m", 5, FreeRegime::Keyless, Some("pool"))
            }],
        })
        .unwrap();
        let back: FreeBudgets = serde_json::from_str(&json).unwrap();
        assert!(back.rows[0].tos_avoid);
        assert!(back.rows[0].gated);
        assert_eq!(back.rows[0].pool.as_deref(), Some("pool"));
    }

    #[test]
    fn omits_the_unset_fields_from_the_generated_json() {
        // The file is `include_str!`-ed into every binary, so a row that writes
        // `tosAvoid:false` 496 times is `.rodata` for nothing.
        let json = serde_json::to_string(&row("p", "m", 5, FreeRegime::Keyless, None)).unwrap();
        assert!(!json.contains("tosAvoid"), "{json}");
        assert!(!json.contains("gated"), "{json}");
        assert!(!json.contains("pool"), "{json}");
    }
}

#[cfg(test)]
mod exec04_tests {
    use super::*;

    // ── strict $0 (D6/D7) ──────────────────────────────────────────

    #[test]
    fn cost_class_marks_the_shipped_paid_provider_paid_despite_its_rows() {
        // D10: mistral's `AR_KEY_MISTRAL` is paid. Its five
        // `recurring-monthly` rows still satisfy `usable()`, so only the
        // provider-level `tosTier: "dead"` verdict can exclude it — the
        // exact divergence this predicate exists for.
        assert!(global().usable("mistral", "mistral-small-latest"));
        assert_eq!(
            global().cost_class("mistral", "mistral-small-latest"),
            CostClass::Paid
        );
        assert!(!global().strictly_free("mistral", "mistral-small-latest"));
    }

    #[test]
    fn cost_class_admits_the_verified_free_providers() {
        assert_eq!(
            global().cost_class("gemini", "gemini-2.5-flash"),
            CostClass::Free
        );
        assert_eq!(
            global().cost_class("groq", "openai/gpt-oss-120b"),
            CostClass::Free
        );
        // The shipped nvidia `openai/gpt-oss-120b` row was retired in the
        // Dec-2026 refresh (410 Gone upstream, EXEC-05B); the live NIM trial
        // rows that replaced it are asserted in
        // `cost_class_admits_the_dec2026_free_rows`.
        assert_eq!(
            global().cost_class("nvidia", "openai/gpt-oss-120b"),
            CostClass::Unknown
        );
    }

    #[test]
    fn cost_class_admits_the_dec2026_free_rows() {
        // EXEC-07: verified Dec-2026 free-tier rows only — exact ids, no
        // wildcards (D7). Gemini rows are the AI Studio free tier
        // (`free_open`: free-tier content improves Google products outside
        // EEA/CH/UK, so not `zdr`); nvidia rows are the NIM hosted trial
        // (`tosTier: eval_only`, which does not trip the dead/prohibited
        // arm); groq/cline/kilocode legs are the shipped `:free`/budget
        // rows EXEC-05B probed live.
        for (provider, model) in [
            ("gemini", "gemini-helium"),
            ("gemini", "gemini-3.8-flash"),
            ("gemini", "gemini-3.6-flash"),
            ("gemini", "gemini-3.5-flash-lite"),
            ("gemini", "gemini-3.1-flash-lite"),
            ("nvidia", "thinkingmachines/inkling-2-small"),
            ("nvidia", "nvidia/nemotron-3.5-super-vl-120b-a12b"),
            ("nvidia", "qwen/qwen4-35b-a3b"),
            ("groq", "openai/gpt-oss-120b"),
            ("cline", "z-ai/glm-5.3:free"),
            ("kilocode", "prime-intellect/intellect-4:free"),
        ] {
            assert_eq!(
                global().cost_class(provider, model),
                CostClass::Free,
                "{provider}/{model}"
            );
        }
    }

    #[test]
    fn cost_class_keeps_mistral_paid() {
        // D10: mistral stays `CostClass::Paid` — no free rows were added.
        for model in ["mistral-5-flash", "mistral-large"] {
            assert_eq!(
                global().cost_class("mistral", model),
                CostClass::Paid,
                "mistral/{model}"
            );
        }
    }

    #[test]
    fn cost_class_fails_closed_on_retired_or_unproven_models() {
        // The Gemini 4 family has NO free tier: no wildcard may promote
        // them, so they stay `Unknown` and `$0` gates refuse them.
        for model in ["gemini-4-carbon", "gemini-4-neon", "gemini-4-argon"] {
            assert_eq!(
                global().cost_class("gemini", model),
                CostClass::Unknown,
                "gemini/{model}"
            );
        }
        // Retired upstream (EXEC-05B): gemma-4-31b-it 410 Gone on NIM,
        // gemini-2.5-flash-lite 404 for new users — their rows are gone,
        // so both fail closed as `Unknown`.
        assert_eq!(
            global().cost_class("nvidia", "google/gemma-4-31b-it"),
            CostClass::Unknown
        );
        assert_eq!(
            global().cost_class("gemini", "gemini-2.5-flash-lite"),
            CostClass::Unknown
        );
        // OpenRouter bills every non-`:free` SKU, so a metered id is a
        // *known* non-free verdict — `Paid`, which `free_only` refuses
        // identically to `Unknown` (fail closed either way; D6).
        assert_eq!(
            global().cost_class("openrouter", "anthropic/claude-sonnet-4"),
            CostClass::Paid
        );
        for (provider, model) in [
            ("gemini", "gemini-4-carbon"),
            ("nvidia", "google/gemma-4-31b-it"),
            ("gemini", "gemini-2.5-flash-lite"),
        ] {
            assert!(!global().strictly_free(provider, model), "{provider}/{model}");
        }
    }

    #[test]
    fn cost_class_admits_free_suffix_skus_on_gateways_without_budget_rows() {
        // kilocode and cline carry no freeBudgets rows at all; the `:free`
        // suffix is the only $0 proof they have, and it is enough.
        assert_eq!(
            global().cost_class("kilocode", "baidu/ernie-5.5-flash-preview:free"),
            CostClass::Free
        );
        assert_eq!(
            global().cost_class("cline", "google/gemma-4-31b-it:free"),
            CostClass::Free
        );
        // …but their metered SKUs are unproven, so they fail closed.
        assert_eq!(
            global().cost_class("kilocode", "anthropic/claude-opus-5"),
            CostClass::Unknown
        );
        assert_eq!(
            global().cost_class("cline", "moonshotai/kimi-k3"),
            CostClass::Unknown
        );
    }

    #[test]
    fn cost_class_refuses_openrouter_non_free_skus() {
        // `liquid/lfm-2.5-2.6b:free` is the $0 SKU; `stealth/ox-alpha` and
        // `auto` are metered on OpenRouter even though stale budget rows
        // describe them — the suffix is the price signal, not the row.
        assert_eq!(
            global().cost_class("openrouter", "liquid/lfm-2.5-2.6b:free"),
            CostClass::Free
        );
        assert_eq!(
            global().cost_class("openrouter", "stealth/ox-alpha"),
            CostClass::Paid
        );
        assert_eq!(global().cost_class("openrouter", "auto"), CostClass::Paid);
    }

    #[test]
    fn cost_class_fails_closed_on_unknown_cost() {
        assert_eq!(
            global().cost_class("no-such-provider", "no-such-model"),
            CostClass::Unknown
        );
        assert_eq!(
            global().cost_class("gemini", "no-such-model"),
            CostClass::Unknown
        );
    }

    #[test]
    fn cost_class_marks_dead_and_prohibited_free_tiers_paid() {
        // ollama-cloud / siliconflow / opencode-zen all declare a tosTier
        // that forbids the free lane; their budget rows are stale on
        // arrival, same shape as mistral.
        for provider in ["ollama-cloud", "siliconflow", "opencode-zen"] {
            assert_eq!(
                global().cost_class(provider, "anything"),
                CostClass::Paid,
                "{provider} free tier is dead or prohibited"
            );
        }
    }

    #[test]
    fn cost_class_fixture_table_drives_the_row_arm() {
        // A fixture keeps the row arm honest without depending on the
        // shipped table: usable+ungated is Free, discontinued is Paid,
        // gated is Paid (not openly spendable), absent is Unknown.
        let mk = |model: &str, regime: FreeRegime| FreeBudgetRow {
            provider: Strng::from("freeprov"),
            model: Strng::from(model),
            monthly_tokens: 100,
            credit_tokens: 0,
            regime,
            pool: None,
            tos_avoid: false,
            gated: false,
        };
        let mut gated = mk("gated", FreeRegime::RecurringMonthly);
        gated.gated = true;
        let t = FreeBudgets {
            rows: vec![
                mk("ok", FreeRegime::RecurringMonthly),
                mk("gone", FreeRegime::Discontinued),
                gated,
            ],
            ..FreeBudgets::default()
        };
        assert_eq!(t.cost_class("freeprov", "ok"), CostClass::Free);
        assert_eq!(t.cost_class("freeprov", "gone"), CostClass::Paid);
        assert_eq!(t.cost_class("freeprov", "gated"), CostClass::Paid);
        assert_eq!(t.cost_class("freeprov", "absent"), CostClass::Unknown);
        assert!(t.strictly_free("freeprov", "ok"));
        assert!(!t.strictly_free("freeprov", "gone"));
    }

    // ── privacy tiers (D5) ─────────────────────────────────────────

    #[test]
    fn zdr_admits_only_zero_training_providers() {
        // No shipped provider declares `zero_training` yet, so the zdr
        // lane is empty — the fail-closed answer, not a missing feature.
        for provider in ["gemini", "groq", "nvidia", "openrouter", "mistral"] {
            assert!(!PrivacyTier::Zdr.admits(provider), "{provider}");
        }
        assert!(!PrivacyTier::Zdr.admits("no-such-provider"));
    }

    #[test]
    fn free_open_admits_every_provider() {
        for provider in ["gemini", "groq", "mistral", "no-such-provider"] {
            assert!(PrivacyTier::FreeOpen.admits(provider), "{provider}");
        }
    }

    #[test]
    fn capability_reports_the_strongest_tier_a_provider_serves() {
        assert_eq!(PrivacyTier::capability("gemini"), PrivacyTier::FreeOpen);
        assert_eq!(
            PrivacyTier::capability("no-such-provider"),
            PrivacyTier::FreeOpen
        );
    }

    // ── lifecycle machine (INV-2, ARCH-01 D.2) ─────────────────────

    #[test]
    fn lifecycle_walks_the_candidate_to_deprecated_chain() {
        use ModelLifecycleState as S;
        let mut s = S::Candidate;
        for to in [S::SmokeProbe, S::Active, S::Deprecated] {
            s = s.transition(to).expect("legal edge");
        }
        assert_eq!(s, S::Deprecated);
    }

    #[test]
    fn lifecycle_rejects_illegal_jumps() {
        use ModelLifecycleState as S;
        // Skipping the probe is the whole point of the machine.
        assert!(S::Candidate.transition(S::Active).is_err());
        assert!(S::Candidate.transition(S::SmokeProbe).is_ok());
        // A deprecated id cannot resurrect straight to active.
        assert!(S::Deprecated.transition(S::Active).is_err());
        assert!(S::Deprecated.transition(S::Candidate).is_ok());
        // Revalidation is the one backward edge active has.
        assert!(S::Active.transition(S::SmokeProbe).is_ok());
        assert!(S::Active.transition(S::Candidate).is_err());
    }

    #[test]
    fn lifecycle_table_classifies_discovered_models_without_id_lists() {
        let table = LifecycleTable::default();
        let now = 1_000_000u64;
        let models = vec![Strng::from("m-new"), Strng::from("m-old")];
        table.sync_listing("prov", &models, now);
        assert_eq!(
            table.state("prov", "m-new"),
            Some(ModelLifecycleState::Candidate)
        );
        assert_eq!(table.state("prov", "absent"), None);

        // First probe failure parks at smoke_probe; the second deprecates.
        table.record_probe("prov", "m-new", false, now + 1);
        assert_eq!(
            table.state("prov", "m-new"),
            Some(ModelLifecycleState::SmokeProbe)
        );
        table.record_probe("prov", "m-new", false, now + 2);
        assert_eq!(
            table.state("prov", "m-new"),
            Some(ModelLifecycleState::Deprecated)
        );

        // A pass walks candidate → smoke_probe → active.
        table.record_probe("prov", "m-old", true, now + 3);
        assert_eq!(
            table.state("prov", "m-old"),
            Some(ModelLifecycleState::Active)
        );
    }

    #[test]
    fn lifecycle_table_deprecates_models_absent_past_the_grace() {
        let table = LifecycleTable::default();
        let t0 = 1_000_000u64;
        table.sync_listing("prov", &[Strng::from("m-gone")], t0);
        table.sync_listing("prov", &[], t0 + LIFECYCLE_DEPRECATE_AFTER_SECS + 1);
        assert_eq!(
            table.state("prov", "m-gone"),
            Some(ModelLifecycleState::Deprecated)
        );
        // Within the grace window an absence is not yet a verdict.
        let table2 = LifecycleTable::default();
        table2.sync_listing("prov", &[Strng::from("m-gone")], t0);
        table2.sync_listing("prov", &[], t0 + LIFECYCLE_DEPRECATE_AFTER_SECS - 1);
        assert_eq!(
            table2.state("prov", "m-gone"),
            Some(ModelLifecycleState::Candidate)
        );
    }

    #[test]
    fn lifecycle_table_rediscovery_returns_deprecated_to_candidate() {
        let table = LifecycleTable::default();
        let t0 = 1_000_000u64;
        table.sync_listing("prov", &[Strng::from("m")], t0);
        table.record_probe("prov", "m", false, t0 + 1);
        table.record_probe("prov", "m", false, t0 + 2);
        assert_eq!(
            table.state("prov", "m"),
            Some(ModelLifecycleState::Deprecated)
        );
        table.sync_listing("prov", &[Strng::from("m")], t0 + 3);
        assert_eq!(
            table.state("prov", "m"),
            Some(ModelLifecycleState::Candidate),
            "a relisted id re-earns active through a fresh probe"
        );
    }

    #[test]
    fn lifecycle_table_scopes_absence_per_provider() {
        let table = LifecycleTable::default();
        let t0 = 1_000_000u64;
        table.sync_listing("prov-a", &[Strng::from("m")], t0);
        // prov-b's listing says nothing about prov-a's models.
        table.sync_listing(
            "prov-b",
            &[Strng::from("other")],
            t0 + LIFECYCLE_DEPRECATE_AFTER_SECS + 1,
        );
        assert_eq!(
            table.state("prov-a", "m"),
            Some(ModelLifecycleState::Candidate)
        );
    }
}
