//! Append-only, payload-free router telemetry persistence.
//!
//! Chain and dispatch rows are inserted together in one transaction. Late body
//! phases are separate observations, never updates to the append-only rows.
//! Usage correlation is opt-in; legacy response recording writes SQL NULL.

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::error::TokenError;
use crate::ledger::{Entry, Ledger, Who, has_column};
use crate::meta::ResponseMeta;
use crate::pricing::PricingTable;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS request_chains (
    trace_id TEXT NOT NULL,
    chain_id TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    wall_started_unix_ms INTEGER NOT NULL,
    ended_us INTEGER,
    outcome TEXT,
    attempts INTEGER NOT NULL,
    dispatches INTEGER NOT NULL,
    serving_dispatch_seq INTEGER,
    serving_target_index INTEGER,
    status INTEGER,
    provider TEXT,
    model TEXT,
    classifier_rule TEXT,
    PRIMARY KEY (trace_id, chain_id)
);
CREATE TABLE IF NOT EXISTS router_dispatches (
    trace_id TEXT NOT NULL,
    chain_id TEXT NOT NULL,
    dispatch_seq INTEGER NOT NULL,
    chain_attempt INTEGER NOT NULL,
    target_index INTEGER NOT NULL,
    role TEXT NOT NULL,
    kind TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    started_us INTEGER NOT NULL,
    headers_us INTEGER,
    response_us INTEGER,
    first_byte_us INTEGER,
    completed_us INTEGER,
    dropped_us INTEGER,
    outcome TEXT NOT NULL,
    status INTEGER,
    classifier_rule TEXT,
    PRIMARY KEY (trace_id, chain_id, dispatch_seq),
    FOREIGN KEY (trace_id, chain_id) REFERENCES request_chains(trace_id, chain_id)
);
CREATE INDEX IF NOT EXISTS router_dispatches_by_chain
    ON router_dispatches(trace_id, chain_id, dispatch_seq);
CREATE TABLE IF NOT EXISTS dispatch_phase_observations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    trace_id TEXT NOT NULL,
    chain_id TEXT NOT NULL,
    dispatch_seq INTEGER NOT NULL,
    phase TEXT NOT NULL,
    offset_us INTEGER NOT NULL,
    observed_unix_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS dispatch_phase_by_dispatch
    ON dispatch_phase_observations(trace_id, chain_id, dispatch_seq, id);
CREATE TRIGGER IF NOT EXISTS request_chains_no_update BEFORE UPDATE ON request_chains
    BEGIN SELECT RAISE(ABORT, 'request chain telemetry is append-only'); END;
CREATE TRIGGER IF NOT EXISTS request_chains_no_delete BEFORE DELETE ON request_chains
    BEGIN SELECT RAISE(ABORT, 'request chain telemetry is append-only'); END;
CREATE TRIGGER IF NOT EXISTS router_dispatches_no_update BEFORE UPDATE ON router_dispatches
    BEGIN SELECT RAISE(ABORT, 'router dispatch telemetry is append-only'); END;
CREATE TRIGGER IF NOT EXISTS router_dispatches_no_delete BEFORE DELETE ON router_dispatches
    BEGIN SELECT RAISE(ABORT, 'router dispatch telemetry is append-only'); END;
CREATE TRIGGER IF NOT EXISTS dispatch_phase_no_update BEFORE UPDATE ON dispatch_phase_observations
    BEGIN SELECT RAISE(ABORT, 'dispatch phase telemetry is append-only'); END;
CREATE TRIGGER IF NOT EXISTS dispatch_phase_no_delete BEFORE DELETE ON dispatch_phase_observations
    BEGIN SELECT RAISE(ABORT, 'dispatch phase telemetry is append-only'); END;
";

const MIGRATE_USAGE_TRACE: &str = "ALTER TABLE usage ADD COLUMN trace_id TEXT;";
const MIGRATE_USAGE_CHAIN: &str = "ALTER TABLE usage ADD COLUMN chain_id TEXT;";
const MIGRATE_USAGE_DISPATCH: &str = "ALTER TABLE usage ADD COLUMN serving_dispatch_seq INTEGER;";

/// Terminal chain outcome label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainOutcome {
    /// Accepted response.
    Succeeded,
    /// Throttled or spent allowance.
    Retry,
    /// Exhausted non-rate-limit chain.
    Failover,
    /// Stopped without an accepted response.
    Aborted,
}

impl ChainOutcome {
    /// Stable storage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Retry => "retry",
            Self::Failover => "failover",
            Self::Aborted => "aborted",
        }
    }
}

/// Configuration lane of a chain leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainTargetRole {
    /// Declared target.
    Target,
    /// Appended pool bench leg.
    Pool,
}

impl ChainTargetRole {
    /// Stable storage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Pool => "pool",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "target" => Some(Self::Target),
            "pool" => Some(Self::Pool),
            _ => None,
        }
    }
}

/// Reason for an actual upstream call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchKind {
    /// Initial target call.
    Target,
    /// Credential retry.
    CredentialRetry,
    /// Short-hint 429 retry.
    IntraRetry,
    /// Field-downgrade retry.
    FieldDowngrade,
    /// Speculative hedge.
    Hedge,
}

impl DispatchKind {
    /// Stable storage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::CredentialRetry => "credential_retry",
            Self::IntraRetry => "intra_retry",
            Self::FieldDowngrade => "field_downgrade",
            Self::Hedge => "hedge",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "target" => Some(Self::Target),
            "credential_retry" => Some(Self::CredentialRetry),
            "intra_retry" => Some(Self::IntraRetry),
            "field_downgrade" => Some(Self::FieldDowngrade),
            "hedge" => Some(Self::Hedge),
            _ => None,
        }
    }
}

/// Router verdict for one actual call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// No terminal verdict yet.
    Pending,
    /// Accepted response.
    Succeeded,
    /// Rejected response.
    Failed,
    /// Cancelled call.
    Aborted,
    /// Transport failure.
    TransportError,
    /// Client disconnect.
    ClientAborted,
    /// Replaced by a retry.
    Superseded,
    /// Lost speculative hedge.
    HedgeAbandoned,
}

impl DispatchOutcome {
    /// Stable storage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::TransportError => "transport_error",
            Self::ClientAborted => "client_aborted",
            Self::Superseded => "superseded",
            Self::HedgeAbandoned => "hedge_abandoned",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "aborted" => Some(Self::Aborted),
            "transport_error" => Some(Self::TransportError),
            "client_aborted" => Some(Self::ClientAborted),
            "superseded" => Some(Self::Superseded),
            "hedge_abandoned" => Some(Self::HedgeAbandoned),
            _ => None,
        }
    }
}

/// A late body-phase observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchPhase {
    /// Upstream headers.
    Headers,
    /// Executor call returned.
    Response,
    /// First body chunk.
    FirstByte,
    /// Body stream ended.
    Completed,
    /// Unfinished body stream dropped.
    Dropped,
}

impl DispatchPhase {
    /// Stable storage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Headers => "headers",
            Self::Response => "response",
            Self::FirstByte => "first_byte",
            Self::Completed => "completed",
            Self::Dropped => "dropped",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "headers" => Some(Self::Headers),
            "response" => Some(Self::Response),
            "first_byte" => Some(Self::FirstByte),
            "completed" => Some(Self::Completed),
            "dropped" => Some(Self::Dropped),
            _ => None,
        }
    }
}

/// One chain row ready for insertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRecord {
    /// Request trace ID, at most 64 chars.
    pub trace_id: String,
    /// Chain invocation ID, at most 64 chars.
    pub chain_id: String,
    /// Client-facing model or combo, at most 160 chars.
    pub requested_model: String,
    /// Unix milliseconds at chain start.
    pub wall_started_unix_ms: i64,
    /// Offset at terminal outcome.
    pub ended_us: Option<u64>,
    /// Terminal outcome.
    pub outcome: Option<ChainOutcome>,
    /// Legacy chain attempts.
    pub attempts: u16,
    /// Actual dispatch calls.
    pub dispatches: u64,
    /// Accepted dispatch sequence.
    pub serving_dispatch_seq: Option<u64>,
    /// Accepted target position.
    pub serving_target_index: Option<usize>,
    /// Terminal status.
    pub status: Option<u16>,
    /// Serving or final provider, bounded to 128 chars.
    pub provider: Option<String>,
    /// Serving or final model, bounded to 160 chars.
    pub model: Option<String>,
    /// Stable classifier rule, bounded to 80 chars.
    pub classifier_rule: Option<String>,
}

/// One actual dispatch row ready for insertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchRecord {
    /// Request trace ID.
    pub trace_id: String,
    /// Chain invocation ID.
    pub chain_id: String,
    /// One-based actual dispatch sequence.
    pub dispatch_seq: u64,
    /// One-based legacy chain attempt.
    pub chain_attempt: u16,
    /// Zero-based target position.
    pub target_index: usize,
    /// Target or pool role.
    pub role: ChainTargetRole,
    /// Dispatch reason.
    pub kind: DispatchKind,
    /// Provider ID, bounded to 128 chars.
    pub provider: String,
    /// Provider-local model, bounded to 160 chars.
    pub model: String,
    /// Start offset in microseconds.
    pub started_us: u64,
    /// Header offset, if observed.
    pub headers_us: Option<u64>,
    /// Executor return offset, if observed.
    pub response_us: Option<u64>,
    /// First body chunk offset, if observed.
    pub first_byte_us: Option<u64>,
    /// Body completion offset, if observed.
    pub completed_us: Option<u64>,
    /// Body drop offset, if observed.
    pub dropped_us: Option<u64>,
    /// Router verdict.
    pub outcome: DispatchOutcome,
    /// Upstream status, if any.
    pub status: Option<u16>,
    /// Stable classifier rule, bounded to 80 chars.
    pub classifier_rule: Option<String>,
}

/// A late append-only phase observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseObservation {
    /// Request trace ID.
    pub trace_id: String,
    /// Chain invocation ID.
    pub chain_id: String,
    /// Actual dispatch sequence.
    pub dispatch_seq: u64,
    /// Observed phase.
    pub phase: DispatchPhase,
    /// Offset from chain start in microseconds.
    pub offset_us: u64,
    /// Unix milliseconds at observation.
    pub observed_unix_ms: i64,
}

/// Wall-clock timing attached to one usage row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageTiming {
    /// End-to-end duration in milliseconds.
    pub duration_ms: u64,
    /// Time to first streamed byte in milliseconds, or zero when unmeasured.
    pub ttft_ms: u64,
}

/// Correlation attached to one usage row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageCorrelation<'a> {
    /// Request trace ID.
    pub trace_id: &'a str,
    /// Chain invocation ID.
    pub chain_id: &'a str,
    /// Accepted dispatch sequence.
    pub serving_dispatch_seq: u64,
}

/// A persisted dispatch row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchRow {
    /// Dispatch facts.
    pub record: DispatchRecord,
}

/// A persisted late phase row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseObservationRow {
    /// Row ID.
    pub id: i64,
    /// Observation facts.
    pub observation: PhaseObservation,
}

/// A persisted usage correlation row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageCorrelationRow {
    /// Usage row ID.
    pub usage_id: i64,
    /// Request trace ID, or None for legacy/uncorrelated rows.
    pub trace_id: Option<String>,
    /// Chain invocation ID, or None for legacy/uncorrelated rows.
    pub chain_id: Option<String>,
    /// Accepted dispatch sequence, or None for legacy/uncorrelated rows.
    pub serving_dispatch_seq: Option<u64>,
}

/// Telemetry validation or persistence failure.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// SQLite failed.
    #[error("telemetry sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Ledger token error.
    #[error("telemetry ledger error: {0}")]
    Token(#[from] TokenError),
    /// An identifier or record failed validation.
    #[error("invalid telemetry record: {0}")]
    Invalid(&'static str),
    /// A referenced chain or dispatch does not exist.
    #[error("telemetry parent row not found")]
    MissingParent,
}

pub(crate) fn migrate(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(SCHEMA)?;
    if !has_column(conn, "usage", "trace_id")? {
        conn.execute_batch(MIGRATE_USAGE_TRACE)?;
    }
    if !has_column(conn, "usage", "chain_id")? {
        conn.execute_batch(MIGRATE_USAGE_CHAIN)?;
    }
    if !has_column(conn, "usage", "serving_dispatch_seq")? {
        conn.execute_batch(MIGRATE_USAGE_DISPATCH)?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS usage_by_correlation ON usage(trace_id, chain_id, serving_dispatch_seq);",
    )?;
    Ok(())
}

impl Ledger {
    /// Reads chain invocation IDs for one HTTP trace in insertion order.
    ///
    /// # Errors
    /// Returns SQLite errors.
    pub fn chain_ids_for_trace(&self, trace_id: &str) -> Result<Vec<String>, TelemetryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT chain_id FROM request_chains WHERE trace_id=?1 ORDER BY rowid")?;
        let rows = stmt.query_map([trace_id], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Inserts one chain and all its dispatch rows in one transaction.
    ///
    /// # Errors
    /// Returns validation or SQLite errors; the transaction rolls back on failure.
    pub fn record_telemetry(
        &self,
        chain: &ChainRecord,
        dispatches: &[DispatchRecord],
    ) -> Result<(), TelemetryError> {
        validate_chain(chain)?;
        if dispatches.len() != usize::try_from(chain.dispatches).unwrap_or(usize::MAX) {
            return Err(TelemetryError::Invalid(
                "dispatch count does not match chain",
            ));
        }
        for dispatch in dispatches {
            validate_dispatch(dispatch, chain)?;
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO request_chains (trace_id, chain_id, requested_model, wall_started_unix_ms, ended_us, outcome, attempts, dispatches, serving_dispatch_seq, serving_target_index, status, provider, model, classifier_rule) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                chain.trace_id,
                chain.chain_id,
                chain.requested_model,
                chain.wall_started_unix_ms,
                chain.ended_us.map(to_i64),
                chain.outcome.map(ChainOutcome::as_str),
                chain.attempts,
                to_i64(chain.dispatches),
                chain.serving_dispatch_seq.map(to_i64),
                chain.serving_target_index.map(to_i64),
                chain.status,
                chain.provider,
                chain.model,
                chain.classifier_rule,
            ],
        )?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO router_dispatches (trace_id,chain_id,dispatch_seq,chain_attempt,target_index,role,kind,provider,model,started_us,headers_us,response_us,first_byte_us,completed_us,dropped_us,outcome,status,classifier_rule) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            )?;
            for dispatch in dispatches {
                stmt.execute(params![
                    dispatch.trace_id,
                    dispatch.chain_id,
                    to_i64(dispatch.dispatch_seq),
                    dispatch.chain_attempt,
                    to_i64(dispatch.target_index),
                    dispatch.role.as_str(),
                    dispatch.kind.as_str(),
                    dispatch.provider,
                    dispatch.model,
                    to_i64(dispatch.started_us),
                    dispatch.headers_us.map(to_i64),
                    dispatch.response_us.map(to_i64),
                    dispatch.first_byte_us.map(to_i64),
                    dispatch.completed_us.map(to_i64),
                    dispatch.dropped_us.map(to_i64),
                    dispatch.outcome.as_str(),
                    dispatch.status,
                    dispatch.classifier_rule,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Appends one late phase observation without mutating existing rows.
    ///
    /// # Errors
    /// Returns validation, missing-parent, or SQLite errors.
    pub fn record_phase_observation(
        &self,
        observation: &PhaseObservation,
    ) -> Result<(), TelemetryError> {
        validate_observation(observation)?;
        let parent = self.conn.query_row(
            "SELECT 1 FROM router_dispatches WHERE trace_id=?1 AND chain_id=?2 AND dispatch_seq=?3",
            params![observation.trace_id, observation.chain_id, to_i64(observation.dispatch_seq)],
            |_| Ok(()),
        ).optional()?;
        if parent.is_none() {
            return Err(TelemetryError::MissingParent);
        }
        self.conn.execute(
            "INSERT INTO dispatch_phase_observations (trace_id,chain_id,dispatch_seq,phase,offset_us,observed_unix_ms) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                observation.trace_id,
                observation.chain_id,
                to_i64(observation.dispatch_seq),
                observation.phase.as_str(),
                to_i64(observation.offset_us),
                observation.observed_unix_ms,
            ],
        )?;
        Ok(())
    }

    /// Records a response with explicit request/attempt correlation.
    ///
    /// # Errors
    /// Returns validation, ledger, or SQLite errors.
    pub fn record_response_correlated(
        &self,
        who: &Who<'_>,
        upstream_usage: &serde_json::Value,
        created_at: i64,
        prices: &PricingTable,
        timing: UsageTiming,
        correlation: &UsageCorrelation<'_>,
    ) -> Result<ResponseMeta, TelemetryError> {
        validate_correlation(correlation)?;
        let parent = self.conn.query_row(
            "SELECT 1 FROM router_dispatches WHERE trace_id=?1 AND chain_id=?2 AND dispatch_seq=?3",
            params![correlation.trace_id, correlation.chain_id, to_i64(correlation.serving_dispatch_seq)],
            |_| Ok(()),
        ).optional()?;
        if parent.is_none() {
            return Err(TelemetryError::MissingParent);
        }
        let meta = ResponseMeta::from_upstream(prices, who.provider, who.model, upstream_usage);
        self.record_entry_with_correlation(
            &Entry {
                key_id: who.key_id,
                provider: who.provider,
                model: who.model,
                combo: who.combo,
                usage: meta.usage(),
                cost: meta.cost(),
                created_at,
                duration_ms: timing.duration_ms,
                ttft_ms: timing.ttft_ms,
            },
            correlation,
        )?;
        Ok(meta)
    }

    /// Reads all dispatch rows for one chain in sequence order.
    ///
    /// # Errors
    /// Returns SQLite or unknown-label errors.
    pub fn dispatches_for_chain(
        &self,
        trace_id: &str,
        chain_id: &str,
    ) -> Result<Vec<DispatchRow>, TelemetryError> {
        let mut stmt = self.conn.prepare(
            "SELECT dispatch_seq,chain_attempt,target_index,role,kind,provider,model,started_us,headers_us,response_us,first_byte_us,completed_us,dropped_us,outcome,status,classifier_rule FROM router_dispatches WHERE trace_id=?1 AND chain_id=?2 ORDER BY dispatch_seq",
        )?;
        let rows = stmt.query_map(params![trace_id, chain_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<i64>>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, Option<i64>>(14)?,
                row.get::<_, Option<String>>(15)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                seq,
                attempt,
                index,
                role,
                kind,
                provider,
                model,
                started,
                headers,
                response,
                first,
                completed,
                dropped,
                outcome,
                status,
                rule,
            ) = row?;
            out.push(DispatchRow {
                record: DispatchRecord {
                    trace_id: trace_id.to_owned(),
                    chain_id: chain_id.to_owned(),
                    dispatch_seq: to_u64(seq)?,
                    chain_attempt: u16::try_from(attempt)
                        .map_err(|_| TelemetryError::Invalid("chain attempt overflow"))?,
                    target_index: to_u64(index)?
                        .try_into()
                        .map_err(|_| TelemetryError::Invalid("target index overflow"))?,
                    role: ChainTargetRole::parse(&role)
                        .ok_or(TelemetryError::Invalid("unknown role"))?,
                    kind: DispatchKind::parse(&kind)
                        .ok_or(TelemetryError::Invalid("unknown dispatch kind"))?,
                    provider,
                    model,
                    started_us: to_u64(started)?,
                    headers_us: headers.map(to_u64).transpose()?,
                    response_us: response.map(to_u64).transpose()?,
                    first_byte_us: first.map(to_u64).transpose()?,
                    completed_us: completed.map(to_u64).transpose()?,
                    dropped_us: dropped.map(to_u64).transpose()?,
                    outcome: DispatchOutcome::parse(&outcome)
                        .ok_or(TelemetryError::Invalid("unknown dispatch outcome"))?,
                    status: status
                        .map(|v| {
                            u16::try_from(v).map_err(|_| TelemetryError::Invalid("status overflow"))
                        })
                        .transpose()?,
                    classifier_rule: rule,
                },
            });
        }
        Ok(out)
    }

    /// Reads late phase observations for one dispatch in insertion order.
    ///
    /// # Errors
    /// Returns SQLite or unknown-label errors.
    pub fn phases_for_dispatch(
        &self,
        trace_id: &str,
        chain_id: &str,
        dispatch_seq: u64,
    ) -> Result<Vec<PhaseObservationRow>, TelemetryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id,phase,offset_us,observed_unix_ms FROM dispatch_phase_observations WHERE trace_id=?1 AND chain_id=?2 AND dispatch_seq=?3 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![trace_id, chain_id, to_i64(dispatch_seq)], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, phase, offset, observed) = row?;
            out.push(PhaseObservationRow {
                id,
                observation: PhaseObservation {
                    trace_id: trace_id.to_owned(),
                    chain_id: chain_id.to_owned(),
                    dispatch_seq,
                    phase: DispatchPhase::parse(&phase)
                        .ok_or(TelemetryError::Invalid("unknown phase"))?,
                    offset_us: to_u64(offset)?,
                    observed_unix_ms: observed,
                },
            });
        }
        Ok(out)
    }

    /// Reads the correlation attached to one usage row.
    ///
    /// # Errors
    /// Returns SQLite errors.
    pub fn usage_correlation(
        &self,
        usage_id: i64,
    ) -> Result<Option<UsageCorrelationRow>, TelemetryError> {
        let row = self
            .conn
            .query_row(
                "SELECT trace_id,chain_id,serving_dispatch_seq FROM usage WHERE id=?1",
                [usage_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((trace_id, chain_id, dispatch_seq)) = row else {
            return Ok(None);
        };
        match (&trace_id, &chain_id, dispatch_seq) {
            (Some(_), Some(_), Some(_)) | (None, None, None) => {}
            _ => return Err(TelemetryError::Invalid("partial usage correlation")),
        }
        Ok(Some(UsageCorrelationRow {
            usage_id,
            trace_id,
            chain_id,
            serving_dispatch_seq: dispatch_seq.map(to_u64).transpose()?,
        }))
    }
}

fn validate_chain(chain: &ChainRecord) -> Result<(), TelemetryError> {
    bounded(&chain.trace_id, 64, "trace_id")?;
    bounded(&chain.chain_id, 64, "chain_id")?;
    bounded(&chain.requested_model, 160, "requested_model")?;
    if let Some(provider) = &chain.provider {
        bounded(provider, 128, "provider")?;
    }
    if let Some(model) = &chain.model {
        bounded(model, 160, "model")?;
    }
    if let Some(rule) = &chain.classifier_rule {
        bounded(rule, 80, "classifier_rule")?;
    }
    Ok(())
}

fn validate_dispatch(dispatch: &DispatchRecord, chain: &ChainRecord) -> Result<(), TelemetryError> {
    if dispatch.trace_id != chain.trace_id || dispatch.chain_id != chain.chain_id {
        return Err(TelemetryError::Invalid(
            "dispatch correlation does not match chain",
        ));
    }
    if dispatch.dispatch_seq == 0 {
        return Err(TelemetryError::Invalid("dispatch sequence starts at one"));
    }
    bounded(&dispatch.provider, 128, "provider")?;
    bounded(&dispatch.model, 160, "model")?;
    if let Some(rule) = &dispatch.classifier_rule {
        bounded(rule, 80, "classifier_rule")?;
    }
    Ok(())
}

fn validate_observation(observation: &PhaseObservation) -> Result<(), TelemetryError> {
    bounded(&observation.trace_id, 64, "trace_id")?;
    bounded(&observation.chain_id, 64, "chain_id")?;
    if observation.dispatch_seq == 0 {
        return Err(TelemetryError::Invalid("dispatch sequence starts at one"));
    }
    Ok(())
}

fn validate_correlation(correlation: &UsageCorrelation<'_>) -> Result<(), TelemetryError> {
    bounded(correlation.trace_id, 64, "trace_id")?;
    bounded(correlation.chain_id, 64, "chain_id")?;
    if correlation.serving_dispatch_seq == 0 {
        return Err(TelemetryError::Invalid("dispatch sequence starts at one"));
    }
    Ok(())
}

fn bounded(value: &str, max: usize, name: &'static str) -> Result<(), TelemetryError> {
    if value.is_empty() || value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(TelemetryError::Invalid(name));
    }
    Ok(())
}

fn to_i64(value: impl TryInto<i64>) -> i64 {
    value.try_into().unwrap_or(i64::MAX)
}

fn to_u64(value: i64) -> Result<u64, TelemetryError> {
    u64::try_from(value).map_err(|_| TelemetryError::Invalid("negative integer"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::PricingTable;

    fn chain() -> ChainRecord {
        ChainRecord {
            trace_id: "trace".into(),
            chain_id: "chain".into(),
            requested_model: "combo".into(),
            wall_started_unix_ms: 1,
            ended_us: Some(20),
            outcome: Some(ChainOutcome::Succeeded),
            attempts: 2,
            dispatches: 2,
            serving_dispatch_seq: Some(2),
            serving_target_index: Some(1),
            status: Some(200),
            provider: Some("p2".into()),
            model: Some("m2".into()),
            classifier_rule: Some("success".into()),
        }
    }

    fn dispatch(seq: u64, index: usize, outcome: DispatchOutcome) -> DispatchRecord {
        DispatchRecord {
            trace_id: "trace".into(),
            chain_id: "chain".into(),
            dispatch_seq: seq,
            chain_attempt: u16::try_from(seq).unwrap_or(u16::MAX),
            target_index: index,
            role: ChainTargetRole::Target,
            kind: DispatchKind::Target,
            provider: format!("p{seq}"),
            model: format!("m{seq}"),
            started_us: seq,
            headers_us: Some(seq + 1),
            response_us: Some(seq + 2),
            first_byte_us: None,
            completed_us: None,
            dropped_us: None,
            outcome,
            status: Some(200),
            classifier_rule: Some("rule".into()),
        }
    }

    #[test]
    fn telemetry_should_round_trip_chain_dispatch_join_when_fallback_succeeds() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        ledger
            .record_telemetry(
                &chain(),
                &[
                    dispatch(1, 0, DispatchOutcome::Failed),
                    dispatch(2, 1, DispatchOutcome::Succeeded),
                ],
            )
            .expect("write");
        let rows = ledger.dispatches_for_chain("trace", "chain").expect("read");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].record.dispatch_seq, 2);
        assert_eq!(rows[1].record.target_index, 1);
        assert_eq!(rows[1].record.outcome, DispatchOutcome::Succeeded);
    }

    #[test]
    fn phase_observation_should_append_without_mutating_dispatch_when_body_finishes_late() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        ledger
            .record_telemetry(
                &chain(),
                &[
                    dispatch(1, 0, DispatchOutcome::Failed),
                    dispatch(2, 1, DispatchOutcome::Succeeded),
                ],
            )
            .expect("write");
        ledger
            .record_phase_observation(&PhaseObservation {
                trace_id: "trace".into(),
                chain_id: "chain".into(),
                dispatch_seq: 2,
                phase: DispatchPhase::Completed,
                offset_us: 99,
                observed_unix_ms: 100,
            })
            .expect("phase");
        assert_eq!(
            ledger
                .phases_for_dispatch("trace", "chain", 2)
                .expect("phases")
                .len(),
            1
        );
        assert_eq!(
            ledger
                .dispatches_for_chain("trace", "chain")
                .expect("dispatches")[1]
                .record
                .completed_us,
            None
        );
    }

    #[test]
    fn legacy_response_should_keep_null_correlation_when_recorded_without_opt_in() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        ledger
            .record_response(
                &Who {
                    key_id: "k",
                    provider: "p",
                    model: "m",
                    combo: "c",
                },
                &serde_json::json!({}),
                1,
                &PricingTable::default(),
                2,
                0,
            )
            .expect("usage");
        let row = ledger
            .usage_correlation(1)
            .expect("correlation")
            .expect("row");
        assert_eq!(row.trace_id, None);
        assert_eq!(row.chain_id, None);
        assert_eq!(row.serving_dispatch_seq, None);
    }

    #[test]
    fn correlated_response_should_join_usage_to_serving_dispatch_when_opted_in() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        ledger
            .record_telemetry(
                &chain(),
                &[
                    dispatch(1, 0, DispatchOutcome::Failed),
                    dispatch(2, 1, DispatchOutcome::Succeeded),
                ],
            )
            .expect("write");
        ledger
            .record_response_correlated(
                &Who {
                    key_id: "k",
                    provider: "p2",
                    model: "m2",
                    combo: "c",
                },
                &serde_json::json!({}),
                1,
                &PricingTable::default(),
                UsageTiming {
                    duration_ms: 2,
                    ttft_ms: 0,
                },
                &UsageCorrelation {
                    trace_id: "trace",
                    chain_id: "chain",
                    serving_dispatch_seq: 2,
                },
            )
            .expect("usage");
        let row = ledger
            .usage_correlation(1)
            .expect("correlation")
            .expect("row");
        assert_eq!(row.trace_id.as_deref(), Some("trace"));
        assert_eq!(row.chain_id.as_deref(), Some("chain"));
        assert_eq!(row.serving_dispatch_seq, Some(2));
    }

    #[test]
    fn telemetry_should_refuse_missing_parent_when_phase_arrives_for_unknown_dispatch() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        let result = ledger.record_phase_observation(&PhaseObservation {
            trace_id: "missing".into(),
            chain_id: "missing".into(),
            dispatch_seq: 1,
            phase: DispatchPhase::FirstByte,
            offset_us: 1,
            observed_unix_ms: 1,
        });
        assert!(matches!(result, Err(TelemetryError::MissingParent)));
    }

    #[test]
    fn migration_should_add_nullable_correlation_to_legacy_usage_when_opening_old_schema() {
        let conn = Connection::open_in_memory().expect("connection");
        conn.execute_batch("CREATE TABLE usage (id INTEGER PRIMARY KEY, key_id TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL, prompt_tokens INTEGER NOT NULL, completion_tokens INTEGER NOT NULL, total_tokens INTEGER NOT NULL, cost_micros INTEGER NOT NULL, priced INTEGER NOT NULL, created_at INTEGER NOT NULL);").expect("legacy");
        migrate(&conn).expect("migrate");
        assert!(has_column(&conn, "usage", "trace_id").expect("column"));
        assert!(has_column(&conn, "usage", "chain_id").expect("column"));
        assert!(has_column(&conn, "usage", "serving_dispatch_seq").expect("column"));
    }
}
