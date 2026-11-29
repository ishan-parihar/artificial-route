[MEASURED] the measured figures this round exists to explain, each with its population, basis and window. The owner slice for every number in the reviewer prompt.
research/audits/context-pack-2026-11-29-fallback-rotation-architecture/MEASURED-2026-11-29.md

[VOCAB] the terms of art the reviewer prompt names, defined against this codebase so the reviewer is not left guessing which is meant.
research/audits/context-pack-2026-11-29-fallback-rotation-architecture/VOCAB-2026-11-29.md

[LIVE-CONFIG] the production combos in play and the credential posture each provider holds, extracted from the config aroute actually loaded on racknerd.
research/audits/context-pack-2026-11-29-fallback-rotation-architecture/LIVE-CONFIG-EXTRACT.md

[LAW] the lockout law: which scope a failed attempt is charged to, and the constants bounding every cooldown. Verbatim.
crates/ar-route/src/resilience.rs "@pub const DEFAULT_BASE_BACKOFF..@pub const QUOTA_COOLDOWN_CAP"

[LAW-ESCALATION] the escalation window and the two lock entry points: lock_model (escalating) and lock_model_exact (verbatim, non-escalating).
crates/ar-route/src/resilience.rs "@pub const LOCKOUT_ESCALATION_WINDOW..@pub fn quota_cooldown"

[LAW-CHARGE] charge_failure: the arm that decides what a throttle costs, per credential posture. The architectural crux under review.
crates/ar-route/src/attempt.rs "@fn charge_failure(..@fn terminate("

[LAW-CLASSIFY] classify_fault: status and body to Fault. What may even reach the charge function.
crates/ar-route/src/attempt.rs "@fn classify_fault(status: u16, body: &str) -> Fault {..@/// Which scope a terminal body retires"

[LAW-LOOP] the attempt loop's candidate walk: what is skipped, in what order, and what the attempt cap is.
crates/ar-route/src/attempt.rs "@pub async fn attempt_loop_capped_with_pins<E: Executor + ?Sized>(..@fn terminate("

[LAW-MULTI] the production seeding of the multi-credential posture, which is what selects the throttle arm above.
crates/ar-server/src/app.rs "@let resilience = Arc::new(Resilience::new());..@AppState {"

[STATE] the subject's own description of its routing quality, including the three things it says it deliberately did not change.
docs/29-routing-quality.md "@## 3. What was deliberately not changed..@## 5. The live smoke"

[STATE-GAPS] the subject's own register of remaining implementation gaps.
docs/21-remaining-gaps.md "@## T1 — the 12-hour soak claim..@## Not gaps"

[ANALYSIS] the strategy surface: how a target is picked once the law has decided what is skippable.
crates/ar-route/src/strategy.rs "@pub enum Strategy {..@fn by_headroom<'a>(candidates: &'a [Candidate], first: &'a Candidate) -> &'a Candidate {"

[ANALYSIS-FAILOVER] the failover and repair record: what the defects were and how they were closed.
docs/22-stream-and-failover-repair.md "@## Defects and their repairs..@## Not executed, and why"