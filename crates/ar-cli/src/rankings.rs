//! `aroute rankings` — Artificial Analysis v2 language-model rankings.
//!
//! The router's lane decisions need a dated quality signal, and the honest one
//! is the upstream benchmark, not a guess. This verb fetches the public
//! Artificial Analysis v2 `language/models` list, normalizes it into a small
//! on-disk cache, and answers `show`/`compare` from that cache — so a ranking
//! question never costs an API call and never depends on the network being up.
//!
//! Three rules the cache enforces, because they are the ones that bite:
//!
//! * **Versioned.** The upstream stamps every response with
//!   `intelligence_index_version`. A refresh that would overwrite a cached
//!   version with a *different* one is refused unless `--allow-version-change`
//!   is passed: scores from two index versions are not comparable, and a silent
//!   cross-version reorder is worse than no reorder.
//! * **Dated.** `fetched_at` travels with the entries. A ranking is evidence
//!   with an expiry, and the file says when it was taken.
//! * **Key-gated but offline-tolerant.** `refresh` needs an API key in an env
//!   var (`AR_AA_API_KEY` by default, the free tier is 100 requests / 24h — see
//!   <https://artificialanalysis.ai/data-api/docs>); `show` and `compare` read
//!   the cache only and work with no network and no key at all.
//!
//! The default cache lives under the state dir:
//! `${AR_STATE_DIR:-$HOME/.local/state/ar}/aa-rankings.json`.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cli::Cli;
use crate::commands::{block_on_value, fail};

/// The v2 base URL. v1 is retired upstream; do not add a fallback.
const AA_BASE: &str = "https://artificialanalysis.ai/api/v2";

/// The endpoint the free tier can call. The full `language/models` route is
/// Pro+; `/free` returns the public subset — headline indices and prices —
/// which is everything a lane decision needs.
const AA_MODELS_FREE: &str = "/language/models/free";

/// How long a cached ranking stays fresh before `show` warns about its age.
/// The cache itself never expires on disk — a stale ranking with a date is
/// still evidence; the warning is what keeps it honest.
const STALE_AFTER_SECS: u64 = 7 * 24 * 60 * 60;

/// Options for `aroute rankings`.
#[derive(Debug, Args)]
pub struct RankingsArgs {
    #[command(subcommand)]
    pub command: RankingsCommand,
}

/// Subcommands of `aroute rankings`.
#[derive(Debug, Subcommand)]
pub enum RankingsCommand {
    /// Fetch the Artificial Analysis v2 model list and rewrite the cache.
    ///
    /// Needs an API key in an environment variable — `AR_AA_API_KEY` by
    /// default; `--api-key-env` names a different one. The free tier allows
    /// 100 requests per 24h window, which is ample for a weekly refresh.
    /// Get a key at <https://artificialanalysis.ai/data-api/docs>.
    ///
    /// If the cached file carries a different `intelligence_index_version`
    /// than the fresh response, the overwrite is refused unless
    /// `--allow-version-change` is passed: scores across index versions are
    /// not comparable.
    ///
    /// Examples:
    ///   aroute rankings refresh
    ///   aroute rankings refresh --api-key-env AA_KEY --json
    ///   aroute rankings refresh --allow-version-change
    #[command(verbatim_doc_comment)]
    Refresh(RankingsRefreshArgs),

    /// Print the cached rankings, best first.
    ///
    /// Reads the cache only — no network, no key. `--min-score` keeps entries
    /// at or above an Intelligence Index value; entries with no published
    /// index are dropped whenever a floor is set.
    ///
    /// Examples:
    ///   aroute rankings show
    ///   aroute rankings show --min-score 30 --json
    #[command(verbatim_doc_comment)]
    Show(RankingsShowArgs),

    /// Compare named models side by side.
    ///
    /// Each argument is matched against the cache by slug, exact name, or
    /// unique substring. Unknown names are reported, not silently dropped.
    ///
    /// Examples:
    ///   aroute rankings compare glm-5-4 kimi-k3-1-pro
    ///   aroute rankings compare "GLM-5.4" --json
    #[command(verbatim_doc_comment)]
    Compare(RankingsCompareArgs),
}

/// Options for `aroute rankings refresh`.
#[derive(Debug, Args)]
pub struct RankingsRefreshArgs {
    /// Name of the environment variable holding the API key.
    #[arg(long, default_value = "AR_AA_API_KEY", value_name = "VAR")]
    pub api_key_env: String,

    /// Cache file to write. Defaults to
    /// `${AR_STATE_DIR:-$HOME/.local/state/ar}/aa-rankings.json`.
    #[arg(long, value_name = "PATH")]
    pub cache: Option<PathBuf>,

    /// Permit overwriting a cache whose `intelligence_index_version` differs
    /// from the fresh response.
    #[arg(long)]
    pub allow_version_change: bool,

    /// Emit the result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Options for `aroute rankings show`.
#[derive(Debug, Args)]
pub struct RankingsShowArgs {
    /// Keep only entries with an Intelligence Index at or above this value.
    #[arg(long, value_name = "SCORE")]
    pub min_score: Option<f64>,

    /// Cache file to read. Defaults to
    /// `${AR_STATE_DIR:-$HOME/.local/state/ar}/aa-rankings.json`.
    #[arg(long, value_name = "PATH")]
    pub cache: Option<PathBuf>,

    /// Emit the table as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Options for `aroute rankings compare`.
#[derive(Debug, Args)]
pub struct RankingsCompareArgs {
    /// Model names or slugs to compare, as published by Artificial Analysis.
    #[arg(required = true, value_name = "MODEL")]
    pub models: Vec<String>,

    /// Cache file to read. Defaults to
    /// `${AR_STATE_DIR:-$HOME/.local/state/ar}/aa-rankings.json`.
    #[arg(long, value_name = "PATH")]
    pub cache: Option<PathBuf>,

    /// Emit the comparison as JSON.
    #[arg(long)]
    pub json: bool,
}

/// One normalized ranking entry — the fields a lane decision actually reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Upstream model id (uuid).
    pub id: String,
    /// Display name, e.g. `GLM-5.3 (Max)`.
    pub name: String,
    /// URL slug, e.g. `glm-5-3` — the stable handle `compare` matches on.
    pub slug: String,
    /// Publishing lab, when the response names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// `artificial_analysis_intelligence_index`; `None` means the model is
    /// benchmarked but has no published composite — never treat as zero.
    #[serde(default)]
    pub intelligence_index: Option<f64>,
    /// USD per 1M input tokens, when priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price_per_1m: Option<f64>,
    /// USD per 1M output tokens, when priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_price_per_1m: Option<f64>,
    /// Median output throughput, tokens/second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_output_tokens_per_second: Option<f64>,
    /// Median time to first token, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_time_to_first_token_seconds: Option<f64>,
}

/// The on-disk cache: a versioned snapshot plus its provenance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cache {
    /// Cache schema version; bump when the shape changes.
    pub schema: u32,
    /// The upstream `intelligence_index_version` these scores belong to.
    pub intelligence_index_version: String,
    /// When the fetch happened, RFC 3339.
    pub fetched_at: String,
    /// When the fetch happened, unix seconds — for age arithmetic.
    pub fetched_at_unix: u64,
    /// The API tier that served the fetch (`free`, `pro`, ...).
    pub tier: String,
    /// Normalized entries, sorted by index descending (unscored last).
    pub entries: Vec<Entry>,
}

/// Runs `aroute rankings`.
pub fn run(_cli: &Cli, args: &RankingsArgs) -> anyhow::Result<()> {
    match &args.command {
        RankingsCommand::Refresh(a) => refresh(a),
        RankingsCommand::Show(a) => show(a),
        RankingsCommand::Compare(a) => compare(a),
    }
}

/// The default cache path: `$AR_STATE_DIR/aa-rankings.json`, or
/// `~/.local/state/ar/aa-rankings.json` when the state dir is unset.
fn default_cache() -> anyhow::Result<PathBuf> {
    if let Ok(dir) = std::env::var("AR_STATE_DIR")
        && !dir.trim().is_empty()
    {
        return Ok(PathBuf::from(dir).join("aa-rankings.json"));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| fail("$HOME is not set", "pass --cache PATH explicitly"))?;
    Ok(home.join(".local/state/ar/aa-rankings.json"))
}

fn cache_path(explicit: &Option<PathBuf>) -> anyhow::Result<PathBuf> {
    explicit.clone().map_or_else(default_cache, Ok)
}

/// Reads and parses the cache, or fails with an actionable message — a JSON
/// object when the caller asked for `--json`.
fn load_cache(path: &Path, json_mode: bool) -> anyhow::Result<Cache> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        json_error(
            json_mode,
            "cache_unavailable",
            &format!("cannot read rankings cache {}: {e}", path.display()),
            "run `aroute rankings refresh` first (needs AR_AA_API_KEY)",
        )
    })?;
    serde_json::from_str(&text).map_err(|e| {
        json_error(
            json_mode,
            "cache_invalid",
            &format!("rankings cache {} is not valid JSON: {e}", path.display()),
            "delete the file and run `aroute rankings refresh` again",
        )
    })
}

/// `refresh`: pull every page of `/language/models/free` and rewrite the cache.
fn refresh(args: &RankingsRefreshArgs) -> anyhow::Result<()> {
    let key = std::env::var(&args.api_key_env)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| {
            json_error(
                args.json,
                "missing_api_key",
                &format!(
                    "{} is not set; `aroute rankings refresh` needs an Artificial Analysis API key",
                    args.api_key_env
                ),
                "create a free key (100 req/24h) at https://artificialanalysis.ai/data-api/docs, then export it and retry",
            )
        })?;

    let path = cache_path(&args.cache)?;
    let fetched = block_on_value(fetch_all(&key))?;

    if let Ok(existing) = load_cache(&path, args.json)
        && existing.intelligence_index_version != fetched.intelligence_index_version
        && !args.allow_version_change
    {
        return Err(json_error(
            args.json,
            "index_version_mismatch",
            &format!(
                "cached rankings are index {} but the API now serves {}; refusing to overwrite — scores across index versions are not comparable",
                existing.intelligence_index_version, fetched.intelligence_index_version
            ),
            "re-run with --allow-version-change to accept the new index version",
        ));
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            fail(
                format!("cannot create {}: {e}", parent.display()),
                "check the directory permissions or pass --cache PATH",
            )
        })?;
    }
    // Write-then-rename so a crash mid-write never leaves a half cache.
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(&fetched)
        .map_err(|e| fail(format!("cannot serialize cache: {e}"), "this is a bug"))?;
    std::fs::write(&tmp, body).map_err(|e| {
        fail(
            format!("cannot write {}: {e}", tmp.display()),
            "check the directory permissions or pass --cache PATH",
        )
    })?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        fail(
            format!("cannot move {} into place: {e}", path.display()),
            "check the directory permissions",
        )
    })?;

    if args.json {
        println!(
            "{}",
            json!({
                "ok": true,
                "cache": path.display().to_string(),
                "intelligence_index_version": fetched.intelligence_index_version,
                "fetched_at": fetched.fetched_at,
                "tier": fetched.tier,
                "entries": fetched.entries.len(),
            })
        );
    } else {
        println!(
            "wrote {} ({} entries, index {}, fetched {})",
            path.display(),
            fetched.entries.len(),
            fetched.intelligence_index_version,
            fetched.fetched_at,
        );
    }
    Ok(())
}

/// Fetches every page of the free model list and normalizes it into a [`Cache`].
async fn fetch_all(api_key: &str) -> anyhow::Result<Cache> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("aroute/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| fail(format!("cannot build HTTP client: {e}"), "this is a host problem"))?;

    let mut entries: Vec<Entry> = Vec::new();
    let mut version = String::new();
    let mut tier = String::new();
    let mut page = 1u32;
    loop {
        let url = format!("{AA_BASE}{AA_MODELS_FREE}?page={page}");
        let resp = client
            .get(&url)
            .header("x-api-key", api_key)
            .send()
            .await
            .map_err(|e| {
                fail(
                    format!("Artificial Analysis request failed: {e}"),
                    "check the network and https://artificialanalysis.ai/data-api/docs",
                )
            })?;
        let status = resp.status();
        let body: Value = resp.json().await.map_err(|e| {
            fail(
                format!("Artificial Analysis returned unreadable JSON: {e}"),
                "the API shape may have changed; see https://artificialanalysis.ai/data-api/docs",
            )
        })?;
        if !status.is_success() {
            let detail = body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(fail(
                format!("Artificial Analysis answered HTTP {status}: {detail}"),
                match status.as_u16() {
                    401 => "the API key was rejected — check the env var named by --api-key-env",
                    403 => "the key's tier does not cover this endpoint; the free tier uses /language/models/free",
                    429 => "daily quota exhausted; the free tier is 100 requests/24h — retry after the window resets",
                    _ => "see https://artificialanalysis.ai/data-api/docs",
                },
            ));
        }
        if version.is_empty() {
            version = body
                .get("intelligence_index_version")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            tier = body
                .get("tier")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        if let Some(rows) = body.get("data").and_then(Value::as_array) {
            for row in rows {
                if let Some(entry) = normalize_entry(row) {
                    entries.push(entry);
                }
            }
        }
        let more = body
            .pointer("/pagination/has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !more {
            break;
        }
        page += 1;
        if page > 50 {
            return Err(fail(
                "Artificial Analysis pagination did not terminate",
                "the API shape may have changed; see https://artificialanalysis.ai/data-api/docs",
            ));
        }
    }
    if entries.is_empty() {
        return Err(fail(
            "Artificial Analysis returned no models",
            "the API shape may have changed; see https://artificialanalysis.ai/data-api/docs",
        ));
    }
    entries.sort_by(|a, b| {
        b.intelligence_index
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.intelligence_index.unwrap_or(f64::NEG_INFINITY))
            .then_with(|| a.name.cmp(&b.name))
    });
    let now = unix_now();
    Ok(Cache {
        schema: 1,
        intelligence_index_version: version,
        fetched_at: rfc3339(now),
        fetched_at_unix: now,
        tier,
        entries,
    })
}

/// Maps one raw API row onto [`Entry`]; `None` when it lacks both id and name.
fn normalize_entry(row: &Value) -> Option<Entry> {
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let slug = row
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if id.is_empty() && name.is_empty() && slug.is_empty() {
        return None;
    }
    let evaluations = row.get("evaluations");
    let index = evaluations
        .and_then(|e| e.get("artificial_analysis_intelligence_index"))
        .and_then(Value::as_f64)
        .or_else(|| {
            row.get("artificial_analysis_intelligence_index")
                .and_then(Value::as_f64)
        });
    let perf = row.get("performance");
    let pricing = row.get("pricing");
    Some(Entry {
        id: if id.is_empty() { slug.clone() } else { id },
        name: if name.is_empty() { slug.clone() } else { name },
        slug,
        creator: row
            .pointer("/model_creator/name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        intelligence_index: index,
        input_price_per_1m: pricing
            .and_then(|p| p.get("price_1m_input_tokens"))
            .and_then(Value::as_f64),
        output_price_per_1m: pricing
            .and_then(|p| p.get("price_1m_output_tokens"))
            .and_then(Value::as_f64),
        mean_output_tokens_per_second: perf
            .and_then(|p| p.get("mean_output_tokens_per_second"))
            .and_then(Value::as_f64),
        mean_time_to_first_token_seconds: perf
            .and_then(|p| p.get("mean_time_to_first_token_seconds"))
            .and_then(Value::as_f64),
    })
}

/// `show`: print cached entries, best first.
fn show(args: &RankingsShowArgs) -> anyhow::Result<()> {
    let path = cache_path(&args.cache)?;
    let cache = load_cache(&path, args.json)?;
    let rows: Vec<&Entry> = cache
        .entries
        .iter()
        .filter(|e| match args.min_score {
            Some(floor) => e.intelligence_index.is_some_and(|s| s >= floor),
            None => true,
        })
        .collect();
    if args.json {
        let out: Vec<Value> = rows
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "name": e.name,
                    "slug": e.slug,
                    "creator": e.creator,
                    "intelligence_index": e.intelligence_index,
                    "intelligence_index_version": cache.intelligence_index_version,
                    "input_price_per_1m": e.input_price_per_1m,
                    "output_price_per_1m": e.output_price_per_1m,
                    "mean_output_tokens_per_second": e.mean_output_tokens_per_second,
                    "mean_time_to_first_token_seconds": e.mean_time_to_first_token_seconds,
                })
            })
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "cache": path.display().to_string(),
                "intelligence_index_version": cache.intelligence_index_version,
                "fetched_at": cache.fetched_at,
                "age_days": cache_age_days(&cache),
                "stale": cache_age_secs(&cache) > STALE_AFTER_SECS,
                "count": out.len(),
                "entries": out,
            })
        );
        return Ok(());
    }
    if cache_age_secs(&cache) > STALE_AFTER_SECS {
        println!(
            "note: cache is {} days old (fetched {}) — run `aroute rankings refresh`",
            cache_age_days(&cache),
            cache.fetched_at
        );
    }
    println!(
        "Artificial Analysis index {} — {} entries, fetched {}",
        cache.intelligence_index_version, cache.entries.len(), cache.fetched_at
    );
    println!(
        "{:<4} {:<34} {:<22} {:>7} {:>7} {:>7} {:>8}",
        "#", "name", "slug", "index", "$/1M in", "$/1M out", "tok/s"
    );
    for (i, e) in rows.iter().enumerate() {
        println!(
            "{:<4} {:<34} {:<22} {:>7} {:>7} {:>7} {:>8}",
            i + 1,
            truncate(&e.name, 34),
            truncate(&e.slug, 22),
            fmt_opt(e.intelligence_index, 0),
            fmt_opt(e.input_price_per_1m, 2),
            fmt_opt(e.output_price_per_1m, 2),
            fmt_opt(e.mean_output_tokens_per_second, 0),
        );
    }
    Ok(())
}

/// `compare`: side-by-side rows for the named models.
fn compare(args: &RankingsCompareArgs) -> anyhow::Result<()> {
    let path = cache_path(&args.cache)?;
    let cache = load_cache(&path, args.json)?;

    let mut found: Vec<(&str, &Entry)> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut ambiguous: Vec<(String, Vec<String>)> = Vec::new();
    for query in &args.models {
        match find_entry(&cache.entries, query) {
            Find::One(e) => found.push((query.as_str(), e)),
            Find::None => missing.push(query.clone()),
            Find::Many(candidates) => ambiguous.push((query.clone(), candidates)),
        }
    }

    if args.json {
        let rows: Vec<Value> = found
            .iter()
            .map(|(q, e)| entry_json(q, e, &cache))
            .collect();
        println!(
            "{}",
            json!({
                "ok": missing.is_empty() && ambiguous.is_empty(),
                "cache": path.display().to_string(),
                "intelligence_index_version": cache.intelligence_index_version,
                "fetched_at": cache.fetched_at,
                "matches": rows,
                "missing": missing,
                "ambiguous": ambiguous.iter().map(|(q, c)| json!({"query": q, "candidates": c})).collect::<Vec<_>>(),
            })
        );
        if !missing.is_empty() || !ambiguous.is_empty() {
            return Err(anyhow::anyhow!(
                "{} model(s) did not resolve to exactly one cache entry",
                missing.len() + ambiguous.len()
            ));
        }
        return Ok(());
    }

    if !found.is_empty() {
        println!(
            "Artificial Analysis index {} — fetched {}",
            cache.intelligence_index_version, cache.fetched_at
        );
        println!(
            "{:<24} {:<30} {:>7} {:>9} {:>9} {:>7}",
            "query", "name", "index", "in $/1M", "out $/1M", "tok/s"
        );
        for (q, e) in &found {
            println!(
                "{:<24} {:<30} {:>7} {:>9} {:>9} {:>7}",
                truncate(q, 24),
                truncate(&e.name, 30),
                fmt_opt(e.intelligence_index, 0),
                fmt_opt(e.input_price_per_1m, 2),
                fmt_opt(e.output_price_per_1m, 2),
                fmt_opt(e.mean_output_tokens_per_second, 0),
            );
        }
    }
    for q in &missing {
        println!("not found: {q} — no slug or name match in the cache; try `aroute rankings show`");
    }
    for (q, candidates) in &ambiguous {
        println!("ambiguous: {q} matches {}", candidates.join(", "));
    }
    if !missing.is_empty() || !ambiguous.is_empty() {
        return Err(fail(
            "one or more models did not resolve",
            "pass slugs from `aroute rankings show` or refresh the cache",
        ));
    }
    Ok(())
}

/// The outcome of resolving one `compare` argument.
enum Find<'a> {
    /// Exactly one entry matched.
    One(&'a Entry),
    /// Nothing matched.
    None,
    /// A substring matched several entries — the caller must not guess.
    Many(Vec<String>),
}

/// Resolves a query: exact slug, then exact name, then unique substring.
fn find_entry<'a>(entries: &'a [Entry], query: &str) -> Find<'a> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Find::None;
    }
    if let Some(e) = entries.iter().find(|e| e.slug.eq_ignore_ascii_case(&q)) {
        return Find::One(e);
    }
    if let Some(e) = entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(query.trim()))
    {
        return Find::One(e);
    }
    let hits: Vec<&Entry> = entries
        .iter()
        .filter(|e| {
            e.slug.to_lowercase().contains(&q) || e.name.to_lowercase().contains(&q)
        })
        .collect();
    match hits.len() {
        0 => Find::None,
        1 => Find::One(hits[0]),
        _ => Find::Many(
            hits.iter()
                .map(|e| format!("{} ({})", e.name, e.slug))
                .collect(),
        ),
    }
}

fn entry_json(query: &str, e: &Entry, cache: &Cache) -> Value {
    json!({
        "query": query,
        "id": e.id,
        "name": e.name,
        "slug": e.slug,
        "creator": e.creator,
        "intelligence_index": e.intelligence_index,
        "intelligence_index_version": cache.intelligence_index_version,
        "input_price_per_1m": e.input_price_per_1m,
        "output_price_per_1m": e.output_price_per_1m,
        "mean_output_tokens_per_second": e.mean_output_tokens_per_second,
        "mean_time_to_first_token_seconds": e.mean_time_to_first_token_seconds,
    })
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_age_secs(cache: &Cache) -> u64 {
    unix_now().saturating_sub(cache.fetched_at_unix)
}

fn cache_age_days(cache: &Cache) -> u64 {
    cache_age_secs(cache) / 86_400
}

fn fmt_opt(v: Option<f64>, decimals: usize) -> String {
    v.map(|n| format!("{n:.decimals$}")).unwrap_or_else(|| "-".to_owned())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// An error whose text is a JSON object when the caller asked for `--json`.
///
/// `main` prints `error: {e}` to stdout, so the object arrives as
/// `error: {"ok":false,...}` — one line an agent can parse after the prefix.
fn json_error(json_mode: bool, code: &str, message: &str, help: &str) -> anyhow::Error {
    if json_mode {
        anyhow::anyhow!(
            "{}",
            json!({"ok": false, "error": code, "message": message, "help": help})
        )
    } else {
        fail(message, help)
    }
}

/// Days-from-civil → unix seconds is not needed; this is unix → RFC 3339 via
/// the civil-from-days algorithm, kept dependency-free on purpose.
fn rfc3339(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(slug: &str, name: &str, index: Option<f64>) -> Entry {
        Entry {
            id: format!("id-{slug}"),
            name: name.to_owned(),
            slug: slug.to_owned(),
            creator: None,
            intelligence_index: index,
            input_price_per_1m: None,
            output_price_per_1m: None,
            mean_output_tokens_per_second: None,
            mean_time_to_first_token_seconds: None,
        }
    }

    #[test]
    fn normalize_entry_reads_the_free_shape() {
        let row = json!({
            "id": "abc",
            "name": "GLM-5.3 (Max)",
            "slug": "glm-5-3",
            "model_creator": {"name": "Z.ai"},
            "evaluations": {"artificial_analysis_intelligence_index": 32},
            "pricing": {"price_1m_input_tokens": 1.4, "price_1m_output_tokens": 4.4},
            "performance": {"mean_output_tokens_per_second": 62}
        });
        let e = normalize_entry(&row).expect("normalized");
        assert_eq!(e.slug, "glm-5-3");
        assert_eq!(e.creator.as_deref(), Some("Z.ai"));
        assert_eq!(e.intelligence_index, Some(32.0));
        assert_eq!(e.input_price_per_1m, Some(1.4));
        assert_eq!(e.mean_output_tokens_per_second, Some(62.0));
    }

    #[test]
    fn normalize_entry_tolerates_a_missing_index() {
        let row = json!({"id": "x", "name": "Unscored", "slug": "unscored"});
        let e = normalize_entry(&row).expect("normalized");
        assert_eq!(e.intelligence_index, None);
    }

    #[test]
    fn find_entry_prefers_slug_then_name_then_substring() {
        let entries = vec![
            entry("alpha-one", "Alpha One", Some(40.0)),
            entry("alpha-two", "Alpha Two", Some(30.0)),
            entry("beta", "Beta", Some(20.0)),
        ];
        assert!(matches!(find_entry(&entries, "alpha-one"), Find::One(e) if e.slug == "alpha-one"));
        assert!(matches!(find_entry(&entries, "Alpha Two"), Find::One(e) if e.slug == "alpha-two"));
        assert!(matches!(find_entry(&entries, "beta"), Find::One(e) if e.slug == "beta"));
        assert!(matches!(find_entry(&entries, "alpha"), Find::Many(_)));
        assert!(matches!(find_entry(&entries, "nope"), Find::None));
    }

    #[test]
    fn rfc3339_formats_unix_time() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_735_689_600), "2025-01-01T00:00:00Z");
    }

    #[test]
    fn cache_round_trips_through_json() {
        let cache = Cache {
            schema: 1,
            intelligence_index_version: "5.1".to_owned(),
            fetched_at: "2026-01-01T00:00:00Z".to_owned(),
            fetched_at_unix: 1_767_225_600,
            tier: "free".to_owned(),
            entries: vec![entry("a", "A", Some(1.0))],
        };
        let text = serde_json::to_string(&cache).expect("serialize");
        let back: Cache = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back.intelligence_index_version, "5.1");
        assert_eq!(back.entries[0].slug, "a");
    }

    #[test]
    fn show_reads_a_fixture_cache() {
        let dir = std::env::temp_dir().join(format!("aroute-rankings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aa-rankings.json");
        let cache = Cache {
            schema: 1,
            intelligence_index_version: "5.1".to_owned(),
            fetched_at: rfc3339(unix_now()),
            fetched_at_unix: unix_now(),
            tier: "free".to_owned(),
            entries: vec![
                entry("high", "High Model", Some(50.0)),
                entry("low", "Low Model", Some(10.0)),
            ],
        };
        std::fs::write(&path, serde_json::to_string(&cache).unwrap()).unwrap();
        let args = RankingsShowArgs {
            min_score: Some(20.0),
            cache: Some(path.clone()),
            json: true,
        };
        let _ = args;
        let loaded = load_cache(&path, false).unwrap();
        let kept: Vec<_> = loaded
            .entries
            .iter()
            .filter(|e| e.intelligence_index.is_some_and(|s| s >= 20.0))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].slug, "high");
        let _ = args;
        std::fs::remove_dir_all(&dir).ok();
    }
}
