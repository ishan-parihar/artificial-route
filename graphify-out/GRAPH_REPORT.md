# Graph Report - artificial-route  (2026-11-29)

## Corpus Check
- 306 files · ~945,681 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 10 file(s) not represented in the graph (top: .toml 3, (none) 3, .woff2 2)

## Summary
- 9994 nodes · 25476 edges · 373 communities (348 shown, 25 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 1537 edges (avg confidence: 0.84)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `01662e4e`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- commands.rs
- routes.rs
- src/cli.rs
- ar-config/src/lib.rs
- tests/cli.rs
- app
- oauth.rs
- src/store.rs
- fail
- transport.rs
- strategy.rs
- TranslateError
- findings
- harness.rs
- ar-route/src/lib.rs
- ar-exec/src/lib.rs
- AppState
- free.rs
- ar-keys/src/lib.rs
- ledger.rs
- ProviderId
- WireFormat
- outbound.rs
- app.rs
- models.rs
- omniroute.rs
- ar-translate/src/lib.rs
- token.rs
- ar-translate/src/translate.rs
- tier.rs
- attempt_loop
- decorate
- config.rs
- src/auth.rs
- budget.rs
- scoring.rs
- ar-mcp/src/tools.rs
- ar-registry/src/lib.rs
- eval.rs
- text.rs
- RefreshFault
- attempt.rs
- src/keys.rs
- Secret
- AppState
- .connect
- tests/e2e.rs
- affinity.rs
- plan.rs
- PAGE-INDEX.md
- append_nested_list_entry
- fusion_judge.rs
- discovery.rs
- app.js
- import/mod.rs
- idempotency.rs
- KeyError
- webui.rs
- upgrade.rs
- .from_ar_config
- codex.rs
- login.rs
- servers
- dashboard.rs
- ExecError
- duration
- live_path.rs
- CanonicalChat
- Session
- handle_chat_inner
- ar-registry/src/meta.rs
- ar-cache/src/lib.rs
- loadCatalog
- grok.rs
- contract.rs
- reframe.rs
- 40 — The project closing outline: what remains, in what order, and what "done" means
- initiate_device
- ar-mcp/src/lib.rs
- .feed
- with
- ar-translate/src/tools.rs
- OutboundWire
- 2. Findings
- mcp.rs
- ar-tokens/src/lib.rs
- OAuthSession
- cache_contract.rs
- dispatch_fusion
- tests.rs
- ar-exec/src/bedrock.rs
- LoginError
- policy.rs
- Candidate
- ConfigError
- trace.rs
- combos.rs
- strip_comments
- caveman.rs
- engine.rs
- ObsError
- Strategy
- translator_golden.rs
- Scope
- sse.rs
- Host
- ar-server/src/translate.rs
- Import parity gap list
- ar-compress/src/lib.rs
- ar-mcp/src/audit.rs
- 35 — Cap-surface removal plan: closing every path that can put a `limits:` row back
- webui/auth.rs
- Strategy
- p5.rs
- ResponseMeta
- build-calllog-worker.mjs
- ar-server/src/toon.rs
- exec.rs
- ar-obs/src/metrics.rs
- AttemptOutcome
- PricingTable
- Bytes
- H
- Intensity
- ResponseMeta
- Tool
- 27 — /ui dashboard: contrast with the OmniRoute frontend, audit, and the upgrade plan
- Json
- ar-cli/src/toon.rs
- send
- tests/keys.rs
- ProviderConfig
- 2. Empirical Red-Team Findings & Validation Evidence
- PACK-AS-SENT.md
- 41 — Publish the dashboard on the hostname, behind OmniRoute's own auth
- simulate.rs
- TargetLoads
- TokenError
- Action
- .as_str
- src/admit.rs
- Lookup
- limits_set
- url.rs
- CredentialStore
- resolve_target
- .render_request
- selection.rs
- usage.rs
- Dashboard surface audit — 2026-10-22
- The config-write surface: an outline-plan for closing it
- install.sh
- build
- ar-server/src/lib.rs
- Error
- .new
- scrub-sponsors.cjs
- arc
- btreemap
- lifecycle.rs
- main.rs
- Admission
- order.rs
- resilience.rs
- Resilience
- Reframer
- ci.yml
- inject.rs
- keys
- serve.rs
- ServiceUnit
- 28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place
- OAuthKind
- ServerConfig
- deferred/e2e.rs
- CanonicalChat
- LaneSpec
- 7. Open items — the first one decides the whole plan
- key.rs
- edit_provider
- HttpRefresher
- Rule
- codec.rs
- super
- 38 — Fix plan: the 402 `model_token_cap` on `minimax-m3.1-flash`
- Findings
- mock_upstream.rs
- lkgp.rs
- 5. The serving options (recon's ranking, intact)
- responses_upstream.rs
- OAuthToken
- codex
- DeficitMap
- tests/admit.rs
- vector.rs
- 31 — Remaining gaps: the execution outline (2026-10-20)
- 5. The plan
- media_upstream.rs
- limits.rs
- anthropic_upstream.rs
- Bug report and upgrade plan: OpenAI request transmutation and 400 failover
- ar-server
- Value
- lite.rs
- OpenAiOptionalParameter
- guard.rs
- 4. Resolving B1: how a 1.6 GiB artifact becomes a release asset
- .snapshot
- .record_response
- Execution record 3 — AR-8, the relay heal, 2026-11-29
- Artificial Route
- custom_providers
- serve_stub_upstreams.py
- combos
- 23 — /ui round two: the gaps A–E left open
- server
- .from_env
- gemini_upstream.rs
- Source
- Remaining blockers: plan
- 32 — Per-model token budgets: a ceiling that names the model it stopped
- Unified router-ops CLI: folding seven vendored scripts into `aroute`
- panel-check.mjs
- Verification (2026-10-18, fourth pass)
- cands
- Kind
- 9. Test and verification plan
- p
- patch-artificial.sh script
- 41 — Publish the dashboard on the hostname, behind OmniRoute's own auth
- Audit notes — `classify_refresh` vs the reference taxonomy
- glob.rs
- 28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place
- AdmitError
- .record_provider_failure
- Config
- hasProxyHopHeader
- Limit
- 11 — Web UI port plan (OmniRoute dashboard → `artificial-route`)
- 16 — Dashboard config unity: the split, the fix plan, the skin plan
- 24 — Remaining gaps: execution record (2026-10-18)
- 30 — /ui production-grade: the design brief, the direction, and what shipped
- 2. The findings, severity-ranked
- virtual_combo
- 04 — Subsystems (hardened specs)
- 19 — /ui upgrade plan: close the gap to the omniroute frontend
- Routing quality: the audit and the fixes
- Verdict
- DaemonOutcome
- ui_guard
- ar-server/src/metrics.rs
- 21 — Remaining implementation gaps (register, 2026-10-17)
- 36 — The CLI as an agentic surface: the inventory, the failures, and the plan
- 6. The test plan
- 39 — What the organism's instructions actually say, and the laws that would have stopped the limits guard
- 42 — Mid-body idle cuts on reasoning models (2026-10-22)
- Plan: aroute on racknerd behind a public endpoint
- VERDICT — Hydrogen's review of the fallback/rotation architecture
- Components
- ar-exec/src/gitlab.rs
- free_budgets
- arm_the_gate
- ContentKind
- Pair
- classify_fault
- arc
- 4. The plan of record
- 37 — Dashboard deployability: can the compiled dashboard live on the `aroute` hostname?
- Skill redundancy audit — 2026-10-19
- MEASURED — the throttle storm, with the basis and its limits
- FILE: docs/21-remaining-gaps.md (lines 12,143)
- RAW-PAGE.md
- renderKeys
- RouteError
- redact.rs
- bearer_guard
- Artificial Route — Overview
- 15 — Policy & security layer upgrade plan
- The VPS config change, and why each number is that number
- 5. The open operator decisions
- Execution record 4 — the 402 chain_throttled diagnosis, 2026-11-29
- State
- RG-001: the /ui panel is published without a credential of its own
- LIVE CONFIG EXTRACT — racknerd production, 2026-11-29
- TODO — the register
- ObsWriter
- ar-cache
- ar-cli
- p5.rs
- ar-compress
- ar-config
- ar-core
- ar-exec
- ar-guard
- ar-keys
- ar-limit
- ar-mcp
- ar-obs
- ar-registry
- ar-route
- ar-server
- .post_chat
- ar-tokens
- ar-translate
- 22 — Stream and failover repair (2026-10-18)
- resolve_dist_with
- super
- LIVE CONFIG EXTRACT — racknerd production, 2026-11-29
- MEASURED — the throttle storm, with the basis and its limits
- AGENTS.md — Artificial Route territory rules
- block_rt
- LockReason
- 8. The two-panels decision — decisive position
- Lift
- Provider-native model discovery (priority over models.dev)
- Web UI port — the compiled-dashboard approach (implemented)
- 20 — Per-model dispatch attribution (diagnosis gap)
- Benchmarks, parity and known gaps
- Audit: the spend-cap surfaces on the VPS, and why the `limits:` block was there
- 9. The live-system red-team pass (2026-10-24)
- 9.5 The second live-system pass (2026-10-24, 13:00-14:40) — the operational audit
- HarnessCommand
- ui dashboard upgrade
- rss.rs
- profile_body
- ProbeResult
- Resilience
- OpenKind
- Seen
- 03 — Crates and deps
- 06 — AXI CLI gates + MCP catalog (normative)
- 07 — Parity closeout plan (waves A–O)
- codex_daemon_check.sh
- plugin_runtime_check.sh
- Contributing
- pick_lane
- ExcludeVerb
- ListVerb
- Verb
- CompressionError
- REVIEWER-PROMPT.md
- codex_e2e_check.sh
- codex_edit_check.sh
- codex_session_check.sh
- codex_state_check.sh
- gate-token.sh
- plugin_fingerprint_check.sh
- soak.sh
- TargetEntry
- FUNDING.yml
- FILE: docs/29-routing-quality.md (lines 121,151)
- FILE: docs/22-stream-and-failover-repair.md (lines 14,189)
- enable-onnx.sh
- pack-dist.sh
- handoff/README.md
- CONTEXT PACK — context-pack-2026-11-29-fallback-rotation-architecture
- VOCAB-2026-11-29.md
- aroute-to-agentgateway.sh
- omniroute-to-agentgateway.sh

## God Nodes (most connected - your core abstractions)
1. `ProviderId` - 114 edges
2. `fail()` - 94 edges
3. `KeyError` - 88 edges
4. `Candidate` - 84 edges
5. `AppState` - 83 edges
6. `Config` - 82 edges
7. `Cli` - 77 edges
8. `drive()` - 73 edges
9. `code()` - 70 edges
10. `ServerConfig` - 69 edges

## Surprising Connections (you probably didn't know these)
- `Option 2 — Remove the panel's Limits pane and the default-ceilings form` --references--> `renderKeys()`  [INFERRED]
  docs/35-cap-surface-removal-plan.md → crates/ar-cli/src/webui/page/app.js
- `Spend-cap write surfaces (ledger D11, D12)` --references--> `renderKeys()`  [INFERRED]
  TODO.md → crates/ar-cli/src/webui/page/app.js
- `Phase D status (2026-10-17, shipped)` --references--> `H()`  [INFERRED]
  docs/19-ui-upgrade-plan.md → crates/ar-cli/src/webui/page/app.js
- `G4 — registry favorites + capability view` --references--> `H()`  [INFERRED]
  docs/23-ui-round-two-plan.md → crates/ar-cli/src/webui/page/app.js
- `5.3 What should NOT be copied` --references--> `H()`  [INFERRED]
  docs/27-dashboard-contrast-and-upgrade-plan.md → crates/ar-cli/src/webui/page/app.js

## Import Cycles
- 1-file cycle: `crates/ar-route/src/attempt.rs -> crates/ar-route/src/attempt.rs`
- 1-file cycle: `crates/ar-route/src/contract.rs -> crates/ar-route/src/contract.rs`
- 1-file cycle: `crates/ar-route/src/resilience.rs -> crates/ar-route/src/resilience.rs`
- 1-file cycle: `crates/ar-route/src/simulate.rs -> crates/ar-route/src/simulate.rs`
- 1-file cycle: `crates/ar-server/src/routes.rs -> crates/ar-server/src/routes.rs`
- 1-file cycle: `crates/ar-route/src/auto/engine.rs -> crates/ar-route/src/auto/engine.rs`
- 1-file cycle: `crates/ar-route/src/auto/scoring.rs -> crates/ar-route/src/auto/scoring.rs`
- 1-file cycle: `crates/ar-route/src/auto/selection.rs -> crates/ar-route/src/auto/selection.rs`
- 1-file cycle: `crates/ar-route/src/explain.rs -> crates/ar-route/src/explain.rs`
- 1-file cycle: `crates/ar-route/src/fusion_judge.rs -> crates/ar-route/src/fusion_judge.rs`
- 1-file cycle: `crates/ar-route/src/lkgp.rs -> crates/ar-route/src/lkgp.rs`
- 1-file cycle: `crates/ar-route/src/pipeline.rs -> crates/ar-route/src/pipeline.rs`
- 1-file cycle: `crates/ar-route/src/strategy.rs -> crates/ar-route/src/strategy.rs`
- 1-file cycle: `crates/ar-server/src/app.rs -> crates/ar-server/src/app.rs`
- 1-file cycle: `crates/ar-server/src/config.rs -> crates/ar-server/src/config.rs`
- 1-file cycle: `crates/ar-compress/src/plan.rs -> crates/ar-compress/src/plan.rs`
- 1-file cycle: `crates/ar-keys/src/secret.rs -> crates/ar-keys/src/secret.rs`
- 1-file cycle: `crates/ar-keys/src/store.rs -> crates/ar-keys/src/store.rs`
- 1-file cycle: `crates/ar-server/src/exec.rs -> crates/ar-server/src/exec.rs`
- 1-file cycle: `crates/ar-server/src/models.rs -> crates/ar-server/src/models.rs`

## Communities (373 total, 25 thin omitted)

### Community 0 - "commands.rs"
Cohesion: 0.02
Nodes (159): a_combo_target_write_round_trips_every_file_shape(), a_crlf_document_rejoins_with_crlf(), a_crlf_trailing_blank_is_not_a_blank_line(), a_list_entry_write_round_trips_every_file_shape(), a_minted_token_passes_the_gate_serve_builds(), a_removal_of_something_absent_is_a_no_op_on_every_shape(), a_row_writer_of_a_list_section_round_trips_every_file_shape(), a_row_writer_round_trips_every_file_shape() (+151 more)

### Community 1 - "routes.rs"
Cohesion: 0.02
Nodes (116): a_body_that_says_nothing_about_stream_does_not_declare_it(), a_card_carries_a_context_window_a_discovery_client_can_use(), a_card_carries_the_openai_shape_plus_the_upstream_name(), a_card_dates_itself_from_the_registry_snapshot_build(), a_card_declares_no_permissions_and_is_its_own_root(), a_discovered_output_ceiling_reaches_the_wire(), a_done_marker_is_recognised_inside_a_frame(), a_done_marker_split_across_chunks_names_nothing() (+108 more)

### Community 2 - "src/cli.rs"
Cohesion: 0.02
Nodes (107): AddComboArgs, AddCustomProviderArgs, AddProviderArgs, ArmGateArgs, CheckStatusArg, Fail, Ok, Skip (+99 more)

### Community 4 - "ar-config/src/lib.rs"
Cohesion: 0.03
Nodes (91): a_per_target_ceiling_parses_and_reads_back(), a_provider_may_name_extra_credentials_in_try_order(), a_provider_without_extras_is_its_single_key(), a_spend_window_parses_into_a_duration(), a_window_reads_every_shorthand(), a_zero_ceiling_is_refused_at_parse(), a_zero_per_target_ceiling_is_refused_at_parse(), a_zero_spend_window_is_refused_at_parse() (+83 more)

### Community 5 - "tests/cli.rs"
Cohesion: 0.08
Nodes (100): a_second_arming_is_refused_and_names_the_flag_that_allows_it(), ar(), ar_auth(), ar_gate(), ar_in(), ar_with_systemctl(), auth_dir(), AUTH_SESSION_CONFIG (+92 more)

### Community 6 - "app"
Cohesion: 0.08
Nodes (83): a_cache_key_header_namespaces_entries(), a_cache_ttl_header_shortens_but_never_extends_an_entry(), a_ceiling_scoped_to_one_model_refuses_only_that_model(), a_disconnected_client_takes_the_upstream_stream_with_it(), a_failed_request_lands_in_the_failure_log_with_the_model_asked_for(), a_failed_request_names_the_provider_the_chain_tried(), a_failover_the_client_sees_names_the_upstreams_code(), a_fusion_judge_failure_degrades_to_the_panel_answer() (+75 more)

### Community 7 - "oauth.rs"
Cohesion: 0.03
Nodes (76): ACCOUNT_DISABLED_ALIASES, admits_the_grok_cli_carve_out_row_in_the_generated_check(), assert_account_disabled_phrase(), CALLBACK_HEAD_MAX, CALLBACK_PAGE_ERR, CALLBACK_PAGE_OK, CALLBACK_PATH, CARVE_OUT_TERMINAL_STATUS (+68 more)

### Community 9 - "src/store.rs"
Cohesion: 0.05
Nodes (77): decode_key_material(), add_missing_columns(), ADDED_COLUMNS, adds_the_refresh_key_column_to_a_store_written_before_it_existed(), ages_a_snapshot_by_its_recorded_time(), breaks_a_timestamp_tie_by_insertion_order(), COUNT_SESSIONS, counts_every_session_row_for_doctor() (+69 more)

### Community 10 - "fail"
Cohesion: 0.08
Nodes (76): logout(), run(), status(), store_write_error(), AuthProviderArgs, Cli, ListArgs, arm_gate() (+68 more)

### Community 11 - "transport.rs"
Cohesion: 0.05
Nodes (53): a_bare_code_is_accepted_where_a_whole_redirect_is_not_required(), a_call_over_the_transport_goes_through_the_guard(), a_count_is_clamped_to_its_ceiling(), a_denied_redirect_reports_the_provider_own_reason(), a_denied_scope_reaches_the_caller_as_an_error(), a_failing_body_renders_as_a_tool_error_not_a_success(), a_gated_control_plane_should_admit_a_valid_bearer(), a_gated_control_plane_should_refuse_a_read_only_token() (+45 more)

### Community 12 - "strategy.rs"
Cohesion: 0.07
Nodes (43): by_reset_aware(), discounts_a_pool_under_the_exhaustion_guard(), EXHAUSTION_GUARD, EXPIRY_FLOOR, EXPIRY_MAX_SCORE, EXPIRY_MIN_HOURS, falls_back_when_no_candidate_knows_its_rollover(), ignores_every_signal_when_fill_first() (+35 more)

### Community 13 - "TranslateError"
Cohesion: 0.15
Nodes (33): CanonicalTool, anthropic_tool_choice(), anthropic_tools(), declared(), gemini_tool_choice(), gemini_tools(), invalid(), keyword_choice() (+25 more)

### Community 14 - "findings"
Cohesion: 0.06
Nodes (71): a_fresh_registry_row_does_not_name_the_import_fix(), a_stale_registry_row_warns_and_names_the_import_fix(), accepts_an_empty_key_for_a_keyless_provider(), anonymous_row(), checks(), combo_rows(), counts_credentials_when_the_store_opens(), custom_config() (+63 more)

### Community 15 - "harness.rs"
Cohesion: 0.07
Nodes (69): apply(), backup(), BACKUP_SUFFIX, check(), codex_ids(), current_models(), decision_ids(), decisions() (+61 more)

### Community 17 - "ar-route/src/lib.rs"
Cohesion: 0.05
Nodes (65): MAX_ATTEMPTS, AUTO_VARIANTS, best_text(), build_pipeline_config(), builds_one_stage_when_task_simple(), builds_two_stages_when_task_math(), chains_stages_when_pipeline(), code_pipeline() (+57 more)

### Community 18 - "ar-exec/src/lib.rs"
Cohesion: 0.04
Nodes (75): a_bare_completion_is_not_an_envelope(), a_non_streamed_dispatch_is_still_bounded_by_the_remaining_budget(), a_provider_cap_below_the_build_wide_cap_does_not_lower_it(), a_provider_cap_does_not_affect_a_non_streamed_dispatch(), a_refused_envelope_with_no_usable_code_is_a_502(), a_spent_budget_bounds_an_attempt_to_nothing(), attach_bearer(), attach_header() (+67 more)

### Community 19 - "AppState"
Cohesion: 0.13
Nodes (41): app(), a_failed_media_request_lands_in_the_failure_log_with_the_model_asked_for(), a_media_dispatch_never_falls_back_to_the_provider_rows_model(), a_media_request_inside_its_keys_ceiling_is_dispatched(), a_media_request_past_its_keys_rpm_is_answered_with_retry_after(), a_media_route_over_its_keys_ceiling_is_refused_before_any_dispatch(), a_media_route_with_no_limits_block_behaves_as_before(), an_unknown_model_is_a_typed_400_that_never_dispatches() (+33 more)

### Community 20 - "free.rs"
Cohesion: 0.05
Nodes (50): counts_a_shared_pool_once_at_its_max(), counts_a_shared_pool_once_in_the_shipped_table(), counts_an_unpooled_row_on_its_own(), counts_one_pool_per_key_not_per_provider(), counts_the_pools_the_shipped_table_names(), deduped(), drops_a_tos_avoid_pool_from_usable_headroom_only(), feeds_credit_regimes_to_their_own_figures() (+42 more)

### Community 21 - "ar-keys/src/lib.rs"
Cohesion: 0.09
Nodes (35): DEFAULT_IDLE_TTL, DEFAULT_MAX_CONNS, HEAVY_SHARE_DEN, HEAVY_SHARE_NUM, aad(), aad_rejects_a_pipe_in_the_provider(), classify(), decrypt() (+27 more)

### Community 22 - "ledger.rs"
Cohesion: 0.07
Nodes (54): a_target_that_never_served_reports_zero(), a_window_excludes_spend_recorded_before_it(), all_rows(), allows_when_no_cap_installed(), ANALYTICS_COMBOS, ANALYTICS_DAYS, ANALYTICS_MODELS, ANALYTICS_PROVIDERS (+46 more)

### Community 23 - "ProviderId"
Cohesion: 0.09
Nodes (18): ArExec, CanonicalRequest, ExecError, Aborted, Transport, MediaReply, ProviderId, Upstream (+10 more)

### Community 24 - "WireFormat"
Cohesion: 0.15
Nodes (13): wire_format(), WireFormat, Anthropic, Antigravity, Bedrock, Clova, Cursor, Custom (+5 more)

### Community 25 - "outbound.rs"
Cohesion: 0.06
Nodes (93): reply(), CanonicalChat, call_history(), caps_clova_output_tokens_at_the_vendor_ceiling(), carries_a_cursor_image_as_an_openai_content_part(), carries_a_kiro_image_for_a_claude_model(), carries_a_media_part_through_every_renderer(), carries_a_non_data_url_anthropic_image_as_a_url_source() (+85 more)

### Community 26 - "app.rs"
Cohesion: 0.05
Nodes (37): a_preflight_advertises_a_max_age_long_enough_for_a_generation(), a_preflight_advertises_the_methods_and_the_credential_headers(), a_preflight_does_not_consume_the_route_behind_it(), a_preflight_is_answered_204_with_no_body(), a_provider_qualified_id_reaches_the_single_model_route(), a_same_origin_request_gets_no_allow_origin_header(), accepts_a_host_port_pair_as_written(), allows_a_routable_address_when_public() (+29 more)

### Community 27 - "models.rs"
Cohesion: 0.07
Nodes (33): a_discovered_window_still_reaches_a_routable_card(), Cached, card(), client(), counts_models_revalidations(), DECISION_ENDPOINTS, discovered(), DiscoveredCatalog (+25 more)

### Community 28 - "omniroute.rs"
Cohesion: 0.11
Nodes (58): alternate_formats_in(), array_elements(), as_literal(), balanced_end(), BEDROCK_RUNTIME_DEFAULT, call_args(), call_fields(), collect_model_element() (+50 more)

### Community 29 - "ar-translate/src/lib.rs"
Cohesion: 0.08
Nodes (42): AnthropicContent, Blocks, Text, AnthropicMessage, AnthropicMessages, AnthropicSystem, Blocks, Text (+34 more)

### Community 30 - "token.rs"
Cohesion: 0.06
Nodes (32): a_zero_leeway_dies_the_instant_exp_passes(), access_and_refresh_carry_different_expiries(), Claims, DEFAULT_AUDIENCE, DEFAULT_ISSUER, DEFAULT_LEEWAY, Half, introspect_returns_the_key_id_and_device() (+24 more)

### Community 31 - "ar-translate/src/translate.rs"
Cohesion: 0.06
Nodes (63): OpenAIChat, anthropic_history_should_reach_an_anthropic_upstream_under_the_same_ids(), accepts_an_in_array_system_message_from_anthropic(), accepts_null_content_when_tool_turn(), anthropic_to_canonical(), carries_gemini_inline_image_when_modality_routable(), carries_image_part_when_openai_uses_image_url(), chat_modality() (+55 more)

### Community 32 - "tier.rs"
Cohesion: 0.06
Nodes (19): Entry, CacheError, Codec, Disk, CacheKey, KEY_LEN, a_capacity_of_one_byte_reports_its_real_weight(), a_zero_capacity_tier_stores_nothing_and_stays_bounded() (+11 more)

### Community 34 - "attempt_loop"
Cohesion: 0.15
Nodes (60): a_clean_200_still_succeeds_after_the_drain(), a_client_abort_neither_cools_nor_ticks_the_breaker(), a_dead_account_is_retired_whole(), a_failover_carries_the_last_upstreams_body_and_window(), a_model_gone_on_target_a_does_not_cool_target_bs_model(), a_multi_credential_pool_that_exhausts_its_keys_cools_the_model(), a_non_streaming_success_is_untouched_by_the_gate(), a_quota_402_retries_as_a_payment_required() (+52 more)

### Community 35 - "decorate"
Cohesion: 0.06
Nodes (46): a_throttle_advertises_a_retry_after_but_an_exhausted_quota_does_not(), an_error_carries_a_type_alongside_its_code(), an_error_omits_a_reason_it_does_not_have(), an_unknown_path_is_a_json_404_that_carries_the_path(), attempt_diagnostic_json(), budget_filtered_candidates(), deadline_timeout(), decorate() (+38 more)

### Community 36 - "config.rs"
Cohesion: 0.05
Nodes (37): ANON_YAML, ANONYMOUS_API_KEY, ANONYMOUS_EDITOR_HEADER, ANY_MODEL, AUTO_STRATEGY_YAML, card_ids(), columns(), CUSTOM_YAML (+29 more)

### Community 37 - "src/auth.rs"
Cohesion: 0.06
Nodes (58): access_key(), anonymous_login(), builds_an_authorize_url_from_the_session_alone(), builds_the_executor_session_from_the_config_block(), carries_a_templated_poll_url_into_the_executor_session_verbatim(), carries_the_device_endpoints_into_the_executor_session(), cfg_anonymous(), cfg_device() (+50 more)

### Community 38 - "budget.rs"
Cohesion: 0.06
Nodes (57): anchors_a_dotted_multi_segment_path(), anchors_a_key_value_assignment_without_digits(), anchors_a_line_carrying_a_digit(), anchors_a_line_carrying_a_url(), anchors_a_stack_frame_without_digits(), Clamp, clamp_to_budget(), clamps_when_over_hard_budget() (+49 more)

### Community 39 - "scoring.rs"
Cohesion: 0.07
Nodes (38): AccountTier, Free, Pro, Standard, Ultra, all_weights(), AutoCandidate, awards_reset_bonus_only_for_short_windows() (+30 more)

### Community 40 - "ar-mcp/src/tools.rs"
Cohesion: 0.09
Nodes (28): admission(), audit(), audit_record_signature_keeps_its_outcome_last(), Combo, ComboState, get_health(), get_health_marks_its_source_live(), get_health_reads_real_lane_capacity() (+20 more)

### Community 41 - "ar-registry/src/lib.rs"
Cohesion: 0.07
Nodes (43): accepts_a_base_url_when_it_has_an_http_scheme_and_authority(), age_counts_whole_days_only(), age_days(), age_never_goes_negative_for_a_clock_set_before_the_build(), BUILT_AT, carries_a_custom_nodes_headers_into_its_definition(), carries_a_custom_nodes_protocol_into_its_wire_format(), carries_prices_for_the_models_that_have_them() (+35 more)

### Community 42 - "eval.rs"
Cohesion: 0.08
Nodes (53): CompressError, CorpusCase, accepts_captured_case_without_pii(), accepts_the_seed_corpus(), case(), CaseReport, clears_ordinary_prose(), counts_fidelity_as_one_for_an_uncompressed_baseline() (+45 more)

### Community 43 - "text.rs"
Cohesion: 0.07
Nodes (50): allows_an_ordinary_prompt(), attributes_the_pipeline_to_the_combo_when_only_the_file_names_one(), body(), compress_body(), compresses_message_text_when_a_plan_runs(), COMPRESSION_ECHO, compression_echo(), COMPRESSION_HEADER (+42 more)

### Community 45 - "RefreshFault"
Cohesion: 0.12
Nodes (9): Connection<Connected>, Connection<S>, Grant, Origin, Probe, RefreshFault, Transient, Unrecoverable (+1 more)

### Community 46 - "attempt.rs"
Cohesion: 0.06
Nodes (44): a_null_error_is_not_a_failure(), ACCOUNT_DEACTIVATED_SIGNALS, ADVANCE_400_ROWS, an_error_shaped_200_maps_the_bodys_code(), an_error_with_no_numeric_code_is_a_gateway_failure(), an_sse_error_event_maps_its_code(), an_sse_stream_with_content_is_not_failed(), an_undecodable_body_is_not_a_failure() (+36 more)

### Community 47 - "src/keys.rs"
Cohesion: 0.10
Nodes (43): a_bearer_from_another_vendor_is_still_a_bearer(), a_credential_in_a_path_that_is_not_a_tokenized_alias_is_not_read(), a_non_bearer_authorization_does_not_short_circuit_the_path_token(), a_refusal_never_echoes_the_token(), a_refused_credential_is_a_401_under_required(), a_refused_credential_is_anonymous_under_degrade(), a_refused_credential_is_anonymous_under_open(), a_valid_credential_is_admitted_under_every_mode() (+35 more)

### Community 48 - "Secret"
Cohesion: 0.08
Nodes (15): derive_aead_key(), HashParams, .FAST, .RECOMMENDED, check_private(), ct_eq_matches_equal_and_rejects_different(), debug_prints_length_and_never_content(), KeyMeta (+7 more)

### Community 49 - "AppState"
Cohesion: 0.18
Nodes (24): AppState, cors(), loopback_only(), trace_id(), answers_an_unknown_id_with_model_not_found(), authorize(), cached_models(), chat_completions() (+16 more)

### Community 50 - ".connect"
Cohesion: 0.16
Nodes (40): answers_a_retired_session_without_touching_the_network(), asked_how_often(), checks_a_stale_token_against_the_injected_clock(), connect_with(), Connection<Unconnected>, does_not_quarantine_a_session_whose_refresh_failed_transiently(), does_not_refresh_a_connection_whose_token_is_fresh(), does_not_refresh_for_a_probe_origin() (+32 more)

### Community 51 - "tests/e2e.rs"
Cohesion: 0.14
Nodes (37): always_429(), big_body(), boot(), boot_with(), call(), cline_gateway(), cut_mid_stream(), dead_stream_upstream() (+29 more)

### Community 52 - "affinity.rs"
Cohesion: 0.11
Nodes (45): a_blank_explicit_key_falls_back_to_the_prefix(), a_conversation_of_only_system_turns_still_has_a_prefix(), a_dead_oauth_session_is_discounted_against_a_healthy_one(), a_different_system_preamble_yields_a_different_key(), a_system_preamble_yields_a_prefix_key(), AffinityKey, AffinitySource, Explicit (+37 more)

### Community 53 - "plan.rs"
Cohesion: 0.11
Nodes (36): all_layers_set(), applies_every_step_in_order(), apply_plan(), borrows_input_when_plan_is_off(), borrows_input_when_single_engine_declines(), collapses_repeated_lines_when_rtk_runs(), Combo, combos() (+28 more)

### Community 54 - "PAGE-INDEX.md"
Cohesion: 0.10
Nodes (9): 05 — Roadmap P0-P6, Operator questions and rulings, CLOSED — tried and rejected, Agent feed, Worklog, Page index — every active doc, the question it owns, Records — decisions (AD) and regressions (RG), Deploying to the racknerd VPS (`racknerd`, Debian 12, glibc 2.36) (+1 more)

### Community 55 - "append_nested_list_entry"
Cohesion: 0.06
Nodes (81): a_false_write_keeps_a_section_that_still_holds_a_list(), a_false_write_takes_the_section_with_its_last_key(), a_flat_list_entry_sits_two_under_its_header_not_four(), a_flow_list_is_refused_rather_than_rewritten(), a_leading_star_glob_is_quoted_so_the_config_still_loads(), a_list_entry_write_leaves_the_rest_of_the_document_alone(), a_missing_trailing_newline_survives_a_phase_seven_write(), a_nested_list_write_round_trips_every_file_shape() (+73 more)

### Community 56 - "fusion_judge.rs"
Cohesion: 0.11
Nodes (30): Executor, T, a_judge_that_answers_with_no_readable_text_does_not_count_as_synthesis(), a_judged_answer_survives_the_extractor_check(), a_lone_panel_answer_is_returned_unjudged(), a_non_2xx_judge_is_reported_with_its_status(), a_refused_judge_degrades_instead_of_losing_the_panel(), a_synthesis_reaches_the_judge_as_one_user_turn() (+22 more)

### Community 57 - "discovery.rs"
Cohesion: 0.09
Nodes (27): a_model_without_declared_limits_reports_zero_rather_than_failing(), Catalog, Discovered, DiscoveredModel, DiscoveryError, Decode, Fetch, find_model() (+19 more)

### Community 58 - "app.js"
Cohesion: 0.12
Nodes (43): api(), asOf(), CATALOG, currentView(), editor(), fillUsage(), flip(), freshCombo() (+35 more)

### Community 59 - "import/mod.rs"
Cohesion: 0.06
Nodes (44): ImportArgs, block_on(), block_on_value(), guard_against_section_loss(), import_config(), limit_scope(), assemble(), carries_no_free_tier_rows_when_the_source_carries_none() (+36 more)

### Community 60 - "idempotency.rs"
Cohesion: 0.09
Nodes (28): wall_clock_secs(), now_ms(), a_claim_is_reported_in_flight_to_the_second_caller(), a_lapsed_claim_does_not_block_the_key_forever(), abort_releases_the_claim(), aborting_an_unheld_key_is_a_no_op(), an_expired_answer_replays_as_proceed_not_as_a_stale_body(), answer() (+20 more)

### Community 61 - "KeyError"
Cohesion: 0.06
Nodes (29): KeyError, AnonymousCredential, BadMasterKeyLen, BadParams, BadSignature, Crypto, Expired, LegacyV1 (+21 more)

### Community 62 - "webui.rs"
Cohesion: 0.07
Nodes (54): a_broken_gate_should_refuse_a_write_and_admit_a_read(), a_malformed_lifetime_should_be_refused(), a_public_origin_with_a_valid_token_should_be_admitted(), a_public_origin_without_a_token_should_be_refused(), a_rebinding_host_should_be_refused_whatever_the_token(), a_revoked_token_should_be_refused_by_the_panel(), a_settings_write_should_refuse_a_port_that_is_not_a_port(), an_armed_panel_should_admit_an_api_call_with_a_valid_token() (+46 more)

### Community 63 - "upgrade.rs"
Cohesion: 0.09
Nodes (31): atomic_replacement_should_preserve_the_installed_mode(), CHECKSUMS_ASSET, create_candidate(), is_github_download_url(), is_github_origin(), latest_release_redirect_should_return_only_a_github_release_tag(), LATEST_RELEASE_URL, MAX_ASSET_BYTES (+23 more)

### Community 64 - ".from_ar_config"
Cohesion: 0.08
Nodes (43): a_combo_advertises_the_smallest_window_it_can_be_dispatched_to(), a_combo_with_no_decidable_target_keeps_whatever_the_card_resolved(), a_config_that_names_nothing_produces_the_config_it_produced_before(), a_declared_combo_window_overrides_the_reduction(), a_declared_window_survives_an_unresolvable_chain(), admits_a_target_the_provider_row_lists(), admits_an_anonymous_free_tier_to_the_candidate_list_without_an_executor(), an_absent_models_list_admits_anything_the_registry_does() (+35 more)

### Community 65 - "codex.rs"
Cohesion: 0.08
Nodes (40): adds_the_missing_provider_keys_inside_the_block(), API_KEY_ENV, AUTH_ARGS, AUTH_COMMAND, AUTH_TABLE, CODEX_BUNDLED_ARGS, COMPACT_PERCENT, DEFAULT_BASE_URL (+32 more)

### Community 66 - "login.rs"
Cohesion: 0.11
Nodes (22): AuthorizeRequest, a_discard_leaves_another_provider_pending(), a_fresh_login_is_still_completable(), a_logout_can_discard_a_half_finished_login(), a_pruned_entry_leaves_no_row_behind(), a_started_login_is_pending(), a_status_row_carries_no_verifier_and_no_code(), a_status_row_names_the_provider_and_its_redirect() (+14 more)

### Community 67 - "servers"
Cohesion: 0.05
Nodes (41): enabled, transport, url, HEADROOM_PROXY_URL, TOKEN_SAVIOR_CLIENT, TOKEN_SAVIOR_PROFILE, TS_BASH_COMPACT, TS_BASH_REWRITE (+33 more)

### Community 68 - "dashboard.rs"
Cohesion: 0.14
Nodes (28): DashboardArgs, baked_base_path(), baked_base_path_is_empty_for_a_dist_without_the_sentinel(), baked_base_path_reads_the_dist_sentinel(), DASHBOARD_DIR_VAR, data_dir(), DEFAULT_DATA_SUBDIR, DEFAULT_MEMORY_MB (+20 more)

### Community 69 - "ExecError"
Cohesion: 0.10
Nodes (21): adapt_openai_chat(), ArExec, await_start(), ChatStream, ExecError, Aborted, Encode, EventStream (+13 more)

### Community 70 - "duration"
Cohesion: 0.05
Nodes (43): Dispatch, Dispatch<'a>, crate::ArExec, media_to_exec(), MediaBody, MediaEndpoint, ChatCompletions, Embeddings (+35 more)

### Community 71 - "live_path.rs"
Cohesion: 0.23
Nodes (34): adapts_one_model_then_fails_over_with_safe_attempt_provenance(), boot(), bypasses_the_cache_for_a_stream_and_says_so(), call(), calls(), counting_upstream(), counting_upstream_with(), counts_a_cache_hit_as_zero_attempts_upstream() (+26 more)

### Community 72 - "CanonicalChat"
Cohesion: 0.11
Nodes (30): bedrock_response_to_openai(), bedrock_tool(), bedrock_tool_choice(), BedrockStream, chat(), finish_reason(), finish_should_be_none_without_a_message_stop(), finish_should_carry_the_stop_reason_and_usage_once_the_stop_arrived() (+22 more)

### Community 74 - "Session"
Cohesion: 0.11
Nodes (23): refuses_to_build_a_url_for_a_session_with_no_authorize_endpoint(), authorize_url(), builds_an_authorize_url_carrying_the_rfc6749_and_7636_parameters(), classifies_an_exchange_invalid_grant_through_the_terminal_set(), encodes_a_redirect_uri_that_carries_its_own_query_string(), exchange_code(), generates_a_fresh_state_and_verifier_for_each_login(), generates_a_verifier_the_rfc7636_alphabet_and_length_permit() (+15 more)

### Community 75 - "handle_chat_inner"
Cohesion: 0.06
Nodes (45): Strng, ChainTarget, a_request_without_a_session_ignores_the_pin(), a_retired_head_is_skipped_and_its_sibling_model_is_not(), account_stream(), Accounted, admit(), an_open_breaker_is_skipped_and_the_rest_of_the_chain_is_not() (+37 more)

### Community 76 - "ar-registry/src/meta.rs"
Cohesion: 0.10
Nodes (28): check_embedded(), check_embedded_should_pass_for_the_shipped_tables(), EmbeddedError, Malformed, UnresolvedBaseUrl, answers_no_flat_rate_for_an_alias_no_entry_declares(), carries_a_candidate_context_window_for_the_named_providers(), carries_an_explicit_input_budget_separately_from_the_window() (+20 more)

### Community 77 - "ar-cache/src/lib.rs"
Cohesion: 0.06
Nodes (18): clock_never_reads_zero_after_boot(), entry_survives_one_millisecond_before_its_expiry(), HEADER_LEN, NO_STORE, policy_matches_the_class_not_the_code(), TTL_CLIENT_ERROR, TTL_SUCCESS, TtlPolicy (+10 more)

### Community 78 - "loadCatalog"
Cohesion: 0.60
Nodes (6): favs(), loadCatalog(), paintFavs(), priceText(), starBtn(), toggleFav()

### Community 79 - "grok.rs"
Cohesion: 0.09
Nodes (35): client_headers(), client_headers_should_name_the_token_auth_the_proxy_checks(), client_headers_should_omit_the_model_override_when_no_model_is_named(), CLIENT_IDENTIFIER, CLIENT_VERSION, DEFAULT_REASONING_EFFORT, drop_broken_unicode_escapes(), ensure_reasoning_include() (+27 more)

### Community 80 - "contract.rs"
Cohesion: 0.09
Nodes (17): a_deadline_splits_its_budget_across_the_targets_left(), a_spent_deadline_splits_to_nothing(), an_unmetered_window_is_all_headroom(), candidate_defaults_every_added_signal_to_neutral(), candidate_defaults_to_unpriced_and_unranked(), clamps_a_zero_weight_to_one(), Deadline, headroom_is_the_free_fraction_of_the_window() (+9 more)

### Community 81 - "reframe.rs"
Cohesion: 0.10
Nodes (29): a_whole_reply_should_leave_an_undeclared_tool_name_alone(), a_whole_reply_should_restore_a_namespace_that_carries_the_separator(), a_whole_reply_should_restore_the_namespace_on_a_tool_call(), anthropic_stream_should_open_a_tool_use_block_for_each_call(), anthropic_stream_should_wrap_text_in_one_block_and_end_with_message_stop(), completion(), completion_should_lift_a_responses_reply_into_a_chat_completion(), FALLBACK_ID (+21 more)

### Community 82 - "40 — The project closing outline: what remains, in what order, and what "done" means"
Cohesion: 0.05
Nodes (39): 0.1 The proxy (the data plane), 0.2 The panel (`/ui`), 0.3 The CLI (the agent surface), 0.4 The compiled dashboard (the second surface), 0.5 Release, operations and the deployment, 0.6 The release rule — stated once, relied on everywhere, 0. What "done" means here, 1. The state in one table (+31 more)

### Community 83 - "initiate_device"
Cohesion: 0.12
Nodes (33): accepts_a_camel_case_grant_whose_single_code_is_both_halves(), browse(), device_endpoint(), device_endpoint_recording_paths(), device_session(), DeviceGrant, ends_the_poll_when_the_provider_answers_a_terminal_refresh_row(), falls_back_to_the_rfc_default_when_the_provider_names_no_interval() (+25 more)

### Community 84 - "ar-mcp/src/lib.rs"
Cohesion: 0.09
Nodes (20): every_tool_has_a_unique_name(), search_can_return_more_than_one_hit(), search_finds_a_tool_by_wire_name_fragment(), search_is_case_insensitive(), search_matches_the_one_liner_too(), search_preserves_catalog_order(), search_returns_nothing_for_a_word_no_tool_uses(), search_with_no_query_lists_the_whole_catalog() (+12 more)

### Community 85 - ".feed"
Cohesion: 0.14
Nodes (25): a_line_over_the_cap_is_not_kept_for_accounting(), a_partial_line_that_never_completes_yields_no_usage(), a_partial_line_yields_no_usage_until_it_is_complete(), an_over_cap_line_and_the_line_after_it_can_share_one_chunk(), an_over_cap_line_does_not_swallow_the_line_that_follows_it(), closes_stream(), data_json(), frame_carries_text() (+17 more)

### Community 86 - "with"
Cohesion: 0.05
Nodes (37): concurrency, cancel-in-progress, group, CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS, CFLAGS_x86_64_unknown_linux_musl, TAG, tag, jobs (+29 more)

### Community 87 - "ar-translate/src/tools.rs"
Cohesion: 0.09
Nodes (44): render_claude_body(), render_openai_responses_body(), anthropic_tool_choice_should_render_any_when_required(), anthropic_tools_should_render_input_schema_when_a_custom_tool_is_declared(), empty_schema(), gemini_tool_config_should_allow_only_the_named_function_when_one_is_forced(), gemini_tools_should_flatten_every_declaration_when_grouped(), openai() (+36 more)

### Community 88 - "OutboundWire"
Cohesion: 0.14
Nodes (12): OutboundWire, .ALL, Antigravity, Bedrock, Claude, Clova, Cursor, Gemini (+4 more)

### Community 89 - "2. Findings"
Cohesion: 0.05
Nodes (36): 1. Executive summary, 2. Findings, 3. Refactor plan, 4. Not in this refactor (separate owners), 5. Approvals and guardrails, 6. Free-endpoint verification (evidence for lane decisions), 7. Evidence index, 8. What success looks like (+28 more)

### Community 90 - "mcp.rs"
Cohesion: 0.12
Nodes (29): a_login_target_carries_credential_names_not_values(), an_oauth_block_without_endpoints_is_not_offered_as_loggable(), attributes_audit_rows_to_a_key_name_not_a_value(), AUDIT_FILE, auth_targets(), build(), builds_a_host_over_the_configured_combos(), builds_a_login_target_from_an_oauth_block() (+21 more)

### Community 91 - "ar-tokens/src/lib.rs"
Cohesion: 0.08
Nodes (26): Quota, Cap, CostReport, DenyReason, TokenCap, Unauditable, Unpriced, UsdCap (+18 more)

### Community 92 - "OAuthSession"
Cohesion: 0.14
Nodes (7): OAuthSession, read_session(), SessionKind, .ALL, Anonymous, Device, Refresh

### Community 93 - "cache_contract.rs"
Cohesion: 0.13
Nodes (19): a_2xx_expires_after_its_ttl(), a_different_body_misses_when_one_is_cached(), a_different_tenant_misses_when_one_is_cached(), an_idempotency_store_at_capacity_never_exceeds_it(), assert_size_at_most(), body(), cache_falls_back_to_the_disk_tier_on_a_memory_miss(), disk_tier_refuses_to_exceed_its_byte_cap() (+11 more)

### Community 94 - "dispatch_fusion"
Cohesion: 0.14
Nodes (24): asks_every_panel_member_when_fusion(), block(), Body, caps_the_fan_out_at_the_reference_ceiling(), chained_request(), dispatch_fusion(), dispatch_pipeline(), drops_a_panel_member_whose_body_exceeds_the_cap() (+16 more)

### Community 95 - "tests.rs"
Cohesion: 0.11
Nodes (20): Commit, Deferred, Resolved, deferred_response(), KEEPALIVE_INTERVAL, race_window(), a_deferred_body_is_a_stream_not_a_buffered_answer(), a_deferred_failure_is_named_in_band() (+12 more)

### Community 96 - "ar-exec/src/bedrock.rs"
Cohesion: 0.11
Nodes (22): be32(), converse_url(), converse_url_should_percent_encode_a_model_with_a_colon(), crc32(), crc32_should_match_the_standard_check_value(), CRC_TABLE, Decoder, encode_segment() (+14 more)

### Community 97 - "LoginError"
Cohesion: 0.10
Nodes (27): answers_the_browser_with_a_failure_page_when_the_state_does_not_match(), answers_the_browser_with_a_page_when_the_code_is_captured(), CallbackListener, captures_the_code_when_the_provider_redirects_with_the_expected_state(), code_in(), converts_a_terminal_exchange_fault_into_the_typed_exec_error(), ExecError, io_reason() (+19 more)

### Community 98 - "policy.rs"
Cohesion: 0.12
Nodes (24): Limits, a_cap_row_reads_its_three_arms(), a_cap_without_a_ledger_is_not_a_cap(), a_per_key_row_governs_its_own_ceiling(), a_per_target_ceiling_is_read_by_its_target_name(), a_response_only_row_arms_no_cap(), a_row_without_a_window_measures_cumulatively(), a_scoped_row_arms_its_own_ceiling_for_its_own_model() (+16 more)

### Community 99 - "Candidate"
Cohesion: 0.09
Nodes (35): Candidate, affinity_key(), affinity_leader(), affinity_target(), by_affinity(), by_cached_prefix(), by_context_window(), by_cursor() (+27 more)

### Community 100 - "ConfigError"
Cohesion: 0.08
Nodes (16): ConfigError, BadLimitWindow, BadOAuthUrl, BadStreamStartTimeout, ContradictoryOAuth, EmptyApiKeys, EmptyCapabilityModel, Expand (+8 more)

### Community 101 - "trace.rs"
Cohesion: 0.08
Nodes (9): day_index(), open_day(), PREFIX, prune(), SECS_PER_DAY, SHUTDOWN_POLL, SUFFIX, TraceWriter (+1 more)

### Community 102 - "combos.rs"
Cohesion: 0.17
Nodes (29): build(), canonical_provider(), catalog(), check_combo_id(), ComboData, ComboGraph, db(), DetailedStep (+21 more)

### Community 103 - "strip_comments"
Cohesion: 0.16
Nodes (41): applies_builder_defaults_when_object_omits_them(), bedrock_should_resolve_to_the_converse_wire_on_the_default_region(), bindings(), collect_siblings(), entries(), Entry, env_hint(), gitlab_should_resolve_to_the_code_suggestions_endpoint_with_a_pasted_token() (+33 more)

### Community 104 - "caveman.rs"
Cohesion: 0.11
Nodes (32): abbreviates_a_noun_only_at_the_ultra_rung(), ABBREVIATIONS, behaves_like_the_bare_engine_at_the_default_level(), caveman(), caveman_at(), caveman_with_stats(), cleanup(), code_dominant() (+24 more)

### Community 105 - "engine.rs"
Cohesion: 0.09
Nodes (22): accepts_the_auto_prefix_case_insensitively(), auto_variant_for_model(), AutoVariant, .ALL, Balanced, Chaos, Cheap, Coding (+14 more)

### Community 107 - "ObsError"
Cohesion: 0.11
Nodes (14): AuditLine, AuditLedger, ct_eq(), decode(), encode(), expired(), RAW_MARK, RAW_TTL_SECS (+6 more)

### Community 108 - "Strategy"
Cohesion: 0.07
Nodes (26): every_live_strategy_name_round_trips(), Strategy, Auto, CacheOptimized, ContextOptimized, ContextRelay, CostOptimized, Deferred (+18 more)

### Community 109 - "translator_golden.rs"
Cohesion: 0.05
Nodes (50): AnthropicBlock, AnthropicBlockContent, Blocks, Other, Text, bedrock_image(), bedrock_tool_use(), CanonicalResponse (+42 more)

### Community 110 - "Scope"
Cohesion: 0.07
Nodes (14): parse_rejects_an_unknown_name_rather_than_dropping_it(), Scope, .ALL, .COMBOS, .COMPLETIONS, .EXECUTE, .HEALTH, .MODELS (+6 more)

### Community 111 - "sse.rs"
Cohesion: 0.13
Nodes (20): DATA_PREFIX, decode_all(), DEFAULT_FRAME_CAP, DONE, errors_when_frame_exceeds_cap(), flushes_unterminated_trailing_frame(), frame_payload(), handles_crlf_terminators() (+12 more)

### Community 112 - "Host"
Cohesion: 0.12
Nodes (6): AuthTarget, Host, HostCombo, http_service(), serve_http(), serve_stdio()

### Community 113 - "ar-server/src/translate.rs"
Cohesion: 0.09
Nodes (31): ArTranslate, accepts_a_body_that_is_valid_for_both_anthropic_and_chat(), accepts_a_responses_body_on_its_own_route(), accepts_an_anthropic_messages_body_on_its_own_route(), accepts_an_ollama_body_on_its_own_route(), converts_an_ollama_body_rather_than_passing_it_through(), deserialize_messages_array(), DialectHead (+23 more)

### Community 114 - "Import parity gap list"
Cohesion: 0.06
Nodes (30): 12 — Import parity audit: OmniRoute "visible and enabled" vs `aroute import`, 1.1 The provider tree has no visibility field, 1.2 What replaces the flag: five runtime switches, 1.3 Counts today, 1. Enabled / disabled: where is the flag?, 2.1 Route, 2.2 What it returns, 2.3 Direct answers (+22 more)

### Community 115 - "ar-compress/src/lib.rs"
Cohesion: 0.11
Nodes (19): caveman_at_with_stats(), Engines, ENGINES, behaves_like_the_bare_engine_at_the_default_level(), collapses_a_pair_only_when_aggressive(), collapses_a_quadruple_at_every_rung(), keeps_blank_runs_which_carry_structure(), keeps_run_when_below_threshold() (+11 more)

### Community 116 - "ar-mcp/src/audit.rs"
Cohesion: 0.13
Nodes (21): AUDIT, AUDIT_OUTPUT_LIMIT, AuditError, Commit, Redb, audits_when_tool_called(), CallOutcome, Denied (+13 more)

### Community 117 - "35 — Cap-surface removal plan: closing every path that can put a `limits:` row back"
Cohesion: 0.09
Nodes (22): paneBudgets(), 0. The release path, stated once, 10. Acceptance for this plan, 1. The problem, stated precisely, 2.1 The arms, arm by arm, 2.2 Two engine gaps — OUT OF SCOPE for this plan, 2. What the engine actually enforces, 35 — Cap-surface removal plan: closing every path that can put a `limits:` row back (+14 more)

### Community 118 - "webui/auth.rs"
Cohesion: 0.15
Nodes (20): a_broken_gate_still_admits_a_read_but_refuses_a_write(), admits(), an_armed_panel_admits_a_write_token(), an_armed_panel_admits_an_execute_completions_token(), an_armed_panel_refuses_a_read_only_token(), an_armed_panel_refuses_a_request_with_no_credential(), an_armed_panel_refuses_a_token_from_another_master(), an_unarmed_panel_admits_a_request_without_a_credential() (+12 more)

### Community 119 - "Strategy"
Cohesion: 0.08
Nodes (25): Strategy, Auto, CacheOptimized, ContextOptimized, ContextRelay, CostOptimized, Deferred, ExpiryFirst (+17 more)

### Community 120 - "p5.rs"
Cohesion: 0.07
Nodes (28): Cache, Bypass, Hit, Miss, Stale, Decision, Defer, Failover (+20 more)

### Community 121 - "ResponseMeta"
Cohesion: 0.19
Nodes (14): computes_speed_from_completion_tokens_over_elapsed_time(), marks_an_unknown_model_unpriced_rather_than_free(), normalizes_an_anthropic_body_with_cache_counters(), omits_speed_when_the_elapsed_time_is_zero(), prices_the_usage_it_normalized(), reads_usage_when_the_body_carries_one(), reports_the_token_pair_the_headers_print(), reports_zero_speed_for_a_response_with_no_completion_tokens() (+6 more)

### Community 122 - "build-calllog-worker.mjs"
Cohesion: 0.07
Nodes (20): alias, AR_ROOT, argv, entryFile, envGuard, hardenedCode, HERE, removed (+12 more)

### Community 123 - "ar-server/src/toon.rs"
Cohesion: 0.47
Nodes (8): cards(), DEFAULT_FIELDS, falls_back_to_default_fields_when_none_requested(), honours_a_narrower_field_selection(), models(), renders_definitive_empty_state(), renders_header_with_count_and_fields(), renders_one_tab_separated_row_per_model()

### Community 124 - "exec.rs"
Cohesion: 0.06
Nodes (45): Connected, a_custom_wire_is_not_dispatchable(), admits_every_named_wire_into_the_candidate_list(), an_anthropic_wire_is_dispatchable(), auth(), carries_an_expiry_onto_the_token_it_hands_over(), carries_provider_headers_into_the_dispatch_bundle(), carries_the_session_token_on_an_oauth_dispatch() (+37 more)

### Community 125 - "ar-obs/src/metrics.rs"
Cohesion: 0.11
Nodes (13): CACHES, Cell, DECISIONS, DURATION_US, FAMILIES, Histogram, lock(), labels! (+5 more)

### Community 126 - "AttemptOutcome"
Cohesion: 0.07
Nodes (28): a_success_body_past_the_cap_is_truncated_for_the_scan_not_the_relay(), a_success_body_under_the_cap_is_untouched(), abort_reason(), AbortReport, attempt_diagnostic_should_bound_unusually_long_target_names(), attempt_loop_capped_with_pins(), AttemptDiagnostic, AttemptOutcome (+20 more)

### Community 127 - "PricingTable"
Cohesion: 0.16
Nodes (15): flat_rate_table(), costs_zero_but_priced_when_flat_rate_provider(), marks_flat_rate_providers_from_registry(), matches_row_case_insensitively(), Prices, prices_known_model_when_loaded_from_registry(), prices_known_model_when_row_present(), PricingTable (+7 more)

### Community 128 - "Bytes"
Cohesion: 0.12
Nodes (25): ChunkStream, CutFlag, abort_on_cut(), block_on_stream(), clean_end(), Continuation, continuation_for(), ContinuationTarget (+17 more)

### Community 129 - "H"
Cohesion: 0.13
Nodes (27): filterActive(), H(), loadOlderLog(), loadUsageView(), logMoreRow(), logQuery(), logRow(), paintLog() (+19 more)

### Community 130 - "Intensity"
Cohesion: 0.11
Nodes (14): defaults_a_bare_engine_to_the_middle_of_its_own_ladder(), Engine, Caveman, Lite, Rtk, Intensity, Aggressive, .ALL (+6 more)

### Community 131 - "ResponseMeta"
Cohesion: 0.10
Nodes (20): a_chain_with_no_budget_left_is_refused_and_names_the_models(), a_fusion_panel_member_over_its_budget_is_not_dispatched_to(), a_key_over_its_own_ceiling_is_refused_even_for_a_target_with_its_own(), a_target_over_its_own_budget_hands_the_request_to_a_sibling(), a_window_counts_spend_inside_it(), a_window_keeps_spend_outside_it_from_counting(), controller(), CutRecord (+12 more)

### Community 132 - "Tool"
Cohesion: 0.11
Nodes (20): Audit, Tool, .ALL, AuthComplete, AuthLoginUrl, AuthLogout, AuthStatus, CheckQuota (+12 more)

### Community 133 - "27 — /ui dashboard: contrast with the OmniRoute frontend, audit, and the upgrade plan"
Cohesion: 0.07
Nodes (27): 0. How to verify every claim in this doc, 1.1 What the operator sees today, 1.2 The `Origin` check does not fire on plain GETs, 1. The headline: the dashboard works on the box and does not work on the public URL, 27 — /ui dashboard: contrast with the OmniRoute frontend, audit, and the upgrade plan, 2.1 The mechanism, 2.2 The measured impact (2026-10-19, from this box, over the public URL), 2.3 What an attacker can reach today (+19 more)

### Community 134 - "Json"
Cohesion: 0.26
Nodes (28): means_the_same(), raw_keys(), set_env_var(), bad_request(), body_error(), budgets(), conflict(), Ctx (+20 more)

### Community 135 - "ar-cli/src/toon.rs"
Cohesion: 0.11
Nodes (22): body(), borrows_when_value_fits(), clip(), DEFAULT_FIELDS, defaults(), falls_back_to_defaults_when_fields_blank(), hatches_full_flag_only_when_truncated(), HINT (+14 more)

### Community 136 - "send"
Cohesion: 0.15
Nodes (25): a_credential_the_gate_accepts_passes_through(), a_cross_origin_request_gets_its_origin_echoed_with_vary(), a_foreign_credential_is_refused_and_never_echoed(), a_google_api_key_authenticates_a_gated_request(), a_model_whose_own_deadline_expires_is_a_504_naming_that_model(), a_preflight_admits_the_omniroute_compression_alias(), a_refused_credential_is_served_under_the_degrade_mode(), a_tokenized_alias_path_authenticates_a_gated_request() (+17 more)

### Community 137 - "tests/keys.rs"
Cohesion: 0.09
Nodes (27): a_credential_cannot_be_moved_to_another_key_id(), a_credential_cannot_be_read_by_another_provider(), a_credential_cannot_be_read_without_the_master_key(), a_revocation_written_by_one_handle_kills_the_token_for_both(), a_second_handle_may_write_while_the_first_is_open(), an_access_token_is_short_and_its_refresh_is_long(), an_unscoped_token_does_nothing(), every_encryption_uses_a_fresh_nonce() (+19 more)

### Community 138 - "ProviderConfig"
Cohesion: 0.06
Nodes (19): a_fully_auth_locked_set_is_refused(), a_throttled_credential_moves_traffic_to_the_next(), a_throttled_set_is_not_auth_locked(), an_expired_lockout_is_dispatchable_again(), concurrency_aware_key_selection_picks_idle_sibling_over_busy_key(), drain_chat(), exponential_backoff_on_repeated_throttles(), flatten() (+11 more)

### Community 139 - "2. Empirical Red-Team Findings & Validation Evidence"
Cohesion: 0.08
Nodes (25): 1.1 Preserve HTTP 400 on Exhausted Rejections, 1.2 Extend `classify_400` and `json_error_has_code`, 1. Executive Summary & Incident Overview, 2.1 Align Advertised Context Length, 2.1 Direct Reproduction via Public Cloudflare Endpoint, 2.2 Add Redundant Fallbacks to Single-Target Combos, 2.2 Loopback Verification on VPS (Origin Truth), 2.3 Cloudflare Passthrough Behavior on HTTP 400 (+17 more)

### Community 140 - "PACK-AS-SENT.md"
Cohesion: 0.08
Nodes (25): FILE: crates/ar-route/src/attempt.rs (lines 712,727), FILE: crates/ar-route/src/attempt.rs (lines 753,1408), FILE: crates/ar-route/src/attempt.rs (lines 960,1408), FILE: crates/ar-route/src/resilience.rs (lines 35,62), FILE: crates/ar-route/src/resilience.rs (lines 55,906), FILE: crates/ar-route/src/strategy.rs (lines 346,937), FILE: crates/ar-server/src/app.rs (lines 446,457), FILE: research/audits/context-pack-2026-11-29-fallback-rotation-architecture/LIVE-CONFIG-EXTRACT.md (lines 1,162) (+17 more)

### Community 141 - "41 — Publish the dashboard on the hostname, behind OmniRoute's own auth"
Cohesion: 0.18
Nodes (11): §10 — The open items, §1 — Serving topology: a path on the `aroute` hostname — `/dash`, §2 — The auth configuration, exactly, §3 — The launch, as a service, 41 — Publish the dashboard on the hostname, behind OmniRoute's own auth, §4 — Delivery, concretely, §5 — The rebuild decision and the security delta, §7 — The security control set (+3 more)

### Community 142 - "simulate.rs"
Cohesion: 0.22
Nodes (14): caps_the_chain_at_max_attempts(), chain_from(), combo(), dry_runs_without_dispatch_when_simulate(), errors_when_pool_empty(), never_repeats_a_provider_in_the_chain(), plan_drives_the_attempt_loop_from_its_first_entry(), pool() (+6 more)

### Community 143 - "TargetLoads"
Cohesion: 0.18
Nodes (14): a_double_release_does_not_wrap_the_in_flight_count(), an_observed_outcome_is_clamped_into_range(), an_observed_outcome_reaches_the_load_table(), by_least_used(), by_p2c(), execution_key(), healthy(), p2c_prefers_the_observed_healthier_target() (+6 more)

### Community 144 - "TokenError"
Cohesion: 0.14
Nodes (15): check_quota(), cost_report(), TokenError, Sqlite, Analytics, from_connection_should_add_the_provider_column_to_an_old_failures_table(), has_column(), Ledger (+7 more)

### Community 145 - "Action"
Cohesion: 0.22
Nodes (8): Action, Admit, Decrypt, Encrypt, Issue, Match, Revoke, Verify

### Community 146 - ".as_str"
Cohesion: 0.11
Nodes (24): a_provider_without_a_reading_carries_no_quota(), a_server_with_no_master_key_has_no_gate(), a_stored_quota_reading_reaches_the_target(), an_auto_family_strategy_name_loads_as_a_routable_strategy(), builds_a_multi_provider_chain_from_two_dispatchable_targets(), builds_one_candidate_per_combo_target_that_can_be_dispatched(), carries_a_custom_providers_endpoint_when_it_declares_one(), carries_price_into_candidates() (+16 more)

### Community 147 - "src/admit.rs"
Cohesion: 0.17
Nodes (11): a_released_permit_serves_the_waiter(), a_waiter_times_out_and_reports_the_budget(), an_exhausted_rpm_lease_sheds_the_next_request(), batch_sheds_immediately_rather_than_queueing(), heavy_holds_at_most_a_fifth_of_in_force_capacity(), protects_interactive_when_heavy_floods(), retry_after_secs(), RpmLeases (+3 more)

### Community 148 - "Lookup"
Cohesion: 0.23
Nodes (6): CacheState, Bypass, Hit, Miss, Lookup, lookup_body_is_only_present_on_a_hit()

### Community 149 - "limits_set"
Cohesion: 0.11
Nodes (32): CostReport, CostReportArgs, SyncArgs, a_first_write_with_no_existing_file_backs_up_nothing(), cost_report(), cost_report_json(), cost_report_on_a_host_with_no_ledger_creates_nothing(), cost_report_prints_the_same_rows_the_mcp_tool_would() (+24 more)

### Community 150 - "url.rs"
Cohesion: 0.17
Nodes (21): an_absolute_endpoint_url_replaces_the_base_entirely(), an_endpoint_overrides_even_the_gemini_member_path(), an_endpoint_path_joins_onto_the_base(), an_endpoint_path_that_the_base_already_carries_is_not_doubled(), CHAT_PATH, chat_url(), dispatch_url(), endpoint_url() (+13 more)

### Community 151 - "CredentialStore"
Cohesion: 0.13
Nodes (7): Cached, engine_for(), GATE_ROW, LiveGate, CredentialStore, Placement, row()

### Community 152 - "resolve_target"
Cohesion: 0.09
Nodes (19): QuotaWindow, a_quota_signal_makes_the_headroom_strategy_rank(), admits_model(), anonymous_entry(), ComboError, CustomProvider, EmptyCombo, MalformedJudgeModel (+11 more)

### Community 153 - ".render_request"
Cohesion: 0.19
Nodes (24): adapts_only_declared_optional_parameters_for_the_exact_target_model(), asks_a_streaming_openai_request_for_its_usage(), asks_for_usage_when_the_target_omits_something_else(), dispatch_shape(), dispatches_a_claude_wire_provider_in_the_anthropic_dialect(), dispatches_a_clova_wire_provider_in_the_clova_dialect(), dispatches_a_cursor_wire_provider_in_the_cursor_dialect(), dispatches_a_gemini_wire_provider_in_the_gemini_dialect() (+16 more)

### Community 154 - "selection.rs"
Cohesion: 0.17
Nodes (17): score_pool(), Scored, AutoSelector, CLEAR_WINNER, group_into_tiers(), promotes_half_of_rest_when_mid_is_empty(), puts_equal_scores_all_in_top(), rank() (+9 more)

### Community 155 - "usage.rs"
Cohesion: 0.16
Nodes (5): finite(), finite_at(), logged_input_tokens(), logged_output_tokens(), present()

### Community 156 - "Dashboard surface audit — 2026-10-22"
Cohesion: 0.09
Nodes (21): 1. How the dashboard is created, and do we have its source?, 2. Wiring into the aroute binary, 3. The "Server is experiencing issues" banner — root-caused, fixed, verified, 4. WebSockets — the honest verdict (ledger F13, register DASH-07), 5. Database/config integration — the drift map, 6. Red-team: the bind bug, redundancy, over-engineering, fragmentation, 7. Runtime RSS and optimization, 8. What the operator should do next (ranked) (+13 more)

### Community 157 - "The config-write surface: an outline-plan for closing it"
Cohesion: 0.09
Nodes (22): 1. The full inventory (measured, not assumed), 2. What this plan deliberately does not do, 3. The phases, dependency-ordered, 4. Cross-cutting, applies to every phase, 5. Risks, and how each is handled, 6. Rollback, 7. Closes, 8. Open findings, recorded by what found them (+14 more)

### Community 158 - "install.sh"
Cohesion: 0.20
Nodes (22): detect_harnesses(), die(), download_release_file(), ensure_path(), gen_secret(), have_systemd(), install_dashboard(), install_dashboard_unit() (+14 more)

### Community 159 - "build"
Cohesion: 0.21
Nodes (20): build(), bundled(), carries_the_lanes_own_context_window(), clears_code_mode_behaviour_a_non_codex_lane_cannot_use(), clones_the_template_so_the_system_prompt_survives(), CODE_MODE_OVERRIDES, cut_reasoning_levels(), does_not_ask_codex_for_the_freeform_apply_patch_tool() (+12 more)

### Community 160 - "ar-server/src/lib.rs"
Cohesion: 0.09
Nodes (20): TERMINAL_REFRESH_STATUS, BindError, Malformed, NotPublic, CORS_HEADERS, CORS_METHODS, MAX_BODY_BYTES, REQUEST_TIMEOUT (+12 more)

### Community 161 - "Error"
Cohesion: 0.10
Nodes (17): a_transport_failure_carries_the_sdk_message(), Error, Audit, Auth, BadArgument, Json, MissingArgument, NoPendingSession (+9 more)

### Community 162 - ".new"
Cohesion: 0.14
Nodes (22): a_pool_arm_never_cools_a_sibling_model(), a_refailure_past_the_window_restarts_at_the_base(), a_single_member_pool_records_nothing(), a_spent_shared_allowance_cools_every_alias(), a_throttled_lockout_is_capped_at_thirty_minutes(), an_exact_lock_does_not_shorten_a_longer_one(), an_unavailable_lockout_is_capped_at_the_provider_backoff_ceiling(), escalation_survives_the_predispatch_seam() (+14 more)

### Community 163 - "scrub-sponsors.cjs"
Cohesion: 0.12
Nodes (19): BANNERS, BLANK_PATHS, blankAllLeaves(), DELETE_KEYS, errors, files, fs, hasMarker() (+11 more)

### Community 164 - "arc"
Cohesion: 0.14
Nodes (14): as_str(), as_str_borrows_without_allocating(), intern(), a_zero_cap_keeps_nothing(), Audit, DEFAULT_CAP, default_cap_is_bounded(), drops_the_oldest_at_the_cap() (+6 more)

### Community 165 - "btreemap"
Cohesion: 0.14
Nodes (19): Connection, ConnectionData, db(), NODE_PROTOCOL, read(), scratch(), should_collapse_several_keys_on_one_node_into_one_provider(), should_point_the_key_ref_at_the_provider_itself() (+11 more)

### Community 166 - "lifecycle.rs"
Cohesion: 0.11
Nodes (12): to_lifecycle_json(), LifecycleFile, LifecycleRecord, model_lifecycle(), global(), is_blank(), LIFECYCLE_GENERATED_AT, MODEL_LIFECYCLE_JSON (+4 more)

### Community 167 - "main.rs"
Cohesion: 0.16
Nodes (14): usage_exit_code(), ALLOC, code(), EXIT_ERROR, EXIT_USAGE, exits_two_when_fields_value_unknown(), exits_two_when_flag_unknown(), exits_two_when_required_prompt_missing() (+6 more)

### Community 168 - "Admission"
Cohesion: 0.15
Nodes (7): Admission, Lane, Batch, Heavy, Interactive, .PRIORITY, Lease

### Community 169 - "order.rs"
Cohesion: 0.17
Nodes (18): canonical_order(), COMBO_GROUP, group_sort_priority(), provider_rank(), ranks(), RANKS, ranks_of(), Section (+10 more)

### Community 170 - "resilience.rs"
Cohesion: 0.11
Nodes (20): BREAKER_BACKOFF_STEPS, clamps_backoff_at_max(), clears_cooldown_on_success(), counts_consecutive_failures(), DEFAULT_BASE_BACKOFF, DEFAULT_MAX_BACKOFF, grows_backoff_with_consecutive_failures(), HALF_OPEN_PROBES (+12 more)

### Community 171 - "Resilience"
Cohesion: 0.17
Nodes (9): Breaker, BreakerClass, Key, OAuth, BreakerState, Closed, HalfOpen, Open (+1 more)

### Community 172 - "Reframer"
Cohesion: 0.26
Nodes (3): payload_of(), Reframer, Tool

### Community 173 - "ci.yml"
Cohesion: 0.11
Nodes (20): concurrency, cancel-in-progress, group, jobs, lint, test, runs-on, steps (+12 more)

### Community 174 - "inject.rs"
Cohesion: 0.13
Nodes (17): Automaton, build(), DELIMITER_PHRASES, JAILBREAK_PHRASES, MAX_SCAN_BYTES, normalize(), OVERRIDE_MODS, OVERRIDE_NOUNS (+9 more)

### Community 175 - "keys"
Cohesion: 0.10
Nodes (19): combos, compression, id, strategy, targets, engine, keys, cline (+11 more)

### Community 176 - "serve.rs"
Cohesion: 0.13
Nodes (14): RunArgs, ServeArgs, candidates_for(), CHEAP, DRAIN_WINDOW, leaves_a_target_unpriced_when_the_catalog_has_no_row(), OBS_DIR_VAR, picks_cheapest_priced_target_for_cost_optimized() (+6 more)

### Community 177 - "ServiceUnit"
Cohesion: 0.12
Nodes (17): ServiceAction, Disable, Enable, Restart, Start, Status, Stop, ServiceArgs (+9 more)

### Community 178 - "28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place"
Cohesion: 0.25
Nodes (7): 02 — Port as reference from OmniRoute, Deferred routing parity (P2, not dropped), exec/ <- `open-sse/executors/`, Landed since the deferred table was written (2026-10-03), registry/ <- `open-sse/config/`, Strategy-name notes, translate/ <- `open-sse/translator/`

### Community 179 - "OAuthKind"
Cohesion: 0.16
Nodes (9): OAuthKind, .ALL, Claude, Cline, Codex, Cursor, GeminiCli, GrokCli (+1 more)

### Community 180 - "ServerConfig"
Cohesion: 0.10
Nodes (13): a_combo_keeps_the_floor_when_neither_source_resolves(), a_discovered_window_resolves_a_provider_the_registry_omits(), ComboTarget, DefaultChain, Combo, Flat, ModelWindow, route_combo() (+5 more)

### Community 181 - "deferred/e2e.rs"
Cohesion: 0.31
Nodes (14): a_failure_after_the_window_is_named_in_band_not_as_a_status(), a_fast_failure_keeps_its_real_status_even_with_the_window_armed(), a_non_streaming_request_is_never_deferred(), a_slow_upstream_gets_bytes_before_it_answers(), a_window_at_or_above_the_deadline_does_not_defer(), body_of(), chat(), chat_no_stream() (+6 more)

### Community 182 - "CanonicalChat"
Cohesion: 0.25
Nodes (14): chat(), completion_chunks(), completion_chunks_should_stream_the_role_text_and_finish_reason(), FILE_NAME, gitlab_response_to_openai(), now_secs(), render_gitlab_body(), render_should_always_ask_for_a_whole_reply() (+6 more)

### Community 183 - "LaneSpec"
Cohesion: 0.20
Nodes (5): LaneSpec, .BATCH, .HEAVY, .INTERACTIVE, LaneState

### Community 184 - "7. Open items — the first one decides the whole plan"
Cohesion: 0.29
Nodes (7): 7. Open items — the first one decides the whole plan, O2 — Is `REQUIRE_API_KEY` honoured in practice?, O3 — Do the `docs/16` numbers still match this dist?, O4 — The legacy `sk-omni-` row, O5 — The `keytar` rebuild, O6 — The `docs/16` §6-B estimate, O7 — The dashboard's health endpoint path

### Community 186 - "key.rs"
Cohesion: 0.20
Nodes (15): different_field_names_with_equal_values_do_not_collide(), distinct_models_do_not_share_an_entry(), distinct_tenants_do_not_share_an_entry(), field_name_order_in_key_of_does_not_matter(), hex_round_trips_to_the_digest(), key_of(), nested_objects_are_sorted_not_just_the_top_level(), push_string() (+7 more)

### Community 187 - "edit_provider"
Cohesion: 0.23
Nodes (19): edit_auth_command(), edit_provider(), insert_into_table(), insert_raw_into_table(), insert_top_level(), line_content(), line_ending(), line_terminator() (+11 more)

### Community 189 - "HttpRefresher"
Cohesion: 0.17
Nodes (6): BreakerEntry, clears_the_breaker_when_a_refresh_succeeds(), HttpRefresher, Client, RefreshBreaker, reopens_the_breaker_once_the_cooldown_has_elapsed()

### Community 190 - "Rule"
Cohesion: 0.13
Nodes (14): Injection, Rule, DelimiterInjection, Jailbreak, Override, RoleHijack, SystemLeak, Verdict (+6 more)

### Community 191 - "codec.rs"
Cohesion: 0.15
Nodes (12): decode(), decodes_uppercase(), deserialize(), DIGITS, encode(), encoded_len(), encoded_len_matches_the_encoder_for_the_envelope_field_sizes(), nibble() (+4 more)

### Community 192 - "super"
Cohesion: 0.26
Nodes (11): a_zero_refill_never_admits(), admits_a_burst_of_rpm_then_meters(), bounds_the_bucket_map(), Bucket, burst_never_exceeds_max_tokens(), keeps_keys_isolated(), Limiter, limiter() (+3 more)

### Community 193 - "38 — Fix plan: the 402 `model_token_cap` on `minimax-m3.1-flash`"
Cohesion: 0.11
Nodes (19): 0. The one-line cause, 1.1 `aroute-limits-guard.py` — a sixth, out-of-tree writer, 1.2 It destroys data on every restore (a second defect, same file), 1.3 Why it beats every removal, 1. How it got armed (the part the previous plan could not explain), 2.1 `model_tokens` applies to **every** model the key requests (not just that model), 2.2 A chain whose every target is capped is refused with no fallback, 2.3 The refusal is indistinguishable from a provider outage (+11 more)

### Community 194 - "Findings"
Cohesion: 0.11
Nodes (18): Audit Report: artificial-route vs OmniRoute vs agentgateway, Correction to prior briefs, F-CRIT-1: OAuth dispatch — executors and browser login landed, F-CRIT-2: No local credential store — FIXED, F-CRIT-3: Custom providers unroutable — FIXED, F-HIGH-1: Per-combo compression not wired — FIXED, F-HIGH-2: No candidate-pool bench — **FIXED**, F-HIGH-3: No model discovery/sync — PARTIAL (staleness warning landed) (+10 more)

### Community 195 - "mock_upstream.rs"
Cohesion: 0.29
Nodes (12): aborts_when_caller_cancels_before_response(), carries_the_callers_bearer_on_an_oauth_dispatch(), chat(), joins_url_when_base_ends_in_slashes(), Mock, payloads(), provider(), spawn_upstream() (+4 more)

### Community 196 - "lkgp.rs"
Cohesion: 0.18
Nodes (10): route_request(), clears_pin_on_demand(), counts_only_live_pins(), DEFAULT_LKGP_TTL, expires_pin_after_ttl(), LkgpPins, Pin, returns_none_when_session_unseen() (+2 more)

### Community 197 - "5. The serving options (recon's ranking, intact)"
Cohesion: 0.29
Nodes (7): 5.1 The tension, stated honestly, 5. The serving options (recon's ranking, intact), Option 1 — Publish nothing; SSH-forward the dashboard, Option 2 — Separate hostname + Cloudflare Access, no path mount, Option 3 — Path mount on the aroute hostname (`/dash`), same origin, Option 4 — Build a reverse-proxy mount into `ar-server` (`/ui/dashboard` or `/dash`), Option 5 — Do nothing to the dashboard; finish `docs/16` §6-B

### Community 198 - "responses_upstream.rs"
Cohesion: 0.26
Nodes (12): call_json(), count(), finish_reason(), lift(), response_should_lift_text_and_a_call_into_a_chat_completion(), response_should_map_an_output_cap_to_length(), response_should_refuse_an_error_object(), responses_response_to_openai() (+4 more)

### Community 200 - "OAuthToken"
Cohesion: 0.08
Nodes (13): Secret, Connection, Counting, DevicePending, grok_post_should_send_the_cli_identity_and_the_repaired_body(), OAuthToken, recording_sink(), RecordingSink (+5 more)

### Community 201 - "codex"
Cohesion: 0.14
Nodes (17): backup_once(), catalog_path(), codex(), codex_home(), CodexArgs, daemon_is_running(), dirs_home(), keeps_the_backup_when_one_is_already_there() (+9 more)

### Community 202 - "DeficitMap"
Cohesion: 0.18
Nodes (7): by_fair_share(), DeficitMap, quota_share_fair_converges_on_the_weight_ratio(), quota_share_fair_evicts_the_oldest_scope_past_the_cap(), quota_share_fair_forgets_credit_when_the_target_set_changes(), quota_share_fair_is_deterministic_on_a_tie(), quota_share_fair_keeps_credit_scoped_to_its_model()

### Community 203 - "tests/admit.rs"
Cohesion: 0.23
Nodes (14): a_full_queue_sheds_and_keeps_the_oldest_entry(), a_waiter_is_served_when_a_permit_is_released(), a_waiter_that_outlasts_its_budget_is_shed(), admission_is_audited_by_lane_and_outcome(), clamped(), heavy_load_does_not_delay_interactive_waits(), protects_interactive_when_heavy_floods(), rpm_leases_are_per_connection() (+6 more)

### Community 204 - "vector.rs"
Cohesion: 0.11
Nodes (15): Imported, to_provider_meta_json(), combos(), Strng, parse_defs(), ProviderDef, ProviderMeta, cosine() (+7 more)

### Community 205 - "31 — Remaining gaps: the execution outline (2026-10-20)"
Cohesion: 0.12
Nodes (17): 31 — Remaining gaps: the execution outline (2026-10-20), 6.1 — Provider-dependent: no credential, no work, 6.2 — Wire work that needs a decision first, 6.3 — Operator rulings that are already answered in practice, 6.4 — Operations and policy, 6.5 — Not a gap, Phase 0 — Close the exposure (operator, minutes, do this first), Phase 1 — Ship what is already written (agent, then operator) (+9 more)

### Community 206 - "5. The plan"
Cohesion: 0.12
Nodes (16): 1. What is broken, 2. Codex's namespace semantics (verified against the source), 3. What Codex sends today (captured, not inferred), 4. `web_search` is a separate problem, and it is client-side, 5.1 Canonical shape, 5.2 Ingress — namespace expansion, 5.3 Flattening for the upstream, 5.4 Egress — namespace restore (+8 more)

### Community 207 - "media_upstream.rs"
Cohesion: 0.27
Nodes (12): dispatch(), embeds_when_valid(), forwards_ocr_when_document_route_requested(), forwards_translations_when_audio_targeted_english(), paths(), rejects_embeddings_when_model_outside_registry(), Reply, routes_vision_when_image_part() (+4 more)

### Community 208 - "limits.rs"
Cohesion: 0.43
Nodes (7): arms(), read_rpm(), render(), render_should_quote_a_target_that_looks_like_something_else(), render_should_quote_the_model_scope_when_a_row_is_scoped(), render_should_round_trip_a_scoped_row_through_the_config_parser(), render_should_round_trip_the_per_target_ceilings()

### Community 209 - "anthropic_upstream.rs"
Cohesion: 0.29
Nodes (9): anthropic_response_to_openai(), AnthropicStream, count(), finish_reason(), lift(), response_should_lift_text_and_tool_use_into_a_chat_completion(), response_should_refuse_an_error_object(), stream_should_index_tool_calls_per_call_not_per_block() (+1 more)

### Community 210 - "Bug report and upgrade plan: OpenAI request transmutation and 400 failover"
Cohesion: 0.12
Nodes (15): Bug report, Bug report and upgrade plan: OpenAI request transmutation and 400 failover, Confirmed source path, Evidence limits, Execution result, Final gates — 2026-10-29, Impact and evidence, One-line cause (+7 more)

### Community 211 - "ar-server"
Cohesion: 0.34
Nodes (16): ar-cache, ar-cli, ar-compress, ar-config, ar-core, ar-exec, ar-guard, ar-keys (+8 more)

### Community 212 - "Value"
Cohesion: 0.32
Nodes (6): arm_of(), arm_of_reads_null_as_clear_and_an_absent_field_as_keep(), budget_json(), limit_from(), limit_json(), provider_json()

### Community 213 - "lite.rs"
Cohesion: 0.25
Nodes (13): borrows_when_text_already_clean(), comment_cut(), is_fence_line(), keeps_code_when_lite(), keeps_heading_when_hash_is_markdown(), keeps_prose_after_a_hash_word(), lite(), lite_with_stats() (+5 more)

### Community 214 - "OpenAiOptionalParameter"
Cohesion: 0.08
Nodes (23): OpenAiChatCapabilities, OpenAiChatShape, ChatCompletions, OpenAiCompatibleObject, OpenAiMessageRole, Assistant, Developer, System (+15 more)

### Community 215 - "guard.rs"
Cohesion: 0.28
Nodes (14): inspect(), redact_bidi(), allows_benign_that_looks_like_the_neighbors(), allows_the_traffic_that_used_to_interrupt_streams(), denies_a_chat_template_delimiter_under_its_own_name(), denies_when_injection(), p95_under_5ms(), passes_clean_when_benign() (+6 more)

### Community 216 - "4. Resolving B1: how a 1.6 GiB artifact becomes a release asset"
Cohesion: 0.33
Nodes (6): 4.1 The artifact, 4.2 The release workflow, 4.3 The installer's verification step, 4.4 Native-module portability — the real risk in the tarball, 4.5 What B1 does NOT buy, 4. Resolving B1: how a 1.6 GiB artifact becomes a release asset

### Community 217 - ".snapshot"
Cohesion: 0.25
Nodes (6): ProviderResilience, retired_provider_makes_the_breaker_unusable(), ScopeCooling, snapshot_should_report_a_closed_breaker_for_a_healthy_provider(), snapshot_should_report_a_retired_provider_as_an_open_breaker(), split_scope_key()

### Community 218 - ".record_response"
Cohesion: 0.29
Nodes (13): a_row_with_no_combo_is_not_counted_as_one(), answers_with_the_same_cost_it_stored(), attributes_a_row_to_the_combo_the_client_asked_for(), normalizes_the_prompt_count_when_the_provider_splits_its_cache_counters(), priced_table(), records_a_flat_rate_response_as_priced_zero(), records_a_zero_row_when_the_provider_reported_no_usage(), records_an_unpriced_model_as_unpriced_rather_than_free() (+5 more)

### Community 219 - "Execution record 3 — AR-8, the relay heal, 2026-11-29"
Cohesion: 0.13
Nodes (14): 10. Left open, unchanged, 11. What success looks like, restated, 1. The defect, confirmed live, 2. What landed, 3. The client-visibility defect the first probe found, 4. Classification stays conservative, 5. Verification, 6. Deployment (+6 more)

### Community 220 - "Artificial Route"
Cohesion: 0.13
Nodes (15): Artificial Route, Benchmarks, parity and open gaps, Configuration, Contributing, Control page (/ui), Dashboard, Documentation, Features (+7 more)

### Community 221 - "custom_providers"
Cohesion: 0.13
Nodes (14): combos, id, strategy, targets, custom_providers, base_url, id, key_ref (+6 more)

### Community 222 - "serve_stub_upstreams.py"
Cohesion: 0.21
Nodes (3): _frame(), main(), Stub

### Community 223 - "combos"
Cohesion: 0.14
Nodes (13): combos, id, strategy, targets, keys, anthropic, openai, providers (+5 more)

### Community 224 - "23 — /ui round two: the gaps A–E left open"
Cohesion: 0.16
Nodes (15): panePlayground(), pgRender(), pgTurn(), wirePlayground(), 0.1 Traps learned during A–E (do not rediscover), 0.2 File map, 0. How to verify (unchanged from docs/19), 23 — /ui round two: the gaps A–E left open (+7 more)

### Community 225 - "server"
Cohesion: 0.14
Nodes (13): combos, id, strategy, targets, keys, anthropic, openai, providers (+5 more)

### Community 226 - ".from_env"
Cohesion: 0.10
Nodes (15): arms_model_discovery_only_on_an_explicit_yes(), AuthMode, DegradeInvalidToAnon, Open, Required, decode_master(), env(), env_path_defaults_to_loopback_only() (+7 more)

### Community 227 - "gemini_upstream.rs"
Cohesion: 0.32
Nodes (8): count(), finish_reason(), GeminiStream, lift(), stream_should_drop_a_thought_part(), stream_should_lift_a_function_call_and_finish_as_tool_calls(), stream_should_lift_text_and_close_with_finish_and_usage(), stream_should_map_a_token_cap_to_length()

### Community 228 - "Source"
Cohesion: 0.10
Nodes (18): describe(), main(), single(), STACKED, BALANCED, CAVEMAN_ONLY, LITE_ONLY, Plan (+10 more)

### Community 229 - "Remaining blockers: plan"
Cohesion: 0.14
Nodes (14): B1 — a guardrail model answers ~17% of small-stack requests, B2 — kimi-k3 returns empty content about half the time, B3 — `stealth/space-bunny-alpha` is labelled "retires Oct 5", B4 — gemini's response is not translated to the OpenAI envelope, Can the choice be pinned? No, Fix options, Isolation (run 2026-10-05), Memory-wire defect sweep (2026-10-13) (+6 more)

### Community 230 - "32 — Per-model token budgets: a ceiling that names the model it stopped"
Cohesion: 0.14
Nodes (14): 1. What the operator saw, 2. The root cause (measured, 2026-10-20), 32 — Per-model token budgets: a ceiling that names the model it stopped, 3.1 A per-target counter the ledger already has, 3.2 The config: a per-target budget inside one row, 3.3 The refusal is per-target, and the chain fails over, 3.4 The refusal has to be *recoverable*, 3.5 What is deliberately NOT in this change (+6 more)

### Community 231 - "Unified router-ops CLI: folding seven vendored scripts into `aroute`"
Cohesion: 0.14
Nodes (14): 0. The problem, in one paragraph, 1. What the scripts own today, 2. The seven gaps, each with the evidence for it, 3.1 The command surface, 3.2 Closing each gap, 3.3 The card shape, 3.4 The guard, in-repo, 3. The shape of the answer (+6 more)

### Community 232 - "panel-check.mjs"
Cohesion: 0.14
Nodes (7): sent, failed, results, errors, failed, results, settingsPosts

### Community 233 - "Verification (2026-10-18, fourth pass)"
Cohesion: 0.25
Nodes (7): 25 — Red-team register (2026-10-18), CI status, Coverage gaps, Not done, Still open, and why, Verification (2026-10-18, fourth pass), What was checked and is fine

### Community 234 - "cands"
Cohesion: 0.11
Nodes (24): cands(), cycles_when_round_robin(), does_not_reorder_a_single_candidate(), draws_a_candidate_when_random(), draws_a_provider_once_when_strict_random(), errors_when_every_candidate_is_cooling(), errors_when_no_candidates(), falls_back_to_priority_when_context_relay_has_no_session() (+16 more)

### Community 235 - "Kind"
Cohesion: 0.18
Nodes (8): Kind, ApiKey, AwsKey, Bearer, Card, Email, Ssn, Redaction

### Community 236 - "9. Test and verification plan"
Cohesion: 0.40
Nodes (5): 9.1 Per-control verification (offline / on the box, before any ingress rule), 9.2 Per-artifact verification (the §4 delivery path), 9.3 Live check list — the order to run them in, 9.4 Regression guards to add when this plan is implemented, 9. Test and verification plan

### Community 237 - "p"
Cohesion: 0.30
Nodes (14): an_exhausted_window_never_outranks_a_spendable_one(), by_expiry_first(), expiry_first_ignores_a_candidate_with_no_quota_record(), expiry_first_prefers_more_usable_quota_at_the_same_deadline(), expiry_first_ranks_on_leftover_when_no_window_reports_a_reset(), expiry_first_score_at(), expiry_first_scores_in_hours_so_the_floor_means_hours(), expiry_first_spends_a_just_rolled_window_first() (+6 more)

### Community 238 - "patch-artificial.sh script"
Cohesion: 0.23
Nodes (10): anchored_patch_file(), die(), log(), patch_file(), patch-artificial.sh script, die(), log(), rebrand-dist.sh script (+2 more)

### Community 239 - "41 — Publish the dashboard on the hostname, behind OmniRoute's own auth"
Cohesion: 0.24
Nodes (10): ensurePeerStampToken(), http, isLoopbackIp(), isPrivateLanIp(), isTrustedProxyPeer(), normalizeIp(), { randomUUID }, resolveClientIp() (+2 more)

### Community 240 - "Audit notes — `classify_refresh` vs the reference taxonomy"
Cohesion: 0.15
Nodes (12): Accepted divergences, Audit notes — `classify_refresh` vs the reference taxonomy, Class A — we-terminal / they-transient, Class B — they-terminal / we-transient, Class C — detection gaps (same condition, no match), Class D — agreements (recorded so the next reader knows they were checked), End state, Fix record (+4 more)

### Community 241 - "glob.rs"
Cohesion: 0.30
Nodes (11): eq_ignore_case(), glob_match(), has_wildcard(), should_backtrack_when_a_star_must_give_back_a_character(), should_ignore_case_when_both_sides_differ(), should_match_an_empty_text_when_the_pattern_is_all_stars(), should_match_any_run_when_the_pattern_is_a_star(), should_match_exactly_one_character_when_the_pattern_is_a_question_mark() (+3 more)

### Community 242 - "28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place"
Cohesion: 0.25
Nodes (8): 28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place, A. Security and access control (the ones that cost money), B. Decisions the operator owns (blocking code), C. Release, soak and operations, E. Probes that need a live provider (not code), F2. The context window and the harness surfaces (2026-10-20), G. Not gaps — recorded so they are not re-litigated, H. How to work this list

### Community 243 - "AdmitError"
Cohesion: 0.17
Nodes (8): AdmitError, Busy, QueueFull, QueueTimeout, RateLimited, Shutdown, ZeroRpm, the_shipped_defaults_do_not_pay_the_heavy_clamp()

### Community 244 - ".record_provider_failure"
Cohesion: 0.30
Nodes (11): a_failed_probe_reopens_with_a_longer_window(), a_probe_spent_without_a_verdict_rearms_after_the_window(), an_open_breaker_reports_the_window_it_will_admit_a_probe_in(), breaker_opens_at_the_class_threshold(), breaker_state_does_not_spend_the_probe(), credit_first_byte_should_close_half_open_when_the_probe_streams(), credit_first_byte_should_leave_open_breaker_when_provider_is_down(), half_open_admits_one_probe_and_a_success_closes() (+3 more)

### Community 245 - "Config"
Cohesion: 0.07
Nodes (18): catalog(), catalog_excludes_combo_when_it_declares_no_window(), decision_providers(), windows_missing(), Compression, Config, device_code_placeholder_ok(), http_url_ok() (+10 more)

### Community 246 - "hasProxyHopHeader"
Cohesion: 0.25
Nodes (8): hasProxyHopHeader(), 3. The three hard blockers, B1 — No sanctioned delivery path (the artifact problem), B2 — The dashboard's own auth ships OPEN at the gateway tier, B3 — A second gateway, no routing path, and a fail-open locality check, O1 — **Does cloudflared forward an `x-forwarded-*` header to the dashboard?** (FIRST — this decides whether publishing is safe at all), §0 — The decision, and the three facts that make it cheap, The compiled dashboard's deployability (ledger F9, F10)

### Community 248 - "11 — Web UI port plan (OmniRoute dashboard → `artificial-route`)"
Cohesion: 0.17
Nodes (11): 11 — Web UI port plan (OmniRoute dashboard → `artificial-route`), 1. Where the web UI lives, 2.1 Split against `ar-server`, 2.2 Response-shape mismatch on the one endpoint that matters, 2.3 Auth the UI requires, 2.4 Other runtime requirements, 2. API surface the UI consumes, 3. How OmniRoute serves the built UI (+3 more)

### Community 249 - "16 — Dashboard config unity: the split, the fix plan, the skin plan"
Cohesion: 0.17
Nodes (12): 16 — Dashboard config unity: the split, the fix plan, the skin plan, 1. Why the config split exists, 2. What actually drifts, 3. Fix plan, 4. Rebrand closeout — "omni" wording sweep (implemented), 5. Skin plan — making the UI look like Artificial Route, 6. Full integration — scoping (2026-10-17), 7. Deferred / not planned (+4 more)

### Community 250 - "24 — Remaining gaps: execution record (2026-10-18)"
Cohesion: 0.17
Nodes (12): 24 — Remaining gaps: execution record (2026-10-18), A. Ship what already exists, B. Test and tooling, C. Request log and scoping, D. Stream and failover decisions (docs/22), E. Roadmap and parity, Execution summary, F. In-code seams (`TODO(#…)`) (+4 more)

### Community 251 - "30 — /ui production-grade: the design brief, the direction, and what shipped"
Cohesion: 0.18
Nodes (11): 1. The brief (website-design phase 1), 2.2 The panel did not tell the truth about its own state (`UI-02`, `UI-03`), 2.3 The operator could not see what the rail implied (`UI-04`, `UI-05`), 2. What the audit found, and what this pass did about it, 30 — /ui production-grade: the design brief, the direction, and what shipped, 3. The direction (website-design phase 4), 4. The craft score (website-design phase 10), 5.1 The standing warns (+3 more)

### Community 252 - "2. The findings, severity-ranked"
Cohesion: 0.17
Nodes (12): 2. The findings, severity-ranked, B-1 — `splice_section` / `remove_section` silently DELETE any top-level YAML section whose name contains a hyphen — **BLOCKING**, B-2 — No usage / cost-report verb exists, yet the code and the MCP both name one — **BLOCKING**, B-3 — `aroute limits set` writes the file and the running proxy never sees it, and the command says nothing — **BLOCKING**, B-4 — `aroute auth login` cannot resume across a process boundary — **BLOCKING**, B-5 — The `keys` subtree cannot INSPECT any minted token, and `arm-gate` with no `--key` silently OVERWRITES the master — **BLOCKING**, C-1 — `limits` and `auth status` are well-behaved — **COSMETIC**, D-1 — `aroute models` is UNBOUNDED — **DEGRADING** (+4 more)

### Community 253 - "virtual_combo"
Cohesion: 0.23
Nodes (19): explain(), AutoCombo, gives_fast_the_ship_fast_pack(), gives_offline_the_quota_first_pack(), virtual_combo(), bounds_every_factor_to_the_unit_interval(), carries_no_request_content(), emits_all_sixteen_factors_in_order() (+11 more)

### Community 254 - "04 — Subsystems (hardened specs)"
Cohesion: 0.18
Nodes (10): 04 — Subsystems (hardened specs), admission (`ar-admission`), cache (`ar-cache`), compress (`ar-compress`), guard (`ar-guard`), keys (`ar-keys`), mcp (`ar-mcp`, optional `--features mcp`, default off), oauth (`ar-exec`, `ar-config`, `ar-keys`) (+2 more)

### Community 255 - "19 — /ui upgrade plan: close the gap to the omniroute frontend"
Cohesion: 0.18
Nodes (11): 19 — /ui upgrade plan: close the gap to the omniroute frontend, 1. Where /ui stands (shipped 2026-10-17), 2. Feature gap vs the omniroute frontend, 3. Backend availability (what exists vs must be built), 4. Design upgrade (website-design pipeline, phased), 5. Roadmap (each phase ships behind the full verify loop), Phase A status (2026-10-17, shipped), Phase B status (2026-10-17, shipped) (+3 more)

### Community 256 - "Routing quality: the audit and the fixes"
Cohesion: 0.18
Nodes (11): 1.1 The signal census — the core finding, 1.2 The failure-scope findings, 1. The audit, 2.1 The two that changed the routing surface most, 2. The fixes, 3. What was deliberately not changed, 4. The remaining gap, stated honestly, 5. The live smoke (+3 more)

### Community 257 - "Verdict"
Cohesion: 0.09
Nodes (19): ACCOUNT_DEAD, GEMINI_RPM, GLOBAL_MALFORMED_JSON, MALFORMED, MODEL_GONE, OVERFLOW, PAYMENT_402, PLAIN_429 (+11 more)

### Community 258 - "DaemonOutcome"
Cohesion: 0.22
Nodes (8): DaemonOutcome, Declined, Failed, NotRunning, Restarted, decision_providers(), lanes(), leaves_a_lane_without_a_window_out_of_the_catalog()

### Community 259 - "ui_guard"
Cohesion: 0.15
Nodes (6): loopback_authority(), origin_is_absent_or_loopback(), ui_guard(), unauthorized(), F. The panel (`/ui`) — the full set, 2.1 The write path had no credential of its own (`UI-00`, `UI-01`)

### Community 260 - "ar-server/src/metrics.rs"
Cohesion: 0.16
Nodes (14): accumulates_across_requests(), buckets_throttled_separately_from_total(), counts_failovers(), counts_served_requests(), Metrics, Outcome, Client, Ok (+6 more)

### Community 261 - "21 — Remaining implementation gaps (register, 2026-10-17)"
Cohesion: 0.20
Nodes (10): 21 — Remaining implementation gaps (register, 2026-10-17), Not gaps (re-litigation bait, recorded so they stay closed), T1 — the 12-hour soak claim (P6's last open row), T2 — stream-envelope unwrap + mid-stream error peek (MW2's P2 tail), T3 — empty/degenerate 200 detection in the attempt loop (B2), T4 — catalog hygiene: B3's retirement wall, T5 — Gemini response translation (B4), T6 — B1's guardrail-model answer rate (+2 more)

### Community 262 - "36 — The CLI as an agentic surface: the inventory, the failures, and the plan"
Cohesion: 0.20
Nodes (10): 0. The goal, restated as a testable contract, 1.1 The command spine, 1.2 The column that matters: which config section each command can reach, 1.3 The three gaps, stated precisely, 1. The inventory: every command, and what it can reach, 36 — The CLI as an agentic surface: the inventory, the failures, and the plan, 3. Where the code has drifted from `docs/06-axi-mcp.md`, 7. Open items carried from the recon (+2 more)

### Community 263 - "6. The test plan"
Cohesion: 0.20
Nodes (10): 6. The test plan, Step 1, Step 2, Step 3, Step 4, Step 5, Step 6, Step 7 — SHIPPED (2026-10-24, commit `ed9635d`) (+2 more)

### Community 264 - "39 — What the organism's instructions actually say, and the laws that would have stopped the limits guard"
Cohesion: 0.20
Nodes (10): 1. The laws exist, and they were not triggered, 2. The instruction that pointed the gun: `AD-069` / `HI-AD-071`, 39 — What the organism's instructions actually say, and the laws that would have stopped the limits guard, 3. The precedent that proves this class is known and recurring, 4. The unregistered external workspace — where the boundary laws stop, 4a. `arch route` cannot refuse, because it exits 0, 5. No fault-injection law exists — and the commit cited one it invented, 6. The monitor that made it hard to notice (third instance of one class) (+2 more)

### Community 265 - "42 — Mid-body idle cuts on reasoning models (2026-10-22)"
Cohesion: 0.20
Nodes (9): 42 — Mid-body idle cuts on reasoning models (2026-10-22), Evidence (journal, 7-day window), Not done, and why, Root cause, The deadline interplay (the operator's arithmetic), The fix, Verification, VPS deployment (2026-10-22) (+1 more)

### Community 266 - "Plan: aroute on racknerd behind a public endpoint"
Cohesion: 0.20
Nodes (9): Combo rename + repair (2026-10-19, remote-only migration), Constraints, Critical-infra hardening (2026-10-19), Facts gathered (read-only), Harness targets (to change in step 11), Known caveats, Plan: aroute on racknerd behind a public endpoint, Rollback (+1 more)

### Community 267 - "VERDICT — Hydrogen's review of the fallback/rotation architecture"
Cohesion: 0.18
Nodes (10): 1. A multi-credential provider never cools a throttled model — VERIFIED, 2. Escalation is dead through the pre-dispatch seam — VERIFIED, 3. `is_cooling_for` / `is_usable` are never wired into the candidate filter — VERIFIED, Hydrogen's ranked fixes, and what they need from you, The figures, corrected, VERDICT — Hydrogen's review of the fallback/rotation architecture, What Hydrogen got right and I verified, What Hydrogen got right that I confirmed but did not re-measure (+2 more)

### Community 268 - "Components"
Cohesion: 0.12
Nodes (9): a_model_with_a_wider_deadline_reaches_dispatch(), an_explicit_master_key_wins_over_the_configs(), build_cache(), build_gate(), Components, native_poll_list(), Server, server() (+1 more)

### Community 269 - "ar-exec/src/gitlab.rs"
Cohesion: 0.29
Nodes (3): relay(), relay_should_fail_rather_than_stream_an_empty_answer(), relay_should_stream_the_whole_reply_as_chunks_then_done()

### Community 270 - "free_budgets"
Cohesion: 0.21
Nodes (18): carries_a_flat_rate_alias_through_the_entry_alias_field(), carries_a_regional_identity_gate_onto_the_row(), carries_the_free_table_alongside_a_scanned_registry(), carries_the_to_avoid_flag_onto_the_row(), counts_a_shared_pool_once_across_the_parsed_rows(), drops_a_discontinued_row_from_every_figure(), excludes_a_to_avoid_row_from_usable_headroom(), flat_rate_tree() (+10 more)

### Community 271 - "arm_the_gate"
Cohesion: 0.21
Nodes (6): a_broken_gate_should_stay_broken_across_requests(), a_store_whose_row_still_reads_should_never_resolve_to_unarmed(), an_unchanged_gate_row_should_not_re_derive_the_master(), arm_the_gate(), arming_the_gate_while_the_proxy_runs_should_arm_the_panel(), live_gate_fixture()

### Community 272 - "ContentKind"
Cohesion: 0.25
Nodes (6): ContentKind, Code, Logs, MultiTurn, Prose, ToolOutputJson

### Community 273 - "Pair"
Cohesion: 0.10
Nodes (18): Pair, .ALL, AnthropicToCanonical, CanonicalToBedrock, CanonicalToClaude, CanonicalToClaudeResponse, CanonicalToClova, CanonicalToCursor (+10 more)

### Community 274 - "classify_fault"
Cohesion: 0.14
Nodes (16): a_402_is_always_a_spent_allowance(), a_quota_429_is_not_a_transient_429(), an_organization_restricted_400_is_a_terminal_account_refusal(), anything_else_is_a_transient_failure(), charge_failure(), classify_fault(), classify_terminal(), Fault (+8 more)

### Community 275 - "arc"
Cohesion: 0.21
Nodes (6): a_disconnected_client_should_cancel_its_upstream_wait(), a_disconnected_stream_should_cancel_its_upstream_wait(), Guard, hang_up_before_headers(), Probe, SlowExec

### Community 276 - "4. The plan of record"
Cohesion: 0.22
Nodes (9): 4. The plan of record, Step 1 — Fix the hyphen-section data loss (B-1) — **ship first**, Step 2 — Add a `cost-report` verb over the ledger (B-2), Step 3 — The "not live until restart" contract on every write command, and the false help text (B-3), Step 4 — A resumable OAuth login in the CLI (B-4), Step 5 — A `keys` inspect surface, and an `arm-gate` that cannot silently overwrite (B-5), Step 6 — A machine-readable output mode, a command catalog, and the release-feature decision (D-4, DR-2, DR-3, DR-9), Step 7 — Filters and pagination for the unbounded list commands (D-1, D-2, D-5, DR-5) (+1 more)

### Community 277 - "37 — Dashboard deployability: can the compiled dashboard live on the `aroute` hostname?"
Cohesion: 0.22
Nodes (9): 10. Summary of the recommendation, 1. The question, and the answer in one line, 2.1 What the panel lacks, 2.2 What the dashboard lacks, 2.3 The honest summary, 2. The two UIs, honestly, 37 — Dashboard deployability: can the compiled dashboard live on the `aroute` hostname?, 6. The security control set — what must be TRUE before the dashboard is reachable from the aroute hostname (+1 more)

### Community 278 - "Skill redundancy audit — 2026-10-19"
Cohesion: 0.22
Nodes (8): Headline, Implementation gaps found and closed, Skill redundancy audit — 2026-10-19, Stale content the audit found and fixed, The bigger gap: the library's shape, Verification, What is still fragmented (not consolidated, deliberately), What was consolidated (10 skills removed, no fact lost)

### Community 279 - "MEASURED — the throttle storm, with the basis and its limits"
Cohesion: 0.22
Nodes (8): 1. Upstream 429s by target — RECORDED, NOT RE-VERIFIED, 2. Attempt distribution — RECORDED, NOT RE-VERIFIED, 3. Cooldown distribution on 429 — RECORDED, NOT RE-VERIFIED, 4. Credential lockout refusals — RECORDED, NOT RE-VERIFIED, 5. The upstream is healthy — RECORDED, NOT RE-VERIFIED, 6. Re-measured live today — THIS CONTRADICTS THE STORM READING, MEASURED — basis of every figure quoted in the reviewer prompt, MEASURED — the throttle storm, with the basis and its limits

### Community 280 - "FILE: docs/21-remaining-gaps.md (lines 12,143)"
Cohesion: 0.22
Nodes (9): FILE: docs/21-remaining-gaps.md (lines 12,143), T1 — the 12-hour soak claim (P6's last open row), T2 — stream-envelope unwrap + mid-stream error peek (MW2's P2 tail), T3 — empty/degenerate 200 detection in the attempt loop (B2), T4 — catalog hygiene: B3's retirement wall, T5 — Gemini response translation (B4), T6 — B1's guardrail-model answer rate, T7 — modelRoles routing after the free-stack trim (operator config, not code) (+1 more)

### Community 281 - "RAW-PAGE.md"
Cohesion: 0.22
Nodes (8): 1. Scope, Audit of Aroute Routing Defects, Pack-Only Questions (1–3), Preliminary Audit of Pack Claims & Internal Contradictions, RAW PAGE — the scrape as it stood at archive time, SECTION 1: the DOM extraction (complete — not capped), SECTION 2: the markdown read (may be truncated by the read tool), SECTION MEASURED §6 ([LIVE], MEASURED-2026-11-29.md, 40 s sample on host racknerd, pid 2749547, population: axe-smoke-warmer sweep + operator probes) miscomputes its per-minute rates by a factor of 9.

### Community 282 - "renderKeys"
Cohesion: 0.15
Nodes (14): paneKeys(), renderKeys(), showMinted(), wireMint(), D. Code gaps in the proxy (not the panel), 3.1 What stays, and why, 3.2 What goes, 3. What stays and what goes (+6 more)

### Community 283 - "RouteError"
Cohesion: 0.15
Nodes (11): a_cap_above_the_chain_length_is_clamped(), a_failed_target_clears_the_pin_that_names_it(), a_failure_of_another_target_keeps_the_pin(), a_raised_cap_reaches_a_target_the_global_one_cannot(), an_absent_cap_still_spends_three(), attempt_loop_capped(), attempt_loop_with_pins(), RouteError (+3 more)

### Community 284 - "redact.rs"
Cohesion: 0.39
Nodes (5): build(), KINDS, PATTERNS, stage1(), STAGE1

### Community 285 - "bearer_guard"
Cohesion: 0.18
Nodes (6): Tokens, bearer_guard(), bearer_token(), BearerGate, reason(), unauthorized()

### Community 286 - "Artificial Route — Overview"
Cohesion: 0.25
Nodes (7): Artificial Route — Overview, Entry points (read in this order), Non-goals (explicit), RAM budget, Routing parity law, Source map, Vision

### Community 287 - "15 — Policy & security layer upgrade plan"
Cohesion: 0.12
Nodes (14): 01 — Copy directly from agentgateway, COPY + CARVE (keep file, delete modules inside), COPY WHOLE (no logic change, only rename), DELETE ENTIRELY (RAM + dep win), DELETE ENTIRELY (RAM + dep win), FEATURE-GATE (default off, P1 on-demand), 15 — Policy & security layer upgrade plan, Decision record — what "worthy" means here (+6 more)

### Community 288 - "The VPS config change, and why each number is that number"
Cohesion: 0.25
Nodes (8): A note on the panel, The configuration, The incident, closed, The verification, in order, The VPS config change, and why each number is that number, What happened (the record), What this does to the current incident, Why each number

### Community 289 - "5. The open operator decisions"
Cohesion: 0.25
Nodes (8): 5. The open operator decisions, DEC-1 — Should the CLI reach EVERYTHING the panel can?, DEC-2 — Should the `mcp` feature ship in the release binary?, DEC-3 — What should the spend verb be called?, DEC-4 — Should `arm-gate` refuse to overwrite an existing master without an explicit `--force`?, DEC-5 — Should `aroute import` refuse to overwrite a `config.yaml` that carries sections it cannot emit?, DEC-6 — Should the `models` default change to the routable set?, DEC-7 — Should `ar-keys` keep a table of issued tokens?

### Community 290 - "Execution record 4 — the 402 chain_throttled diagnosis, 2026-11-29"
Cohesion: 0.25
Nodes (7): 1. The question, 2. What the measurement actually shows, 3. Why the local probe said 60 s and RackNerd said 20.7 h, 4. The real dead combos (unchanged, for the operator), 5. What reduces the EL burn without a lane edit, 6. Verification, Execution record 4 — the 402 chain_throttled diagnosis, 2026-11-29

### Community 291 - "State"
Cohesion: 0.25
Nodes (8): Earlier state — 2026-10-19 (the `/ui` panel audit), LIVE RIGHT NOW (2026-10-19, 20:2x): the public `/ui` mints working tokens, State, State — 2026-10-21, State — 2026-10-24, State — 2026-10-29 (pre-release source checkpoint), State — 2026-10-29 (release and deployment), Where the knowledge for the upgrade lives

### Community 292 - "RG-001: the /ui panel is published without a credential of its own"
Cohesion: 0.25
Nodes (7): Detection, Law, Orthogonality, Revisions, RG-001: the /ui panel is published without a credential of its own, Root cause, Symptom

### Community 293 - "LIVE CONFIG EXTRACT — racknerd production, 2026-11-29"
Cohesion: 0.25
Nodes (7): 1. Key counts (the credential posture) — counted from the providers block, 3. Fragmentation: how many combos route to each target, 4. Dead-combo register, verbatim from the live config's own comments (2026-11-29), 5. The credential-shared-pool note, verbatim, large-stack, LIVE CONFIG EXTRACT — racknerd production, 2026-11-29, small-stack

### Community 294 - "TODO — the register"
Cohesion: 0.25
Nodes (7): Code gaps in the proxy (ledger §D — not the panel), Decisions the operator owns (ledger §B — the asks are Q7, Q8, Q9), Release, soak and operations (ledger §C), Security and access control (ledger §A), Spend-cap write surfaces (ledger D11, D12), The CLI as an agent surface (ledger D13), TODO — the register

### Community 296 - "ar-cache"
Cohesion: 0.29
Nodes (6): ar-cache, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 297 - "ar-cli"
Cohesion: 0.29
Nodes (6): ar-cli, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 298 - "p5.rs"
Cohesion: 0.32
Nodes (11): caps_cardinality_when_many_models(), drops_rather_than_blocks_when_channel_is_full(), each_emit_is_one_terminated_line(), emits_headers_when_request(), hides_raw_row_after_ttl(), line(), prunes_when_file_is_past_retention(), redacts_when_audit() (+3 more)

### Community 299 - "ar-compress"
Cohesion: 0.29
Nodes (6): ar-compress, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 300 - "ar-config"
Cohesion: 0.29
Nodes (6): ar-config, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 301 - "ar-core"
Cohesion: 0.29
Nodes (6): ar-core, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 302 - "ar-exec"
Cohesion: 0.29
Nodes (6): ar-exec, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 303 - "ar-guard"
Cohesion: 0.29
Nodes (6): ar-guard, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 304 - "ar-keys"
Cohesion: 0.29
Nodes (6): ar-keys, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 305 - "ar-limit"
Cohesion: 0.29
Nodes (6): ar-limit, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 306 - "ar-mcp"
Cohesion: 0.29
Nodes (6): ar-mcp, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 307 - "ar-obs"
Cohesion: 0.29
Nodes (6): ar-obs, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 308 - "ar-registry"
Cohesion: 0.29
Nodes (6): ar-registry, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 309 - "ar-route"
Cohesion: 0.29
Nodes (6): ar-route, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 310 - "ar-server"
Cohesion: 0.29
Nodes (6): ar-server, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 311 - ".post_chat"
Cohesion: 0.33
Nodes (3): Hangs, NullExec, Upstream

### Community 312 - "ar-tokens"
Cohesion: 0.29
Nodes (6): ar-tokens, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 313 - "ar-translate"
Cohesion: 0.29
Nodes (6): ar-translate, Configuration, Extension points, Limitations, Model experience, Purpose

### Community 314 - "22 — Stream and failover repair (2026-10-18)"
Cohesion: 0.29
Nodes (6): 22 — Stream and failover repair (2026-10-18), D4 corpus (2026-10-18, live), Decisions, Defects and their repairs, Not executed, and why, Verification (2026-10-18)

### Community 315 - "resolve_dist_with"
Cohesion: 0.29
Nodes (10): dist_dir(), p(), resolve_dist(), resolve_dist_falls_back_to_the_env_var_when_flag_missing(), resolve_dist_finds_the_installer_location_when_home_is_known(), resolve_dist_looks_beside_the_binary_when_only_exe_dir_known(), resolve_dist_names_a_cwd_relative_path_when_nothing_is_known(), resolve_dist_names_the_first_guess_when_none_exist() (+2 more)

### Community 316 - "super"
Cohesion: 0.31
Nodes (6): BIN, defers_to_clap_when_subcommand_present(), exits_zero_when_bare_version_flag(), fast_path(), os(), VERSION

### Community 317 - "LIVE CONFIG EXTRACT — racknerd production, 2026-11-29"
Cohesion: 0.29
Nodes (7): 1. Key counts (the credential posture) — counted from the providers block, 3. Fragmentation: how many combos route to each target, 4. Dead-combo register, verbatim from the live config's own comments (2026-11-29), 5. The credential-shared-pool note, verbatim, large-stack, LIVE CONFIG EXTRACT — racknerd production, 2026-11-29, small-stack

### Community 318 - "MEASURED — the throttle storm, with the basis and its limits"
Cohesion: 0.29
Nodes (7): 1. Upstream 429s by target — RECORDED, NOT RE-VERIFIED, 2. Attempt distribution — RECORDED, NOT RE-VERIFIED, 3. Cooldown distribution on 429 — RECORDED, NOT RE-VERIFIED, 4. Credential lockout refusals — RECORDED, NOT RE-VERIFIED, 5. The upstream is healthy — RECORDED, NOT RE-VERIFIED, 6. Re-measured live today — THIS CONTRADICTS THE STORM READING, MEASURED — the throttle storm, with the basis and its limits

### Community 319 - "AGENTS.md — Artificial Route territory rules"
Cohesion: 0.33
Nodes (5): 1. What this is, 2. Rust disciplines (rust-best-practices, enforced), 3. How to work here, 5. File map, AGENTS.md — Artificial Route territory rules

### Community 320 - "block_rt"
Cohesion: 0.40
Nodes (4): block_rt(), commits_a_stream_once_its_first_byte_crosses(), fails_over_when_a_2xx_stream_produces_no_bytes(), req_stream()

### Community 321 - "LockReason"
Cohesion: 0.40
Nodes (5): LockReason, QuotaExhausted, Terminal, Throttled, Unavailable

### Community 322 - "8. The two-panels decision — decisive position"
Cohesion: 0.40
Nodes (5): 8.1 What `docs/16` already decided, and what this plan does with it, 8.2 The reasoning, briefly, 8.3 The migration consequence, 8.4 What this plan recommends the operator do **now**, 8. The two-panels decision — decisive position

### Community 323 - "Lift"
Cohesion: 0.70
Nodes (4): Lift, Anthropic, Gemini, Responses

### Community 324 - "Provider-native model discovery (priority over models.dev)"
Cohesion: 0.40
Nodes (4): Acceptance — verified live on the VPS (2026-10-19), Evidence (probed live 2026-10-19), Out of scope, Provider-native model discovery (priority over models.dev)

### Community 325 - "Web UI port — the compiled-dashboard approach (implemented)"
Cohesion: 0.29
Nodes (6): Release shape, The `aroute dashboard` verb, The pipeline: `dashboard/rebrand-dist.sh`, Web UI port — the compiled-dashboard approach (implemented), What is rebranded vs. deliberately retained, Why not a source fork

### Community 326 - "20 — Per-model dispatch attribution (diagnosis gap)"
Cohesion: 0.33
Nodes (5): 20 — Per-model dispatch attribution (diagnosis gap), Fix (in scope), Out of scope, Problem, What landed

### Community 327 - "Benchmarks, parity and known gaps"
Cohesion: 0.33
Nodes (6): Artificial Route vs OmniRoute v16.3.1, Benchmarks, Benchmarks, parity and known gaps, Known gaps, Parity, Streaming under load

### Community 328 - "Audit: the spend-cap surfaces on the VPS, and why the `limits:` block was there"
Cohesion: 0.33
Nodes (6): 1. What was removed, and what was there before, 2. The audit — every cap surface, measured, 3. Why the block was there — the honest answer, 4. My part in it — the part I got wrong, 5. What the operator should decide next, Audit: the spend-cap surfaces on the VPS, and why the `limits:` block was there

### Community 329 - "9. The live-system red-team pass (2026-10-24)"
Cohesion: 0.33
Nodes (6): 9.1 What the tokens cost (measured against the live config), 9.2.1 Two unit comments that are wrong, and one unit defect whose owner is NOT the repo, 9.2 What the daemon costs (measured, two systemd user units), 9.3 The 15.4-second `/healthz` (the finding worth the whole pass), 9.4 The MCP question, settled by building it (this is what DEC-2 needs), 9. The live-system red-team pass (2026-10-24)

### Community 330 - "9.5 The second live-system pass (2026-10-24, 13:00-14:40) — the operational audit"
Cohesion: 0.33
Nodes (6): 9.5 The second live-system pass (2026-10-24, 13:00-14:40) — the operational audit, Journal findings (last 24h), Resources, measured at rest, Still open (by design, awaiting the operator), The three defects this pass found (all fixed in `9a8821a`), Token cost, re-measured with the G3 flags (fixture config)

### Community 331 - "HarnessCommand"
Cohesion: 0.50
Nodes (4): HarnessCommand, Apply, Check, List

### Community 332 - "ui dashboard upgrade"
Cohesion: 0.33
Nodes (6): Cost, Gates / success criteria, Mechanism, Outcome — 2026-10-20 (U0-U5 shipped), Resume here, ui dashboard upgrade

### Community 333 - "rss.rs"
Cohesion: 0.50
Nodes (4): main(), PER_ROUND, ROUNDS, vmrss_kb()

### Community 334 - "profile_body"
Cohesion: 0.40
Nodes (5): compact_limit(), compacts_below_the_window_so_the_answer_still_fits(), pins_the_effort_in_the_profile_so_the_base_config_cannot_leak_through(), profile_body(), writes_the_profile_with_the_lane_window_and_no_hosted_search()

### Community 335 - "ProbeResult"
Cohesion: 0.40
Nodes (4): ProbeResult, NoAnswer, NotApplicable, Ok

### Community 338 - "Resilience"
Cohesion: 0.12
Nodes (7): an_exact_lock_does_not_escalate(), Cooldown, marks_multi_credential_providers(), model_key(), ModelLock, Resilience, Scopes

### Community 339 - "OpenKind"
Cohesion: 0.40
Nodes (5): Open, OpenKind, Reasoning, Text, Tool

### Community 341 - "03 — Crates and deps"
Cohesion: 0.40
Nodes (4): 03 — Crates and deps, Disciplines (rust-best-practices), Module -> crate, Workspace

### Community 342 - "06 — AXI CLI gates + MCP catalog (normative)"
Cohesion: 0.40
Nodes (5): 06 — AXI CLI gates + MCP catalog (normative), CLI output (TOON on stdout, JSON inside), MCP catalog (P1, `--features mcp`, default off), Rust mapping, The four login tools (9–12)

### Community 343 - "07 — Parity closeout plan (waves A–O)"
Cohesion: 0.40
Nodes (4): 07 — Parity closeout plan (waves A–O), Audit corrections folded into the wave specs, Ground rules, Wave → commit map

### Community 346 - "codex_daemon_check.sh"
Cohesion: 0.70
Nodes (4): bad(), ok(), picker(), codex_daemon_check.sh script

### Community 347 - "plugin_runtime_check.sh"
Cohesion: 0.60
Nodes (3): bad(), ok(), plugin_runtime_check.sh script

### Community 348 - "Contributing"
Cohesion: 0.50
Nodes (3): Contributing, Gates (both must pass), Setup

### Community 349 - "pick_lane"
Cohesion: 0.50
Nodes (4): fails_when_the_config_has_no_lane_at_all(), falls_back_to_the_largest_window_when_the_named_lane_is_absent(), pick_lane(), uses_the_named_lane_when_the_config_has_it()

### Community 350 - "ExcludeVerb"
Cohesion: 0.50
Nodes (3): ExcludeVerb, Exclude, Include

### Community 351 - "ListVerb"
Cohesion: 0.50
Nodes (3): ListVerb, Add, Remove

### Community 353 - "Verb"
Cohesion: 0.50
Nodes (3): Verb, Block, Unblock

### Community 354 - "CompressionError"
Cohesion: 0.50
Nodes (4): CompressionError, NoDial, UnknownEngine, UnknownIntensity

### Community 355 - "REVIEWER-PROMPT.md"
Cohesion: 0.50
Nodes (3): THE MEASURED PROBLEM THIS PACK EXISTS TO EXPLAIN, WHAT TO DELIVER, YOUR QUESTIONS

### Community 356 - "codex_e2e_check.sh"
Cohesion: 0.83
Nodes (3): bad(), ok(), codex_e2e_check.sh script

### Community 357 - "codex_edit_check.sh"
Cohesion: 0.83
Nodes (3): bad(), ok(), codex_edit_check.sh script

### Community 358 - "codex_session_check.sh"
Cohesion: 0.83
Nodes (3): bad(), ok(), codex_session_check.sh script

### Community 359 - "codex_state_check.sh"
Cohesion: 0.83
Nodes (3): bad(), ok(), codex_state_check.sh script

### Community 360 - "gate-token.sh"
Cohesion: 1.00
Nodes (3): die(), push(), gate-token.sh script

### Community 361 - "plugin_fingerprint_check.sh"
Cohesion: 0.83
Nodes (3): bad(), ok(), plugin_fingerprint_check.sh script

### Community 362 - "soak.sh"
Cohesion: 0.83
Nodes (3): beat(), rss_kb(), soak.sh script

### Community 364 - "TargetEntry"
Cohesion: 0.67
Nodes (3): TargetEntry, Bare, Weighted

### Community 367 - "FILE: docs/29-routing-quality.md (lines 121,151)"
Cohesion: 0.67
Nodes (3): 3. What was deliberately not changed, 4. The remaining gap, stated honestly, FILE: docs/29-routing-quality.md (lines 121,151)

### Community 368 - "FILE: docs/22-stream-and-failover-repair.md (lines 14,189)"
Cohesion: 0.67
Nodes (3): Decisions, Defects and their repairs, FILE: docs/22-stream-and-failover-repair.md (lines 14,189)

## Knowledge Gaps
- **612 isolated node(s):** `Succeeded`, `Retry`, `Failover`, `Abort`, `Success` (+607 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 2922 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **25 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `refuse_if_broken()` connect `Json` to `TODO — the register`, `ui_guard`, `webui.rs`?**
  _High betweenness centrality (0.061) - this node is a cross-community bridge._
- **Are the 37 inferred relationships involving `fail()` (e.g. with `device_login()` and `exec_session()`) actually correct?**
  _`fail()` has 37 INFERRED edges - model-reasoned connections that need verification._
- **What connects `Succeeded`, `Retry`, `Failover` to the rest of the system?**
  _612 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `commands.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.018768438892724875 - nodes in this community are weakly interconnected._
- **Why does `F. The panel (`/ui`) — the full set` connect `ui_guard` to `28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place`, `41 — Publish the dashboard on the hostname, behind OmniRoute's own auth`, `Json`, `hasProxyHopHeader`?**
  _High betweenness centrality (0.052) - this node is a cross-community bridge._
- **Should `routes.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.024366680978960928 - nodes in this community are weakly interconnected._
- **Why does `28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place` connect `28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place` to `renderKeys`, `ui_guard`, `PAGE-INDEX.md`?**
  _High betweenness centrality (0.039) - this node is a cross-community bridge._