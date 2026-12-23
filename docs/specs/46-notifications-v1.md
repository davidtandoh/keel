# Spec 46: Generic Notifications v1

- **Linked ADR:** ADR-0047
- **Status:** Approved
- **Release target:** Keel January v1 (DAG node W3c)
- **Numbering note:** Spec 46 / ADR-0047 numbering confirmed on 2026-12-21.

## Problem

Operators supervising coding agents across one or more machines must keep Studio open or poll CLI commands to notice when a worker stalls waiting for input, a job or lane finishes or fails, a policy guard blocks a command, a proposal awaits approval, or a host degrades into critical pressure or goes offline. ADR-0005 explicitly deferred push notifications as a separate guarded executor with receipts.

Keel already observes every signal above through probes, receipts, ledgers, ring buffers, and health checks. What is missing is a generic, failure-isolated, outbound notification pipeline with anti-spam controls, multi-host attribution, and zero hardcoded personal tools, accounts, paths, or hostnames.

## Scope and Non-Goals

### Scope (January v1)

1. Observed-state notification event derivation reusing existing Keel state and receipts.
2. A pluggable outbound `NotificationChannel` adapter trait with:
   - OS desktop notification (`os_desktop`), auto-detected and silently skipped when unavailable or headless.
   - Generic HTTPS JSON webhook (`webhook`) with optional payload presets (`generic`, `slack`, `discord`, `ntfy`), referencing URLs and tokens strictly via env var names.
   - Optional Studio UI toast and badge (`studio_ui`) backed by `GET /api/notifications` and existing SSE wakeups.
3. CLI surface: `keel notify status`, `keel notify list`, and `keel notify test`.
4. Anti-spam and reliability controls: edge-triggered transition deduplication, cooldown, quiet hours with critical override, per-channel severity routing, sliding-window rate limiting with burst digests, bounded retry with capped exponential backoff, failure isolation, and audit receipts.
5. Single-machine and multi-machine attribution with partial-coverage honesty and duplicate prevention.
6. Alignment with Spec 39 human action tiers (`immediate` / `preview` / `confirm`).

### Non-Goals

- Inbound webhook endpoints, callback servers, or bidirectional chat-bot replies.
- Hardcoded personal tools, accounts, private hostnames, or vendor SDKs (no SMTP/email, SMS, or PagerDuty SDKs).
- Inline webhook URLs, tokens, or credentials in `fleet.yaml`, action plans, receipts, or logs.
- Trusting unverified agent prose or self-reports as notification triggers.
- Replacing Studio Decisions (`keel/src/decisions.rs`) as the canonical attention queue.
- Automatically executing remediation or approval actions from a notification.

## Existing Architecture and Observed Event Sources

Notifications v1 reuses existing Keel state rather than inventing a parallel event store:

| Existing files | Already observed state | How Notifications v1 reuses it |
| --- | --- | --- |
| `keel/src/workers.rs`, `keel/src/workers_probe.py`, `keel/src/worker_activity_probe.py` | `LiveWorker` and `LifecycleState::{Starting, Working, Waiting, NeedsCaptain, Recovering, Stopping, Stopped, Unknown}`. `needs_captain` is derived solely from explicit status events (`approval_wait`, `human_driving`); incomplete probes fail closed to `unknown`. | Emits `worker_needs_input` at severity `warn` (amber) on transitions into `NeedsCaptain`. Never emits false alerts or false recoveries on `Unknown`. |
| `keel/ui-src/src/model.ts`, `keel/ui-src/src/views/Workers.tsx`, `keel/ui-src/src/console/headline.ts` | Studio maps `needs_captain` to `"Needs you"` with amber (`warn`) tone (`stateTones["Needs you"] = "warn"`). | Keeps amber / `warn` semantics consistent across events, Studio toasts, and CLI output. |
| `keel/src/jobs.rs`, `keel/src/job_wait.rs`, `keel/src/reaper.rs` | Detached typed jobs (`TracingCanary`, `CheckPins`, `BackpassDataset`, `ProjectEval`, `WorkerDispatch`) under `~/.keel/jobs/<job_id>/` write atomic terminal `receipt.json` / `job.json` (`succeeded`, `failed`, `cancelled`, `exit_code`, `finished_utc`); `reaper.rs` emits `ReapAction` (`owner_gone`, `lease_expired`). | Emits `job_finished` from terminal receipts and abnormal lease reaps. |
| `keel/src/loop_engine.rs` | Append-only `events.jsonl` and `state.json` with `Phase::{AwaitingHuman, AwaitingQuota, Paused, Complete, ...}` and `EscalationCategory`. | Emits `worker_needs_input` on `AwaitingHuman` / `AwaitingQuota` and `lane_finished` on `Complete` or circuit-breaker escalation. |
| `keel/src/decisions.rs`, `keel/src/mcp_write.rs`, `keel/src/proposals.rs` | Unified attention feed (`keel_job`, `coordinator_hold`, `keel_mcp_proposal` via `mcp_write::list_pending_proposals`, `keel_host_pressure`, `keel_tracing`, component drift, `awaiting_human` / `awaiting_quota`) and Spec 19 proposals. | Emits `approval_pending` for newly observed pending proposals or holds. |
| `keel/src/hook.rs`, `keel/src/control.rs` | `Verdict::Block` decisions appended to the bounded `0o600` hook ring buffer (`RING_ENTRIES = 200`, `4 MiB`); `~/.keel/control.json` stop flags (`paused`, `block_new`, `revoke_l3`). | Emits `guard_blocked` on new `Verdict::Block` records or emergency stop activation. |
| `keel/src/governor.rs`, `keel/src/host.rs`, `keel/src/fleet_freshness.rs`, `keel/src/watch.rs`, `keel/src/security.rs` | `governor::State::{Green, Yellow, Red}` (RAM, critical disk, active OS memory pressure), host `ProbeResult::Unavailable` and `TailscalePeerHealth`, `fleet-freshness.json` snapshots, and Spec 35 local security scan findings. | Emits `host_health_critical` on `State::Red` or critical Spec 35 findings, and `host_offline` when a declared host becomes unavailable or stale. |
| `keel/src/ui.rs`, `keel/ui-src/src/components/Strip.tsx` | `ui.rs` provides bounded SSE `GET /api/events` (`FleetEvents`, up to 6 clients, 15s heartbeat, 60s lease) and `GET /api/receipts`. `Strip.tsx` shows rail badges and dots, with no toast or notification drawer yet. | Serves `GET /api/notifications` and publishes SSE wakeups on new events. Adds optional Studio toast and badge without adding a second stream. |
| `keel/macos-tray/Sources/KeelMenuBar.swift` | Polls loopback `/api/health`, `/api/status`, `/api/workers`, and `/api/quota` every 10 seconds. Does not currently post OS notifications. | v1 OS notifications run from the `keel` binary. Optional future handoff lets the companion read `GET /api/notifications` for native notification center banners. |
| `keel/src/schema.rs`, `keel/src/ci_budget.rs`, `keel/src/traces.rs`, `keel/src/voice.rs`, `keel/Cargo.toml` | `fleet.yaml` (`schema_version: "2"`, `deny_unknown_fields`, `$XDG_CONFIG_HOME/keel/fleet.yaml` or `~/.config/keel/fleet.yaml`), `KEEL_*` env var references, and bounded `curl --config -` HTTPS transport (zero HTTP/TLS crates in `Cargo.toml`). | Adds an optional `notifications` block to `fleet.yaml` and reuses bounded `curl --config -` for webhooks so `Cargo.toml` stays minimal. |

## Event Model

### Schema (`NotificationEvent`)

All structs use `#[serde(deny_unknown_fields)]`, bounded string lengths, and secret/path redaction before serialization:

```json
{
  "id": "a3f19c204b8e7d12",
  "dedupe_key": "worker_needs_input:station-a:codex-4821",
  "kind": "worker_needs_input",
  "severity": "warn",
  "source_host": "station-a",
  "subject": {
    "worker_id": "codex-4821",
    "job_id": null,
    "lane_id": null,
    "proposal_id": null,
    "project": "web-app"
  },
  "observed_utc": "2026-12-21T15:00:00Z",
  "summary": "[station-a] Worker codex-4821 needs input (web-app)",
  "deep_link": "/#/workers",
  "evidence_source": "worker_probe"
}
```

Field rules:

- `id`: deterministic lowercase hex SHA-256 prefix (16–32 chars) over canonical `(kind, source_host, subject_key, transition_token)`.
- `dedupe_key`: stable `<kind>:<source_host>:<subject_key>` string used for edge-triggered state tracking and cooldown.
- `kind`: `worker_needs_input | guard_blocked | approval_pending | job_finished | lane_finished | host_health_critical | host_offline | test`.
- `severity`: `info | warn | critical` (ordered `info < warn < critical`).
- `source_host`: host ID from `fleet.yaml`, or `"local"` in Day-0 single-host mode.
- `subject`: bounded, redacted identifiers (`worker_id`, `job_id`, `lane_id`, `proposal_id`, `project`). No raw filesystem paths, prompts, or transcripts.
- `observed_utc`: RFC 3339 UTC timestamp from the underlying receipt, ledger entry, or probe sample.
- `summary`: single-line redacted text (`<= 240` chars, control characters stripped).
- `deep_link`: optional relative Studio hash route (`/#/workers`, `/#/decisions`, `/#/machines`, `/#/tracing`).
- `evidence_source`: `worker_probe | job_receipt | loop_ledger | hook_ring | mcp_proposal | governor_probe | host_probe | security_scan | cli_test`.

### Pure Derivation Contract

Event derivation is a pure Sans-I/O transition function matching Keel's reducer style:

```rust
fn derive_transitions(
    prior: &MonitorSnapshot,
    current: &MonitorSnapshot,
    now_utc: &str,
) -> (MonitorSnapshot, Vec<NotificationEvent>);
```

**Observed-state invariant:** Events are derived only from verified receipts, ledger transitions, probe outputs, and hook ring records. Unverified agent prose never triggers an event. When a worker probe is incomplete (`probe_complete: false` or `lifecycle: unknown`), the reducer preserves the prior known state and fails closed — emitting neither a false `worker_needs_input` alert nor a false recovery.

## Trigger Events

| `kind` | Default severity | Observed source & transition | Studio `deep_link` |
| --- | --- | --- | --- |
| `worker_needs_input` | `warn` (amber) | `workers.rs` enters `NeedsCaptain` (from explicit `approval_wait` / `human_driving` event), or `loop_engine.rs` enters `AwaitingHuman` / `AwaitingQuota`. | `/#/workers` |
| `guard_blocked` | `warn` (`critical` on emergency stop activation) | New `Verdict::Block` record in `hook.rs` ring buffer, or `control.rs` transitions `paused` / `block_new` / `revoke_l3` to `true`. | `/#/decisions` |
| `approval_pending` | `warn` | New pending entry in `mcp_write::list_pending_proposals`, Spec 19 `proposals.rs`, or `decisions.rs::holds`. | `/#/decisions` |
| `job_finished` | `info` (`succeeded`), `warn` (`failed` / abnormal reap) | `jobs.rs` terminal `receipt.json` transition (`running -> succeeded \| failed`), or `reaper.rs` `ReapAction` (`owner_gone`, `lease_expired`). | `/#/workers` |
| `lane_finished` | `info` (`Complete`), `warn` (circuit-breaker halt) | `loop_engine.rs` transitions into `Phase::Complete` or repeated-failure escalation. | `/#/workers` |
| `host_health_critical` | `critical` | `governor.rs` transitions into `State::Red` (RAM >= `red_ram_used_percent`, free disk < `critical_disk_bytes()`, or critical OS memory pressure), or a new critical Spec 35 finding. | `/#/machines` |
| `host_offline` | `critical` | Declared host in `fleet.yaml` transitions to `ProbeResult::Unavailable` or remains stale beyond its freshness threshold. | `/#/machines` |
| `test` | requested (`info` default) | Explicit `keel notify test` or Studio `notifications.test` invocation. | `/#/decisions` |

Worker-needs-input deliberately keeps **amber / `warn`** severity to match Studio's `"Needs you"` tone and reserve `critical` for outages, critical resource pressure, and emergency stops.

## Generic Delivery Channels

### Adapter Trait

All delivery runs through one additive trait so future channels plug in without changing event derivation, filtering, or routing:

```rust
pub trait NotificationChannel: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> ChannelKind;
    fn availability(&self) -> ChannelAvailability;
    fn deliver(&self, event: &NotificationEvent, timeout: Duration) -> DeliveryOutcome;
}
```

`DeliveryOutcome` is one of `Delivered { http_status }`, `Skipped { reason }`, or `Failed { retryable, http_status, reason }`.

### (a) OS Desktop (`os_desktop`)

- **macOS:** Auto-detects `terminal-notifier` first (enabling click-to-open for loopback Studio `deep_link`), then falls back to `/usr/bin/osascript`. Title, subtitle, and message are passed as explicit argv values via `on run argv` — never interpolated into AppleScript or shell strings.
- **Linux:** Auto-detects `notify-send` only when a graphical session (`DISPLAY` or `WAYLAND_DISPLAY`) and session bus are present.
- **Headless / unavailable:** Missing binary, SSH-only session, CI environment, or absent display returns `Skipped { reason: "unavailable" }` silently without erroring or logging noise.
- **Future companion integration:** `keel/macos-tray/Sources/KeelMenuBar.swift` does not post OS notifications today. A later additive slice may let it poll `GET /api/notifications` and display native notification-center banners while keeping `keel` as the single producer.

### (b) Generic Webhook (`webhook`)

- Sends outbound HTTPS POST JSON using bounded `curl --config -`, matching `keel/src/traces.rs`, `keel/src/voice.rs`, and `keel/src/ci_budget.rs`. URLs, headers, tokens, and request bodies travel through stdin, never argv or stderr. No new HTTP or TLS crate is added to `keel/Cargo.toml`.
- Optional payload presets via `preset`:
  - `generic` (default): canonical `NotificationEvent` JSON object.
  - `slack`: `{ "text": "<summary>", "blocks": [...] }`.
  - `discord`: `{ "content": "<summary>" }`.
  - `ntfy`: `{ "title": "<kind>", "message": "<summary>", "priority": <mapped> }`.
- `url_env` (required) and optional `token_env` / `auth_header_env` accept env var names only (`KEEL_NOTIFY_*`). Inline URLs and tokens are rejected by schema validation.
- Every webhook request sends `X-Keel-Event-Id: <event.id>` and `Idempotency-Key: <event.id>`.

### (c) Studio UI Toast and Badge (`studio_ui`)

- Backend exposes read-only `GET /api/notifications` returning recent events (bounded, redacted), unread/active counts, channel status (never secret values), and fleet coverage (`complete` vs `partial` with unreachable host IDs).
- New events trigger the existing `FleetEvents` SSE stream (`GET /api/events`) rather than opening a second event stream.
- Studio renders calm Quiet Craft toasts (amber styling for `warn` / `worker_needs_input`, auto-dismiss for `info`, sticky dismissible for `warn` and `critical`, honoring `prefers-reduced-motion`) and a subtle badge linking to the event's `deep_link`.

### (d) CLI (`keel notify`)

- `keel notify status [--config <path>] [--json]` — show enabled state, role, active channels, availability, env-var readiness booleans (`url_env_set`, `token_env_set`), quiet-hours state, and host coverage.
- `keel notify list [--limit N] [--json]` — show recent derived events and delivery receipts (bounded, redacted).
- `keel notify test [--channel <id>] [--severity info|warn|critical] [--dry-run] [--json]` — send or preview a synthetic `test` event (`--dry-run` prints the redacted payload and target channel readiness without sending).

## Configuration

Notifications are **disabled by default**. When the `notifications` section is omitted from `fleet.yaml`, Keel performs no OS notification calls and no outbound webhook requests.

Example generic configuration in `~/.config/keel/fleet.yaml`:

```yaml
notifications:
  enabled: false
  role: auto # auto | notifier | producer_only
  cooldown_secs: 300
  worker_needs_input_grace_secs: 20
  notify_on_recovery: false
  kinds:
    worker_needs_input: true
    guard_blocked: true
    approval_pending: true
    job_finished: true
    lane_finished: true
    host_health_critical: true
    host_offline: true
  quiet_hours:
    enabled: false
    start: "22:00"
    end: "07:00"
    timezone: "UTC"
    allow_critical: true
  rate_limit:
    max_per_window: 10
    window_secs: 300
    digest_on_burst: true
  retry:
    max_attempts: 3
    base_backoff_ms: 1000
    max_backoff_ms: 30000
  channels:
    - id: desktop
      kind: os_desktop
      enabled: true
      min_severity: warn
    - id: studio
      kind: studio_ui
      enabled: true
      min_severity: info
    - id: team-webhook
      kind: webhook
      enabled: false
      min_severity: warn
      kinds: [worker_needs_input, guard_blocked, host_health_critical, host_offline]
      preset: generic # generic | slack | discord | ntfy
      url_env: KEEL_NOTIFY_WEBHOOK_URL
      token_env: KEEL_NOTIFY_WEBHOOK_TOKEN
```

## Anti-Spam and Reliability

- **Edge-triggered deduplication:** Active alert keys are persisted atomically in `~/.keel/notifications/state.json` (`0o600`, bounded to 512 keys). Repeated polls observing the same unchanged condition do not re-notify. Recovery clears the key (and emits an `info` recovery notice only if `notify_on_recovery: true`).
- **`worker_needs_input` grace delay:** A per-key debounce (`worker_needs_input_grace_secs`, default `20`) delays `worker_needs_input` alerts by persisting first-seen timestamps in `state.json`. Active terminal users who respond within the grace window are not interrupted; recovery clears the pending timestamp before any alert fires.
- **Cooldown:** Per-`dedupe_key` minimum interval (default `300s`) dampens flapping conditions.
- **Quiet hours:** Suppresses `info` and `warn` delivery during the configured local/IANA window while delivering `critical` when `allow_critical: true`. Suppressed events are still recorded in the receipt log with `outcome: "suppressed_quiet_hours"`.
- **Severity routing:** Each channel specifies `min_severity` and an optional `kinds` allowlist.
- **Rate limiting and burst digest:** Sliding-window cap per channel (`max_per_window` per `window_secs`). Overflow collapses into one summary digest event instead of dropping alerts silently or flooding channels.
- **Bounded retry and backoff:** Webhook retries `5xx`, `429`, and timeouts up to `max_attempts` (default `3`) using capped exponential backoff (`1s -> 4s -> 16s`, cap `30s`). Non-429 `4xx` responses fail immediately without retry. OS desktop notifications do not retry.
- **Failure isolation:** Delivery executes out of band on a bounded queue (`sync_channel(64)`, dropping the oldest `info` event on saturation so `warn`/`critical` are preserved) with hard per-delivery timeouts (`3s` OS desktop, `5s` webhook). Notification failures never block or fail jobs, workers, hooks, governor checks, or Studio responses.
- **Audit receipts:** Every delivery, skip, suppression, and failure appends one redacted line to `~/.keel/notifications/receipts.jsonl` (`0o600`, bounded ring of 500 entries / `1 MiB`) containing `event_id`, `dedupe_key`, `kind`, `severity`, `source_host`, `channel_id`, `outcome`, `http_status`, `attempts`, `duration_ms`, and `recorded_utc`.

## Single-Machine and Multi-Machine Attribution

- Every event carries `source_host` and displays host attribution visibly (`[<host>] <summary>`).
- Remote host events fire only when actually observed through existing probes (`host.rs`, `workers.rs`, `decisions.rs`).
- **Partial-coverage honesty:** If any declared host returns `ProbeResult::Unavailable` or stale evidence, Keel emits a deduplicated `host_offline` event and sets `coverage: "partial"` with the unreachable host IDs in `keel notify status` and `GET /api/notifications`. Incomplete coverage never implies "all clear".
- **Duplicate prevention across hosts:**
  1. `role: notifier` designates one fleet observer host (default via `role: auto`: the host running the fleet observer / Studio server). Worker hosts configured with `role: producer_only` record local receipts without independently firing fleet webhooks.
  2. Deterministic `event_id` plus `Idempotency-Key` and `X-Keel-Event-Id` headers allow downstream webhook receivers to deduplicate if two observers briefly overlap during failover.

## Security and Privacy

- **Redaction:** All event summaries, subjects, payloads, and receipts pass through existing redaction rules (`jobs::redact`, `hook.rs` secret markers). Local absolute paths, prompts, command lines, and transcripts are excluded; only bounded relative labels and project slugs are emitted.
- **Webhook egress guardrails:**
  - Only URLs resolved from explicitly configured `KEEL_NOTIFY_*` env vars are contacted.
  - `https://` is required by default (`--proto =https`, `--max-redirs 0`).
  - URLs containing embedded `user:pass@` credentials, link-local addresses, or cloud metadata ranges (`169.254.0.0/16`, `fe80::/10`) are rejected.
  - Plaintext `http://127.0.0.1` / `http://[::1]` is permitted only under an explicit local test flag.
- **No inbound endpoints:** Keel opens no listening sockets for notifications.
- **Secret isolation:** Webhook URLs and tokens are never stored in `fleet.yaml`, written to action plans or receipts, logged to stderr, or returned by Studio APIs. Status outputs report booleans only (`url_env_set`, `token_env_set`).

## Permission Tier Alignment (Spec 39 and Spec 40)

| Operation | Tier (Spec 39) | MCP Band (Spec 40) | Guard |
| --- | --- | --- | --- |
| `keel notify status`, `keel notify list`, `GET /api/notifications` | Tier 1 (`immediate`) | Read | Read-only, bounded, redacted; no secret values. |
| Outbound delivery on an already-enabled config | Observational | — | Non-mutating egress only; `control.rs` emergency stops still allow `critical` alerts so operators see the stop. |
| `keel notify test` / Studio `notifications.test` (external channel) | Tier 2 (`preview`) | Act (preview) | Shows target channels, env-var readiness booleans, and redacted payload before firing. |
| Studio `notifications.configure` (enable or change webhook egress) | Tier 3 (`confirm`) | Act (confirm) | Plan/digest preview, explicit confirmation, loopback CSRF guard, and `control.rs` stop enforcement. |

## Acceptance Criteria

### Automated Single-Machine Matrix (Offline)

Deterministic tests using fixture snapshots, a fake OS notifier adapter, and a loopback fake webhook receiver:

1. Disabled by default: omitted `notifications` config triggers zero OS calls and zero HTTP requests.
2. Each trigger kind (`worker_needs_input`, `guard_blocked`, `approval_pending`, `job_finished`, `lane_finished`, `host_health_critical`, `host_offline`) derives the expected event, `severity`, `deep_link`, and `evidence_source`.
3. `worker_needs_input` always uses severity `warn` (amber), never `critical`.
4. Edge-triggered dedupe: repeated identical polls emit once; recovery clears the key and a subsequent transition re-emits.
5. Cooldown suppresses rapid flapping inside `cooldown_secs`.
6. Quiet hours suppress `info`/`warn` with `suppressed_quiet_hours` receipts while delivering `critical` when `allow_critical: true`.
7. Burst rate limit collapses overflow into a single digest notification.
8. Retry policy: `503`, `429`, and timeout retry with bounded backoff up to `max_attempts`; `400` fails immediately with no retry.
9. Failure isolation: failing or hanging channel never blocks or fails job completion, hook verdict, or API response.
10. Security: secrets and absolute paths are redacted; `http://` non-loopback, redirects, `user:pass@`, and link-local metadata URLs are rejected; receipts contain no URLs or tokens.
11. Headless OS skip: missing `DISPLAY`/`WAYLAND_DISPLAY` or missing notifier binary returns `Skipped` cleanly.

### Automated Multi-Machine Matrix (Offline)

1. Events from multiple hosts preserve distinct `source_host` labels and `[<host>]` prefixes.
2. An unreachable declared host emits a deduplicated `host_offline` event and sets `coverage: "partial"` with the unreachable host ID.
3. A `producer_only` host suppresses outbound fleet webhook calls while recording local receipts; a `notifier` host delivers with deterministic `event_id` and `Idempotency-Key`.
4. Incomplete worker probe (`lifecycle: unknown`) neither triggers false `worker_needs_input` nor clears an active alert.

### Live Acceptance Checks

1. macOS desktop delivery verified via `terminal-notifier` or `/usr/bin/osascript` (including click-to-open if available).
2. Linux desktop delivery verified via `notify-send`, plus silent skip in a headless SSH session.
3. Live HTTPS webhook test verified against a real endpoint with `keel notify test --channel team-webhook`, confirming secret-free `receipts.jsonl`.
4. Studio UI toast and badge verified in dark and light themes at `1440×900` within the existing `<= 650 KiB` brotli bundle budget.

### Definition of Done

- Spec 46 and ADR-0047 approved, numbering verified against sibling v1 branches.
- P1–P3 merged with zero new HTTP/TLS crate dependencies in `keel/Cargo.toml`.
- All single-machine and multi-machine offline tests pass under `cargo test --locked`.
- Studio tests, typecheck, and bundle budget pass.
- `python3 scripts/check_keel_records.py` and `public_tree` checks pass with zero personal identifiers.

## Phased Implementation Plan (January v1)

| Phase | Deliverables | Likely files touched |
| --- | --- | --- |
| **P1** | Schema block (disabled by default), pure `derive_transitions`, `NotificationChannel` trait, `os_desktop` adapter, `state.json` dedupe, `receipts.jsonl`, `keel notify status\|list\|test`, hook into terminal job receipts and `keel watch`. | `keel/src/notifications.rs`, `keel/src/schema.rs`, `keel/schema/fleet-v2.json`, `keel/src/main.rs`, `keel/src/jobs.rs`, `keel/src/watch.rs`, `keel/tests/spec46_notifications.rs` |
| **P2** | Bounded `curl --config -` webhook adapter with `generic`/`slack`/`discord`/`ntfy` presets, env-var-only secrets, HTTPS/redirect/metadata guards, async bounded queue, retry/backoff, multi-host `role` and partial-coverage reporting. | `keel/src/notifications/webhook.rs`, `keel/src/notifications/queue.rs`, `keel/src/notifications.rs`, `keel/tests/spec46_notifications.rs` |
| **P3** | `GET /api/notifications`, `FleetEvents` SSE wakeup, Spec 39 `notifications.test` and `notifications.configure` actions, quiet hours with critical override, burst digest, Studio toast/badge component. | `keel/src/ui.rs`, `keel/src/actions.rs`, `keel/ui-src/src/components/Notifications.tsx`, `keel/ui-src/src/components/Strip.tsx`, `keel/ui-src/src/App.tsx`, Vitest + Playwright tests |

Post-v1 additive follow-up: optional handoff from `GET /api/notifications` to `keel/macos-tray/Sources/KeelMenuBar.swift` for native macOS notification-center banners.

## Owner Decisions (2026-12-21)

1. **`keel init --write` default and prompt:** Leave `notifications.enabled: false` by default, and offer an interactive opt-in prompt for local-only OS desktop notifications (`os_desktop`). Non-interactive stdin defaults to disabled without extra stdout lines.
2. **Headless evaluation:** Run periodic transition evaluation inside `keel watch` and Spec 35 user schedules (`keel/src/schedule.rs` via `notify-eval` / `keel notify eval`) when `keel ui` is not running.
3. **`worker_needs_input` grace delay:** Apply a 20-second debounce (`worker_needs_input_grace_secs`, default `20`) before notifying so active terminal users are not interrupted immediately.
4. **`keel notify mute --for <duration>`:** Deferred to post-v1.
5. **Record numbering:** Spec 46 / ADR-0047 numbering is confirmed.
