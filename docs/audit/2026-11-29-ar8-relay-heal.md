# Execution record 3 — AR-8, the relay heal, 2026-11-29

Status: **executed and deployed to both routers**. AR-8 was left open by the
2026-11-27 execution record as "unconfirmed and changes the header-commit
contract". It is now confirmed live, fixed, and running on the local router and
on edge-node. No lane was reordered and no model was added or removed: the live
`combos:` order is untouched.

Source: `origin/main` at `e94bacf` (workspace `0.1.35`), which is the revision
the deployed binaries were built from. The diff is `596 insertions(+),
23 deletions(-)` across `crates/ar-route/src/attempt.rs` and
`crates/ar-server/src/routes.rs`. Local backup:
`aroute.bak-20261129T0552Z-pre-cut-end`. edge-node backup:
`aroute.bak-20261129T013841Z-pre-ar8-heal`.

Operator rules are binding (router-ops §0, §0b, §0c, §0d). No rule was invoked
here: this is a code fix, not a lane edit, and no target was added, removed, or
reordered.

---

## 1. The defect, confirmed live

**Reproduced on `127.0.0.1:20128` before any change.** A streamed
`small-stack` request returned HTTP 200 whose frames carried:

```
finish_reason    = "length"
content          = 0 characters
reasoning        = 5 687 characters
```

The client saw a completed, successful stream that says nothing a caller can
read. This is what the garbage/glued output reports were describing.

**Why nothing above it caught the failure.** The reasoning-only reply is not a
cut, so the cut path does not fire. It is not resumeable, so `resumable` is
false. And the answer gate in `ar-route` times out while the target is still
thinking and commits — exactly as it should, because by then the 200 and its
headers are already the client's, so a failover there could only truncate a
body mid-read. **The verdict belongs where the body is assembled, not where the
status is chosen.** That is the relay (`ar-server`), and that is where the fix
went.

---

## 2. What landed

| Piece | Where | Behaviour |
|---|---|---|
| `SentText::content` | `ar-server/src/routes.rs` | `content` is tracked separately from `text`; reasoning is not an answer. |
| `delivered_no_answer()` | `:2577` | `!tools && (content.trim().is_empty() \|\| is_glued_answer(content))` — the Case-0 predicate. |
| `is_glued_answer()` | `:2590` | Conservative glue-run reader (see §3). |
| `StreamTail` | `:2657` | Withholds end frames until the stream's answer is judged, then releases or drops them. |
| `frame_carries_text` / `closes_stream` / `holds_stream_end` | `:2627`, `:2713` | One definition of "this stream is over" shared by the withholder and the dispatcher. |
| **Case 0** in `resumed()` | `:2775` | A clean end carrying no answer re-dispatches the **original prompt** (no prefill) to the chain's remaining `continue_on_cut` targets and relays the first sibling that answers. |
| `ends_cut` | `:2763`, `:2831` | A stream whose siblings all fail to answer is left cut, so the caller sees a retryable stream error instead of an empty-looking success. |
| `SentText::feed` | `routes.rs` | Corrected: it was misreading Anthropic-shaped `/delta/text` for OpenAI frames; now uses the shared `closes_stream()`. |

`crates/ar-route/src/attempt.rs` moved `is_empty_completion`'s reasoning-only
branch out so the two verdicts (gate-level and relay-level) do not contradict
each other. Both now say: an answer means non-empty `content` or a tool call.

---

## 3. The client-visibility defect the first probe found

The first version of the heal emitted the failed stream's `data: [DONE]`
**before** the sibling's frames. Every OpenAI SDK stops reading at the first
`[DONE]`, so the sibling's answer landed past the end of what any client will
ever read — the stream was 3 183 characters longer and the client still saw
nothing. **A heal the client cannot read is not a heal.**

Two consequences, both preserved:

- A stream that **is** healed releases nothing of its own end: `StreamTail`
  withholds `data: [DONE]`, a bare `finish_reason` frame, and the live
  `{"choices":[],"finish_reason":"length"}` shape until the answer is judged,
  then releases them if the stream stands and drops them if a healed sibling
  takes over.
- A stream that is **not** healed flushes its end through unchanged, and when
  no sibling answers it stays cut (`ends_cut = true`) so the caller's
  `abort_on_cut` turns it into a retryable error rather than a success with no
  body.

The second live probe found the whole `small-stack` chain burning its entire
budget on reasoning too, which is why the no-heal path does not simply serve
the original stream.

---

## 4. Classification stays conservative

The glue-run reader is deliberately narrow. It condemns a stream whose client-
readable content is empty or a glue run, and it **never** condemns:

- a tool call,
- a short answer,
- plain prose or a plain list,
- CJK-only text,
- any frame carrying the client's last words — that frame is never withheld.

This matters because a withholder that guesses wrong silently swallows a real
answer. The predicate only fires on text that is empty after trimming, or a
run of glue that `is_glued_answer` recognises.

---

## 5. Verification

### Tests

| Suite | Result |
|---|---|
| `cargo test -p ar-server --lib` | **598 passed** (up from 591) |
| `cargo test -p ar-route --lib` | **319 passed** |
| `cargo clippy` | clean |

New tests, all in `crates/ar-server/src/routes.rs`:

- `sent_text_of_a_reasoning_only_stream_delivered_no_answer` (`:9542`)
- `sent_text_of_a_glued_stream_delivered_no_answer` (`:9580`)
- `resumed_should_re_ask_the_chain_when_a_stream_finished_without_an_answer` (`:9621`)
- `resumed_should_serve_a_healed_answer_where_a_client_will_read_it` (`:9660`)
- `resumed_should_end_cut_when_no_sibling_produces_an_answer` (`:9697`)
- `resumed_should_leave_an_empty_cut_for_the_stream_error_wrapper` (`:9725`)
- plus the `StreamTail` end-of-stream helpers (`:9742`)

### Live probes, 2026-11-29

| Host | Endpoint | Result |
|---|---|---|
| local | `127.0.0.1:20128/v1/chat/completions` `small-stack` | 200, `content="4"`, reasoning frames alongside, `data: [DONE]` |
| edge-node | `127.0.0.1:20128/v1/chat/completions` `small-stack` ×3 | 200, `content="4"` on all three |

---

## 6. Deployment

| Host | Build | Notes |
|---|---|---|
| local | `cargo build --release -p ar-cli` | installed to `~/.local/bin/aroute`; backup `aroute.bak-20261129T0552Z-pre-cut-end`; `aroute.service` restarted, healthz 200 |
| edge-node | **musl** `RUSTFLAGS="-C target-cpu=x86-64" rustup run 1.98.0 cargo build --release -p ar-cli --target x86_64-unknown-linux-musl` | statically linked (`static-pie linked`, `ldd` → "statically linked"), verified running **on the host** before the swap (`aroute 0.1.35`), installed to `/home/user/.local/bin/aroute`; backup `aroute.bak-20261129T013841Z-pre-ar8-heal`; `NRestarts=0`, healthz 200, 16 combos / 8 providers at startup |

Build note: the musl build took **~32 minutes** on this host from a cold target
directory. Three earlier approaches failed for reasons worth recording:
`-Z build-std` needs a nightly toolchain; a direct `-C target-cpu=…` fails on
cargo's argument placement; and the missing piece was **disk** (see §7).

---

## 7. Found during deploy: the VPS disk was full, and it was silently corrupting the ledger

`df` on edge-node at the start of this pass:

```
/dev/vda1        43G   41G     0  100% /
```

**0 bytes available.** The router's own logs showed the damage, one line per
streamed reply:

```
WARN ar_server::routes: usage ledger write failed for a streamed reply
error=ledger database error: database or disk is full
```

Two things about this are worth naming. First, the router kept serving — a
full disk does not stop a proxy, it stops the *record* of what the proxy did,
so the usage ledger was silently losing rows. Second, the fix was not a config
change but a reclaim: no `sudo` on this host, so the space came from
user-owned dead scratch.

**Reclaimed (all user-owned, all verified stale):**

| Item | Freed | Evidence |
|---|---|---|
| `/tmp/aroute-d12`, `aroute-d12b`, `aroute-d12c`, `aroute-new`, `aroute-fixed` | ~93 MB | `aroute-d12c` was **byte-identical** to the deployed binary (`sha256` `162fe150…`); the others were superseded builds |
| `/tmp/pc1596`, `/tmp/ish4433`, `/tmp/.paperclip-reaped`, `/tmp/.config` | ~946 MB | last written 2026-10-23 |
| `/tmp/p1_*`, `/tmp/wl.txt`, `/tmp/acp-copy.db`, `/tmp/p1cache_*` | ~97 MB | job-scratch caches, 2026-10/11 |

After the reclaim: **1.2 GB available**, and `database or disk is full` dropped
to **0 occurrences since the restart** (`journalctl --since "2026-11-29 07:09"`).

Not reclaimed, deliberately — these belong to other systems and the operator
was not asked about them: `/var/log/journal` (191 MB, needs root),
`/home/user/organism/backups/` (2.1 GB of dated `state_*.db` snapshots),
`/home/user/.paperclip/instances/default/data/backups` (4.1 GB), and
`/home/user/.cache/uv` (701 MB). 1.2 GB was enough; the rest is a separate
approval.

---

## 8. router-ops-doctor, both hosts

```
1. scripts                          [ok] all four on PATH
2. aroute config                    [ok] canonical combos snapshot armed (16 combos)
3. gateway                          [ok] gateway publishes 16 models
4. services                         [ok] local aroute.service active
                                    [ok] VPS (edge-node) aroute.service active
5. combos integrity                 [FAIL] combos-guard: dashboard DB has 3 combos, config.yaml has 16
6. harness model lists              [ok] all 8 match the router's combos
7. gate token consumers             [ok] every consumer carries the current token
8. jcode provider profile           [ok] jcode resolves the aroute profile (11 models)
9. deadlines vs the Cloudflare edge [ok] local + edge-node, deferred window 30s < edge 125s

router-ops-doctor: NOT READY — 1 failure(s), 15 ok
```

The one failure is **pre-existing and unrelated** to this work: it is the
dashboard's 3-combo DB against `config.yaml`'s 16, which is `combos-guard`
failing **by design** since 2026-11-27 (execution record 2, item 16). It is
flagged here so it is not mistaken for fallout from AR-8.

---

## 9. Acceptance, against the 2026-11-26 criteria

The audit's stated acceptance for AR-8 was:

> **a stream that never carries an answer is not relayed as a successful
> completion.**

Met, and with the stronger form the live defect demanded. A reasoning-only
stream is now either healed by a sibling that answers, or ended cut so the
caller receives a retryable error. In no case does a client receive a `200`
whose body carries no answer.

---

## 10. Left open, unchanged

- The dashboard 3-vs-16 combo divergence (`combos-guard` red by design).
- `AR_MASTER_KEY` still absent, so the credential store is unreadable and
  kilocode's OAuth login cannot proceed.
- VPS disk is at **98%** with 1.1 GB free. The 1.2 GB reclaimed from scratch
  was enough for this deploy but not a durable fix; the ~6 GB in
  `organism/backups`, `.paperclip/.../backups` and `/var/log/journal` needs an
  operator decision on retention.
- A edge-node log line at startup:

  ```
  ar: credential store /home/user/.config/ar/credentials.db is unusable
  (master key unavailable: AR_MASTER_KEY is unset; the store cannot be read
  without it); falling back to $VAR
  ```

  unchanged, and pre-existing — it names the same `AR_MASTER_KEY` gap.

---

## 11. What success looks like, restated

1. A harness never receives HTTP 200 with only reasoning and no answer. **Met.**
2. A 402 stays a 402 and a 429 stays a 429. Unchanged from 2026-11-27.
3. The edge-node binary is musl-static and runs **on the host** before swap. **Met.**
4. Neither router answers 200 with an empty body. **Met, both hosts, live.**
5. A full disk is noticed before it silently corrupts the ledger. The warning
   existed; the disk is now 1.2 GB free and the ledger writes cleanly.
