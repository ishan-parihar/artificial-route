# Transients — the lifecycle register for dated plans and audits

One row per dated file under `docs/plans/` and `docs/audit/`. A row is added by
`genome tadopt <path>`, never by hand — the gate reads this table, so a row that
drifts from it is a row that lies.

| path | status | consolidation_target | evidence | adopted |
|---|---|---|---|---|

| `docs/audit/2026-10-01-AUDIT-REPORT.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-10-19-skill-redundancy-audit.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-10-19-ui-dashboard-contrast.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-10-22-dashboard-surface-audit.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-10-23-dashboard-recovery-and-redteam.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-11-26-serving-correctness.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-11-29-402-chain-throttled-diagnosis.md` | open | — | — | 2026-12-04T21:44 |
| `docs/audit/2026-11-29-ar8-relay-heal.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-19-provider-native-discovery.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-19-edge-node-public-endpoint.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-19-ui-dashboard-upgrade.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-24-config-write-surface-plan.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-29-openai-request-transmutation-and-400-failover.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-10-30-upstream-rejections-and-502-cloudflare-html.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-11-06-codex-namespace-tools.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-11-08-unified-router-ops-cli.md` | open | — | — | 2026-12-04T21:44 |
| `docs/plans/2026-12-07-fallback-resilience-gaps.md` | open | — | — | 2026-12-18T02:58 |
| `docs/plans/2026-12-07-stream-error-passthrough.md` | open | — | — | 2026-12-18T02:58 |
| `docs/plans/2026-12-19-phase0-request-dispatch-correlation.md` | open | — | Local checkpoint 1bda904; 1195 tests and strict clippy passed; deferred/healing correlation, relay phases and deployment remain open | 2026-12-19T01:22 |
