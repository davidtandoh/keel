# Spec 01: Studio UI v5 and Pluggable Worker Takeover

- **Status:** Implemented
- **Date:** 2026-12-05
- **Decision records:** ADR-0006 (amends ADR-0003)
- **Terms:** `Session backend`, `Herdr`, `Glass`, `Worker glass`, `Takeover`

---

## 1. Problem and Goals

The hand-written vanilla bundle under `keel/assets/` stands at `301,985 / 307,200`
bytes (`98.3%` full, `5.2 KiB` remaining). That ceiling blocks both an upgraded
operator experience and live interactive terminal takeover.

This specification defines:

1. A **compiled TypeScript Studio UI** embedded into the single static `keel`
   Rust binary with zero Node.js runtime dependency and strict offline CSP.
2. A **Studio Dock UX** preserving high fleet information density, warm
   drafting-paper light and anodized midnight-slate dark themes, crisp
   `6px`/`4px`/`0px` geometry, and zero-scroll overview while adding a dockable
   multi-worker pane, `⌘K` command palette, and real-time streaming.
3. A **generic per-host `session_backend`** (`herdr` default on macOS and Linux,
   `rex` and `tmux` peer adapters, read-only fallback for unmanaged processes)
   proxied through `keel ui` over SSH/Tailscale.
4. A **Watch-first, audited Takeover safety model** so operators can observe
   structured Firstmate-style activity, diffs, and a live terminal mirror, then
   explicitly take over keyboard input while pausing autonomous loop ticks.

### Non-Goals

- Building a full code editor or IDE inside `keel ui`.
- Exposing per-host terminal ports directly to browsers or external networks.
- Requiring Node.js on target hosts at runtime.

---

## 2. Frontend Architecture and Embedded Asset Contract

### 2.1 Technology Stack

Create a self-contained frontend workspace at `keel/ui-src/` using the lean
converged stack shared by Omnigent and KiroCrew:

- **Core:** React 18, TypeScript (strict), Vite, Tailwind CSS v4.
- **Primitives & Icons:** Radix UI primitives (`dialog`, `tabs`, `popover`,
  `dropdown-menu`, `collapsible`, `separator`), `lucide-react`.
- **Data & Diffs:** `@tanstack/react-table`, `@pierre/diffs`.
- **Terminal:** `@xterm/xterm` v6 + `@xterm/addon-webgl` + `@xterm/addon-fit`
  wrapped behind a single `TerminalSurface` interface so `ghostty-web`
  (`libghostty-vt` WASM) can swap in later without touching UI components.
- **Tooling:** `vitest` (unit), `tsc --noEmit` (types), Playwright (visual
  regression across light/dark themes at `1440x900`).

### 2.2 Rust Embedding and Build Contract

- Vite builds deterministic hashed static files into `keel/ui-dist/`.
- Rust embeds the static bundle via `include_bytes!` (or a Cargo `ui` feature
  flag enabled by default) with pre-compressed `.br` / `.gz` support.
- Runtime requires **zero Node.js** and serves every asset from the same origin
  with strict offline CSP:
  `default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'`.
- Plain-language UI copy: use *Worker View*, *Console*, *Terminal*, and
  *Operator Dock* in user-facing labels rather than internal terms like *glass*.

### 2.3 Visual Invariants and 5-Tab Operational Studio Overhaul

- **5-Tab Operational Information Architecture (replaces legacy 6-tab isometric stage):**
  1. **`1 Overview`:** Compact host health, native multi-window quotas, CI
     allowance/recent runs, tracing posture, and an optional toggleable
     lightweight **Topology** strip (SSH and OTel routes on demand rather than
     permanently consuming 60% of the viewport).
  2. **`2 Workers`:** Parallel lanes table, active `StagePipeline` stepper,
     worktree conflict indicator, and primary control surface for the Worker Dock.
  3. **`3 Drift`:** Zero-scroll cross-host Drift Matrix, retirement checks, and
     guarded `Plan → Confirm` fleet sync.
  4. **`4 Catalog`:** Two-tier Entity Catalog grouped by `system` and active
     `lifecycle`.
  5. **`5 Method`:** Cross-host Skill Heatmap (`Active` / `Review Needed` /
     `Dormant` / `Unused`), Playbooks shelf, hooks, and Architecture/Flows as a
     secondary sub-view.
  - Legacy `stage.js` isometric projection is retired once `keel/ui-src/` ships
    with full feature parity.
- **Themes preserved verbatim:** Warm drafting-paper light (`#f5f1e6` / `#fbf8ef`
  with `#1f4e9c` cobalt accent) and anodized midnight-slate dark (`#0e131b` /
  `#18202d` with `#86b6ff` and `#e0b25a` brass accents).
- **Geometry preserved:** `6px` sheets/dock, `4px` controls/cards/banners,
  `3px` chips, `0px` flat hairline tables and lists; **zero decorative edge
  accent rails** (hierarchy and selection use tonal fills and full-perimeter
  outlines only); zero-scroll Overview and Drift Matrix at `1440x900`.
- **Persistent Worker Dock:** Resizable bottom or right dock (plus fullscreen
  pop-out) keeping the active fleet tab visible. Supports pinning **1 to 4
  workers** side-by-side in split/watch layout.
- **Workers detail pane (Workers redesign W3):** On **Workers**,
  selecting a row opens that worker in a detail pane. At `1100px` and wider,
  the pane sits beside the full-height list. Below `1100px`, the pane is a
  full-width view, and **‹ Workers** returns focus to the originating row.
  The detail pane and the Worker Dock render the same `WorkerPane`: identity
  header, decision, control line, nudge receipt, folded activity, and a
  **Details** disclosure for identifiers, lease details and terminal attach.
  While a detail is open, the dock is hidden on **Workers** and pinned workers
  appear as a **Pinned · n** switcher in the detail header. On other pages,
  the dock is the pinned-workers tray. A row selection does not pin a worker;
  **Pin** and **Take control** do.
- **`⌘K` Command Palette:** Fuzzy-jump to any host, repository, worker, failing
  check, or dry-run-first `Plan → Confirm` command in two keystrokes.
- **Real-time Push:** Server-Sent Events (`/api/events`) stream fleet status,
  quota changes, worker state transitions, and alert badges, replacing coarse
  polling.

---

## 3. Pluggable `session_backend` and Proxy Architecture

### 3.1 `fleet-v2.yaml` Schema Addition

Add an optional `session_backend` block per host (with fleet-wide default):

```yaml
session_backend:
  default: auto        # auto | herdr | rex | tmux | none
  herdr_bin: herdr     # optional override path
  rex_url: null        # optional local/loopback rex server URL
  idle_detach_secs: 900
```

Resolution order for `auto`: `herdr` → `rex` → `tmux` → `none`.

### 3.2 Rust `SessionBackend` Trait

Define a narrow adapter boundary in `keel/src/session_backend.rs`:

- `herdr` (default on macOS and Linux): integrates with `herdr` CLI and socket
  API to list panes, read native `working` / `blocked` / `idle` state, spawn
  managed worker panes, stream PTY bytes, and send prompts.
- `rex` (peer adapter): proxies Rex's native `/api/control` (`rex.control.v1`,
  OSC 7501/7577 status) and `/api/data` (`rex.data.terminal.v1`) WebSockets.
- `tmux` (universal fallback): lists managed `keel-*` sessions/panes and bridges
  PTY attach/resize over an explicit subprocess pipe.
- `none` (unmanaged sessions): serves structured transcript activity only
  (existing `worker_activity_probe` normalized into Rust) plus an optional
  **"Resume in session"** command when the harness supports resume.

### 3.3 Single-Origin WebSocket Proxy

Browsers connect **only** to `keel ui`:

- `GET /api/workers/{worker_id}/events` (SSE or WebSocket): merged structured
  timeline combining session-backend state (`working`/`blocked`/`idle`),
  transcript tool calls, and changed-file diff metadata (`@pierre/diffs`).
- `GET /api/workers/{worker_id}/terminal` (WebSocket): bidirectional PTY byte
  stream (`binary` frames for stdout/stdin, JSON text frames for `resize`,
  `mode_change`, and `heartbeat`).
- Remote hosts are reached by `keel` over existing SSH/Tailscale channels using
  a dedicated loopback tunnel per attached session; **zero new public or tailnet
  ports** are opened on worker hosts.

---

## 4. Watch-First Takeover Safety Model

1. **Watch Mode (Default):** Opening any worker displays Structured Activity,
   live diffs, and the Terminal Mirror with **input locked** (`write_enabled: false`).
   Any client stdin frame received while in Watch Mode is rejected server-side
   with a typed protocol error.
2. **Explicit Takeover (`POST /api/workers/{worker_id}/takeover`):**
   - Requires explicit operator action (toggle + confirm pill; CSRF/origin check
     enforced).
   - Appends a structured `worker.takeover.start` receipt (timestamp, worker ID,
     host, backend, operator reason) to the local audit log and milestone ledger.
   - **Auto-pauses `keel loop` actuation** on the worker's milestone/lane lease
     so automation never races human keystrokes.
   - Displays a high-contrast banner: **`Human Driving · Hand Back to Agent`**.
3. **Hand Back (`POST /api/workers/{worker_id}/handback`):**
   - Re-locks terminal stdin (`Watch Mode`), writes `worker.takeover.end`, and
     optionally accepts a one-line continuation instruction or resumes loop
     ticks.
4. **Lightweight Nudge:** Separate guarded action
   (`POST /api/workers/{worker_id}/nudge`, body
   `{"text": "…", "client_message_id": "…"}`) that types one prompt into the
   worker's session without entering full TTY takeover. Amended for issue 223:
   - Only the strict local operator session (loopback host, origin, cookie and
     `X-Keel-Token`) may nudge. A tailnet bearer token, a read-only server or
     an unauthenticated caller is refused, and a refusal writes no receipt.
   - `text` is trimmed, non-empty, at most 4,000 UTF-8 bytes, and contains no
     control character other than newline. It reaches the backend on stdin
     (`tmux load-buffer -` then a bracketed `paste-buffer`), never on a
     command line, locally or over plain SSH with no remote daemon.
   - `client_message_id` (1–128 of `A-Z a-z 0-9 - _ . :`) makes retries
     idempotent per worker: a repeat returns the recorded receipt and never
     sends again. Reusing it for different text is a `409`.
   - The receipt carries `message_id`, `worker_id`, `host`, `backend`,
     `transport` (`local` | `ssh`), `status`, `evidence`, `sent_utc`,
     `confirmed_utc` and an optional short `reason`. `delivered` needs
     `backend_ack` or `activity_match` (a later event carrying the
     `message_id`, or a new user event whose whole text equals the message).
     `sent` means the write succeeded (`write_only`). `failed` means nothing
     was written (`none`). `unknown` means the outcome cannot be established;
     `sent` and `unknown` become `delivered` only on positive evidence, which
     a retry with the same `client_message_id` checks. An event with another
     message ID cannot confirm delivery through matching text.
   - Each nudge appends a write-ahead `unknown` line and then its final
     receipt to `~/.keel/nudges/receipts.jsonl` (owner-only, bounded at
     4 MiB). The prompt is kept only as a SHA-256 digest of its
     whitespace-normalized text plus its byte length.
   - `/api/auth/session` lists `nudge_hosts` for the authenticated operator:
     hosts whose `session_backend` is `auto` or `tmux`. Studio shows Nudge only
     for those hosts.
5. **Work summaries in the Activity feed:** Consecutive tool, thought,
   status and error events between conversation events (`user`, assistant
   `output`) fold into one collapsed native `<details>` line,
   `{n} events · Worked for {duration}` (`1 event` when singular). The
   duration is omitted when any timestamp is missing or out of order. A run
   containing a failed result shows the word `error` and the failed glyph on
   its summary line. Expansion is kept per run while the dock is open and
   resets for another worker. The Conversation and Tools filters retain the
   shared worker detail behavior: matching events render unfolded.
6. **Structured decisions (amended for issue 222):** A decision item in
   `GET /api/decisions` may carry optional fields. Old clients ignore them.
   A card without them renders as before.
   - `priority`: `p0` (the work is stopped until a person answers, shown as
     **Urgent**), `p1` or `p2` (**Soon**), `p3` (**Can wait**). Without it,
     the word comes from `severity`.
   - `context`: a short plain-language paragraph. It replaces the derived
     `why` line on the card.
   - `recommendation`: `{option_id?, text}`. It marks at most one option.
     An `option_id` that names no option is dropped. Without options, `text`
     shows as quiet `Recommended: …` text.
   - `options`: at most six (keys A–F), unique by `id`, each
     `{id, label, detail?, kind, action_id?, action_params?, reply_text?}`.
     `kind: action` opens the existing Plan → Confirm path, so a cancelled
     plan sends nothing. `kind: reply` sends `reply_text` through the nudge
     sender (item 4). Studio offers reply options only when it can deliver
     to that worker's host.
   - `allow_free_text`: Studio shows one `Answer or details…` field only
     when this is `true` and reply delivery is available. An answer is
     trimmed, non-empty and at most 2,000 UTF-8 bytes. It is sent as a
     nudge and shows the nudge receipt states.
   - `worker_ref` `{host, worker_id}`, `about`, `evidence`
     `{derived_from, complete}` and `asked_utc` (normalized to UTC; an
     unparseable value is dropped).
   - Keel declares options only for decisions it owns. A pending MCP
     proposal offers Approve (recommended) and Dismiss at `p2`. A milestone
     loop that awaits a person is `p0`.
   - A worker in `needs_captain` becomes a `keel_worker` question
     (`worker:{host}:{pid}`, `p0`) when the cached roster is fresh and no
     other decision names that worker. Keel reads only the lifecycle state
     and the structured `current_action`. It never parses choices from
     terminal text, so the question sets `evidence.complete: false` and has
     no options. Partial evidence always removes options.
   - The queue sorts by priority (a missing priority ranks as `urgent` → `p0`,
     `warning` → `p1`, other → `p3`), then the oldest `asked_utc` (undated
     last), then `id`. The Overview banner, the rail badge, Decisions and the
     Worker Dock read one queue. An answer record
     `{decision_id, selected_option_id?, text?, later?, answered_utc,
     delivery?}` is shared by every card for that decision. An answer never
     resolves a decision; only an action receipt or the worker's own state
     does.
   - Keys A–F pick an option and Enter runs it while focus is in the card
     and not in a text field. Option rows are a `radiogroup`, `Recommended`
     is text, key hints are `aria-hidden` with `aria-keyshortcuts` on each
     row, and the receipt is `aria-live="polite"`.
   - The `keel_decisions` MCP projection adds only typed values: `priority`,
     `asked_utc`, `option_kinds`, `has_recommendation`, `allow_free_text`
     and `evidence` with allowlisted sources. It copies no decision text.

---

## 5. Performance, Memory, and Bounded-Buffer Budgets

| Surface / Hot Path | Latency Budget | Memory / Size Budget | Bound / Guard |
|---|---|---|---|
| Embedded UI bundle (gzip / brotli) | Initial paint `< 300ms` local | `<= 650 KiB` brotli total (terminal chunk lazy-loaded `<= 220 KiB` brotli) | Conformance test fails if budget exceeded |
| `keel ui` Rust server RSS (idle / 4 terminals attached) | Event fan-out `< 50ms` p95 | `<= 32 MiB` idle; `<= 96 MiB` with 4 active PTY streams | Max `8` concurrent WebSocket terminal proxies per server |
| Per-terminal PTY ring buffer (scrollback replay) | Keystroke echo `< 30ms` local, `< 120ms` tailnet p95 | `256 KiB` fixed ring buffer per attached pane | Drop oldest scrollback bytes; bounded outbound queue (`64` frames) with backpressure |
| Structured activity stream | Update `< 500ms` after transcript write | Max `200` retained events per open Worker Dock pane; `4 KiB` header + `64 KiB` tail read per probe | Hard cap per worker; no full-file transcript loads |

---

## 6. Verification and Conformance Gates

1. **Rust Offline Tests (`cargo test --locked`):**
   - Conformance check enforcing embedded brotli bundle budget, strict CSP
     headers, and zero private identifiers under `keel/`.
   - Unit tests for `SessionBackend` selection (`auto` resolution order) and
     Watch-Mode server-side stdin rejection.
   - Receipt + loop-pause integration test verifying `worker.takeover.start`
     blocks `keel loop tick` until `worker.takeover.end`.
2. **Frontend Tests (`vitest`, `tsc --noEmit`):**
   - `TerminalSurface` adapter tests verifying Watch Mode input lock, resize
     forwarding, and disconnect/reconnect recovery.
   - Command palette keyboard navigation and pinned multi-worker dock layout tests.
3. **Headless Visual Regression (Playwright):**
   - Capture `1440x900` screenshots in drafting-paper light and midnight-slate
     dark themes; assert `0` console errors, `0` uncaught exceptions, and `0px`
     unexpected overflow in Drift Matrix and Overview.

---

## 7. Implementation Slices

1. **Slice 1A — Frontend Scaffold & 5-Tab Studio Parity:** Set up `keel/ui-src/`,
   implement the 5-tab Operational Studio (`Overview` + toggleable Topology,
   `Workers`, `Drift`, `Catalog`, `Method`) with conformance bundle budget, and
   embed into the `keel` binary (retiring legacy vanilla `stage.js`).
2. **Slice 1B — Studio Dock, `⌘K` Palette, & SSE Push:** Add persistent Worker
   Dock (1–4 pinned splits), command palette, `@pierre/diffs` panel, and
   `/api/events` SSE stream.
3. **Slice 1C — `SessionBackend` (`herdr` + `tmux` + `rex`) & Proxy:** Implement
   Rust trait, SSH/Tailscale loopback proxy, and `/api/workers/{id}/terminal`.
4. **Slice 1D — Audited Takeover & Loop Pause:** Implement `takeover`,
   `handback`, `nudge` endpoints, receipt logging, and `keel loop` pause lock.


### PR 226/227 consolidation

The consolidation retains the shared `WorkerPane` introduced by PR 262.
`ActivityFeed` uses its existing `activityRuns` grouping and duration rules.
Conversation and Tools remain unfolded filters. Expansion persists across
polls, filters and view switches for the same worker. The renderer uses neutral
surfaces and hairlines, plain labels and 6px status dots instead of colored
row fills or label pills.

PR 237 already supplied the structured decision cards and shared nudge sender.
The backend now emits their field names through flattened `Structured` values.
The JSON serialization, UTC normalization, partial-evidence and MCP projection
tests in `decisions.rs` and `mcp.rs` verify that boundary. The fresh-roster test
in `ui.rs` covers worker questions without another live probe.

The nudge tests cover local and SSH receipts, idempotent replay after a crash,
input refusal, literal stdin delivery and message-ID correlation. The separate
nudge route replaces the old 501 stub. Worker-control tests still reject a
nudge on the takeover/handback handler; the operator-auth tests cover the new
route. Existing takeover and emergency-stop assertions remain unchanged.

`ActivityFeed.test.tsx` covers independent expansion and refresh persistence.
`activityRuns.test.ts` retains grouping, timestamps, duration and error coverage.
`UpliftPhase2.test.tsx` covers receipt states, retry IDs and worker changes.
`worker-dock-nudge.spec.ts`, `workers-detail.spec.ts` and
`workers-decision.spec.ts` cover keyboard behavior and both themes. The latter
two retain PR 262's detail and decision checks. PR 227's duplicate UI and contrast
fixture changes are excluded.
