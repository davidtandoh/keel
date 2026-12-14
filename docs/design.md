# Keel Studio design guide

Edit [Studio source](../ui-src/README.md) and rebuild the embedded assets.
The six workspaces are Floor, Flows, Matrix, Method, Projects and Workers.
Use the [bundle test](../tests/ui_bundle.rs) for current limits and the
[interaction criteria](specs/05-studio-and-delivery.md) for review.

Keep drafting-paper light and midnight-slate dark themes. Use depth and
lighting to group controls. Let motion explain a change. Pair every host
state with a readable label and a text alternative. Keep the decision queue
reachable on phones. A missing optional service needs a setup hint. Reserve
outage signals for a configured service that failed.

## Legacy console reference

The original design pack below records visual encodings and compatibility
assets. Its five-view layout, asset paths, budget and backlog apply to the
legacy console. Studio loads the compiled frontend.

## At a glance

- The console is static HTML, one stylesheet, and two scripts. The Rust binary
  embeds all of them. The console makes no external request.
- Direction C uses obsidian and daylight mineral palettes. Instrument pods,
  sheets, controls, and the floor HUD use soft curvature and layered elevation.
  Semantic states fill a surface. No decorative colour strip marks an edge.
- Motion shows a state change. Nothing loops, and the page uses no CPU at idle.
- The raw `assets/` budget is 300 KiB (307,200 bytes). The component test
  enforces the budget, script count, and Content Security Policy (CSP) rules.

The five views share a recessed pill tab tray. The factory selector narrows
projects, milestones, traces, and decisions when a project factory is declared.
Host headroom remains global. The live strip reports milestones and front-door
relay health. The Matrix opens fleet sync through Plan → Confirm. Trace sign-in
recovery uses the server's copyable `setup_hint`.

```text
ui.html ──loads──▶ stage.js   geometry: iso(), hosts, routes, stack, method diagrams
        └─loads──▶ ui.js      data: fetch, view models, selection, flat panels
ui.js ──calls──▶ stage.js ──writes──▶ SVG attributes and classes
ui.css ──owns──▶ every colour, transform, and transition
```

Takeaway: `ui.js` decides what is true, `stage.js` draws it, and `ui.css`
moves it.

## File roles

| File | Role |
| --- | --- |
| `assets/ui.html` | Page structure and the mount points for each view. |
| `assets/ui.css` | Tokens, layout, tonal faces, level classes, and all motion. |
| `assets/ui.js` | Fetches the API, builds view models, and renders the flat panels. |
| `assets/stage.js` | Isometric projection and all SVG diagrams. It holds no data. |
| `src/ui.rs` | Embeds and serves each asset with the Content Security Policy (CSP). |

`stage.js` loads before `ui.js`. `stage.js` reads the `ui.js` helpers only
inside functions, so the load order is safe.

## Proposed v6 direction: Quiet Keel Control Plane

**Status:** Proposed design prototype (pending review before editing `keel/ui-src/`). Live interactive specimen: `taste/keel-control-plane/index.html`.

This direction pairs an Apple-calm alabaster light mode and Codex / Claude Code flat charcoal dark mode with Keel's own isometric visuals, tactile motion, and agent-fleet readiness model.

### Shell & Information Architecture

- **Whisper header (42px, single hairline):** Left: `Keel / <View>` breadcrumb. Right: `⌘K` command search pill, `Refresh`, and `Dark / Light` toggle. No permanent multi-pod cockpit header.
- **Tinted monochrome left rail (~18% width / ~204px, collapsible on narrow screens):** Crisp 15px monochrome hairline icons and plain-English labels. No status dot on every row — right-side counts or alert dots appear **only when active or degraded**:
  - **WORKSPACE:** `Overview` (4-column readiness ribbon + Keel host cards), `Waiting` (amber count badge), `Floor 3D` (full-canvas interactive isometric fleet stage)
  - **INFRASTRUCTURE:** `Machines` (accounts, drift matrix, worktree hygiene, exploding 5-layer Factory Stack), `Network` (per-host ICMP/MTU/TLS/DNS/UDP probe cards), `Schedules` (Schedule Escapement)
  - **AGENTS:** `Workers` (live sessions + dock, active count badge), `Flows` (trace stories & session conduit), `Method` (Rule Projection Fan, Hook Gate Conveyor, skill heatmap)
  - **DELIVERY:** `Projects`, `CI & PRs` (right-side red dot only when CI is failing)
- **Preserved Keel visuals & motion:** The 3D isometric Fleet Floor (with 700ms single-pass OTel trace pulses), 5-layer exploding Factory Stack (30ms stagger over 300ms), Schedule Escapement, Rule Projection Fan, and Hook Gate Conveyor are all retained in full — re-skinned to the v6 warm stone / flat charcoal tokens so they breathe as precision hardware blueprints instead of competing with header chrome.

### Light & Dark Tokens (v6 target)

| Role | Light (Apple / Claude stone) | Dark (Codex / Claude charcoal) | Use |
| --- | --- | --- | --- |
| Canvas ground | `#f8f7f4` | `#111113` | Main workspace background and header |
| Tinted rail | `#f2f0ea` | `#141417` | Left navigation rail |
| Card surface | `#ffffff` | `#18181b` | Flat cards and readiness ribbon (zero drop shadows) |
| Active / hover well | `#eae7df` | `#222226` | Hover fills, muted count pills, bar tracks |
| Hairline | `#e4e1d8` | `rgba(255, 255, 255, 0.08)` | 1px dividers, card borders, button borders |
| Primary ink | `#191816` | `#eceae6` | View titles, card names, active nav, metric values |
| Secondary / muted ink | `#575550` / `#7c7973` | `#a1a1aa` / `#989691` | Normal bars, nav labels, monospace eyebrows |
| Blueprint accent | `#1f4e9c` | `#6ea0f5` | Control-plane routes, active focus rings, links |
| Warm accent | `#c15f3c` | `#e0825f` | Claude-inspired active craft highlight |
| Healthy / OTel trace | `#1b7f4b` | `#34c759` | Admitting governor, direct mesh, OTel pulse |
| Warn / pressure | `#a66208` | `#d99b26` | Headroom `>= 78%`, waiting count badges |
| Critical / hold | `#c4322b` | `#f05438` | Headroom `>= 92%`, governor hold, failing probes |

### Typography, Thresholds & Motion

- **System sans** (`-apple-system, BlinkMacSystemFont, system-ui, sans-serif`): `500` at `26/32` (`-0.025em`) for view titles, `500` at `15/20` (`-0.01em`) for cards, `400` at `13–13.5px` for nav and controls.
- **System mono** (`ui-monospace, Menlo, Consolas, monospace`, `tabular-nums`): `500` at `10–11px` (`+0.08em`, uppercase) for group labels and stat keys; `400–500` at `12–18px` for readiness stats, telemetry, paths, and timestamps. Zero external font requests (CSP preserved).
- **Motion:** Preserves Keel's exact motion contract — `160ms` `scale(0.97)` press, `140ms` fill-only hover, `200ms` level/route transitions (`--ease-out: cubic-bezier(0.23, 1, 0.32, 1)`), `300ms` staggered 5-plate stack explode (`30ms` per layer), `700ms` single-pass trace pulse on observed updates, zero idle animation, and `prefers-reduced-motion` strips movement.

---

## Current state (v5 studio)

## Tokens

| Token | Use |
| --- | --- |
| `--paper`, `--paper-2`, `--paper-3`, `--card`, `--raised` | Page, inset, and raised surfaces. |
| `--ink`, `--ink-muted`, `--rule` | Text, secondary text, and borders. |
| `--accent`, `--accent-tint` | Selection, focus, and the control plane. |
| `--status-good`, `--status-warn`, `--status-bad` | Health tones. Always paired with a word. |
| `--layer-*`, `--layer-*-tint` | The five factory layers. |
| `--face-top`, `--face-left`, `--face-right` | The three tonal faces of an isometric object. |
| `--ease-out` | `cubic-bezier(0.23, 1, 0.32, 1)`. The default easing. |
| `--ease-in-out` | `cubic-bezier(0.77, 0, 0.175, 1)`. For movement that stays on screen. |
| `--press` | 160ms. Press feedback and opacity changes. |
| `--move` | 200ms. Levels, outlines, and route emphasis. |

Light and dark themes define the same tokens. Fonts are system fonts, because
the CSP has no `font-src`.

## Isometric grammar

`iso(x, y, z)` in `stage.js` is the only projection. It maps world units to
screen points at a fixed angle. Each object is a prism with three faces in the
three face tones. The 3D floor adds soft key light, hemisphere bounce, a
Fresnel rim, a grounded selection halo, and quiet architectural edges.

### Hosts

The host profile sets the shape. A role is an attachment, because a role can
move to another host with a one-line manifest edit.

| Thing | Shape | Word label |
| --- | --- | --- |
| Profile `laptop` | Open clamshell: thin base and tilted screen | Profile name |
| Profile `station` | Low rounded slab | Profile name |
| Profile `linux-worker` | Upright tower | Profile name |
| No profile | Plain block | "No profile" |
| Role: control plane | Deck plate under the host, with three route ports | "Control Plane" |
| Role: trace store | Stacked-disc cylinder beside the host | "Trace Store", then engine and retention cap |
| Role: trace exporter | Outbox tray on the host edge | "Trace Exporter" |

Lanes run from front to back: workstations, then the control plane and
stations, then workers.

### Telemetry

Each measure has one encoding, and the number is always printed.

| Measure | Encoding | Threshold cue |
| --- | --- | --- |
| RAM | Fill level on the chassis front face | Tone and the words "RAM high" or "RAM RED" |
| Swap | Reservoir beside the chassis | Tick at the RED limit, and the words "Swap RED" |
| Disk free | Thickness of the plinth under the host | The words "Below floor" or "Disk RED" |

Levels use 21 classes, `lvl-0` to `lvl-20`, in 5% steps. Each class sets the
`--lvl` custom property, and the stylesheet applies the scale. This keeps the
scripts free of inline style.

In the host inspector, every bar fills towards its RED limit. A full bar means
that the limit is reached. The tones use the same thresholds as the governor.

### Flows

| Flow | Line | Direction |
| --- | --- | --- |
| Control plane | Double solid line, accent | Clients to the control plane host |
| SSH execution | Thin solid line, square end cap | From the console host to the hosts it reaches, one way |
| OpenTelemetry (OTel) traces | Dashed line, observation teal | Exporter to `tracing.primary_host` |

Every route has a word label. Colour is never the only cue.

### Pressure

- GREEN changes nothing.
- YELLOW gives the host pad a warn outline and a word label.
- RED gives the host pad a bad outline, a stop bar on the pad, and the words
  "Dispatch paused". An inbound SSH route ends in a stop bar and carries the
  same words. A route with a RED or offline end does not pulse.

### Factory stack

Five plates in this order: Knowledge, Delivery, Guardrails, Observation,
Visibility. A tile on a plate is one component.

| Tile | Meaning |
| --- | --- |
| Solid | Configured |
| Outlined | Contract |
| Dotted footprint | Disabled |

One button explodes or collapses the stack. Tiles are selectable only when the
stack is exploded. A tile opens the same component inspector as the card grid.

### Method diagrams

The method diagrams are flat. The projection fan shows `core.md` and each
harness, with the edge label "In sync", "Drifted", "Local only", or "Missing".
The hook conveyor has four stations. A gate is a guard, which can block with
exit 2. A side tap is an advisor, which cannot stop the line. The skill shelves
show Active, Review Needed, and Dormant counts with the most-used skills.

## Motion rules

| Rule | Value |
| --- | --- |
| Button press | `scale(0.97)` over 160ms on `:active`. |
| Levels and outlines | 200ms with `--ease-out`. |
| Route emphasis on selection | Unrelated routes go to 40% opacity over 200ms. |
| Stack explode | 30ms stagger across five plates. The last plate finishes at 300ms. |
| Trace pulse | One 700ms pass along the route, once per observed change. |
| View tabs, filters, search | No animation. |
| Hover | Colour or outline only, inside `@media (hover: hover) and (pointer: fine)`. |
| Reduced motion | Movement is removed. Colour and opacity changes stay. |

State changes use CSS transitions, so a change in mid-flight retargets. The
trace pulse is the one keyframe animation. It runs once and animates
`stroke-dashoffset`, because the inline-style ban rules out a transform along
a path.

A trace route pulses when a refresh returns changed measurements from the
exporting host. The pulse shows a fresh observation. It does not show trace
volume, because the API does not report trace counts yet.

The fleet stage is keyed. A refresh updates each host and route in place, so
focus and transitions survive. Do not rebuild the stage with `replaceChildren`.

## Accessibility

- Each host and each stack tile is a focusable button. `Tab` moves between
  them, and `Enter` or `Space` selects.
- Focus shows as a dashed accent outline on the host pad.
- The reading path below the stage lists every route and every host in text.
- The card grid below the stack and the tables in the method view carry the
  same data as the diagrams.

## Budgets

| Budget | Limit |
| --- | --- |
| All files in `assets/` | 120 KiB raw in total |
| Idle animation | None. No `infinite`, no `requestAnimationFrame`, no canvas |
| CSP | `default-src 'none'; script-src 'self'; style-src 'self'`, unchanged |
| Scripts | No `innerHTML`, `insertAdjacentHTML`, `.style.`, or `getContext` |
| Stylesheet | No `transition: all`, bare `ease-in`, or `scale(0)` |
| Identifiers | No personal host, tailnet, user, or client name in any asset |

## Legacy backlog

These parts of the visual plan need API fields that do not exist yet:

- Live polling and the offline spool state on the exporter tray.
- A trace pulse that follows the real trace count.
- Allowed and blocked hook counts on the conveyor.
