# Keel Studio frontend

React builds into `../ui-dist/`. Rust includes the generated asset table and
serves raw, brotli and gzip variants without a Node.js runtime. Legacy asset
URLs remain available for existing conformance contracts. Studio does not load
the legacy scripts. The bundle budget includes these retained assets. Rebuild after
changing frontend source; commit both source and production assets.

```text
Fleet API ─► console/store ─► instrument strip + workspace bar
                  │
                  ├─► nine workspaces ─► stage engine (WebGL, canvas, SVG)
                  ├─► inspector drawer ─► Plan / Confirm
                  ├─► Overview ─► milestones and worker activity
                  └─► WorkerDock chips ─► Workers detail ─► WorkerPane
```

The evidence store feeds shared surfaces. Views load optional details
through the bounded API client. **Machines → Fleet freshness** reads
`GET /api/fleet-freshness` on open and refresh. It shows recorded checks
across all workers, independent of live roster filters. See the
[export contract](../docs/specs/09-fleet-freshness.md) for limits.

On other pages, each pinned worker opens its detail on Workers. The dock
and detail share `WorkerPane`. A pinned pane stays mounted across page changes
so it can report a pending nudge and clear the mark after acknowledgement.
Workers also offers milestones under ⋯ when the selected factory has any.
Open **Details → Continue in your terminal** to copy a resume command.

Studio reads existing API contracts. The dock opens read-only. Terminal
input requires local consent and a server `mode_change` grant. Disconnects
revoke consent. Takeover and handback POSTs require the existing CSRF session.
A backend without takeover support returns an error and keeps input locked.
The session backend owns worker identifiers, audit receipts and loop pause.
Until it supplies an ID, the UI uses the existing roster's `host:pid` identity.

`/api/events` broadcasts observed snapshot changes to at most two subscribers.
It uses condition-variable notification, a 15-second disconnect heartbeat,
and a 60-second connection lease. EventSource reconnects after a lease ends.
It does not independently probe hosts: Refresh fetches new evidence through
existing API cache policy. Worker transcript refresh uses the existing activity
endpoint. Continuous backend transcript/PTY production belongs to the session
backend slice.

## Build and verify

Set `KEEL_PW_PORT` to run Playwright and Vite on a different port (default 4173).

1. Run `pnpm install`.
2. Run `pnpm run typecheck` and `pnpm test -- --run`.
3. Run `pnpm run format` and `pnpm run lint`.
4. Run `pnpm run build`.
5. Run `pnpm run test:visual` with a Playwright Chromium installation.
   The spec asserts structure and behaviour; it keeps no pixel baselines.
6. Run the Rust gate from `keel/`.

The existing Rust public-source test traverses all directories except `target`.
Move `ui-src/node_modules` outside `keel/` for that gate, then restore it.
Do not commit dependencies or browser test output.

## Budgets and rendering

Spec 01 owns budgets: 650 KiB total brotli; 220 KiB terminal chunk. The build
compresses actual bytes and rejects oversize output. Rust tests check the
committed compressed files. The terminal is a dynamic import. Unified diffs
use a small typed renderer to avoid shipping syntax grammars; it preserves
headers, additions and removals and caps output at 256 KiB / 2,000 lines.
Activity retains at most 200 events per pane. API bodies are capped at 2 MiB.
Terminal pending output and socket writes are bounded at 256 KiB; overflow
closes the connection. At most four pinned panes render at once.

Spec 01 supplies theme and geometry tokens. The command palette uses a native
modal dialog. Guarded action dialogs and dock tabs use Radix. CSS and scripts remain external
under the strict offline CSP. The xterm adapter uses its DOM renderer; WebGL
is deferred because the persistent split dock fits the simpler renderer.
The terminal document adapter converts generated xterm rules to constructable
stylesheets before insertion. The browser gate checks real terminal output
under the exact CSP, without changing global DOM prototypes.

Browser performance and server RSS targets need production backend profiling;
bundle size alone does not prove latency or memory targets.

## Console map

| Part           | File                                      | Job                                                         |
| -------------- | ----------------------------------------- | ----------------------------------------------------------- |
| Evidence store | `src/console/store.tsx`                   | Loads the sources the open view needs; shares `useConsole`  |
| View models    | `src/console/model.ts`                    | Pure functions from API payloads to drawable models         |
| Inspectors     | `src/console/inspectors.tsx`              | Drawer content for hosts, providers, traces, jobs and plans |
| Stage engine   | `src/stage/stageEngine.ts`                | Typed port of the v4 stage: fleet floor and every mechanism |
| Shell          | `src/App.tsx`, `src/components/Strip.tsx` | Strip, workspace bar, drawer, palette, shortcuts            |
| Workspaces     | `src/views/*.tsx`                         | Overview, Workers, Decisions and six secondary workspaces   |

The stage engine builds nodes with `createElementNS`, Canvas and WebGL only.
React mounts each mechanism through a ref and destroys it on unmount. One
motion clock drives all animation; it stops for reduced motion and for a hidden
page, and still paints one frame so data changes stay visible.

Keys `1` to `9` open the workspaces, and `#/<view>` links open one directly.
`R` refreshes, `⌘K` or `/` opens search, and `Esc` closes the drawer.
Press `?` to see the Workers shortcuts. Fields keep their own keys.

On Workers, `/` focuses the active filter. Machine and Harness limit the
worker counts. Failed scans stay visible under All and do not count as workers.
Use `j` and `k` to move through visible rows. Use `n` and `N` to cycle through
Needs you in either direction. Both wrap at the ends. Below 1100 px, press
`Enter` to open the full-width detail. In the detail, `R` focuses Nudge when
available, `T` opens the confirmation dialog, and `Esc` returns to the row.

The console opens in the dark theme; the choice
persists in local storage. `src/styles.css` imports the modules in cascade order:
`tokens.css`, `base.css`, `chrome.css`, `stage.css`, the modules in `styles/views/`,
then `motion.css`. Keep the shared drawer and narrow-screen grids in
`views/layout.css` after Network and before the Tracing story rules.
Edit `tokens.css` for both themes, including the six-digit colours read by WebGL.

The Floor opens as a flat map in `src/views/FloorMap.tsx`: one card per machine
and one wire per connection. **3D** mounts the WebGL stage and **Map** destroys
it. The choice persists in `keel.floor.view`. Both views share one **Layers**
menu, which also serves as the colour key.

`RunAction` in `src/components/RunAction.tsx` takes a label and a copyable
command. Pass an `action` and optional `params` to open the plan drawer.
Pass a `source` to refresh tracing, housekeeping, method, experiment,
coordinator, advisor, project, account or fleet status evidence. For two
sources, pass a pair. Studio reloads the cache after all checks succeed. For a
selected item, pass `hasResult` to show **Updated.** only when both the refresh
response and the displayed report contain the item.
Pass `onOpen` to open a guided flow that ends in its own plan.
The command stays under **Show command**.

Every guarded action opens a dry-run plan first. Nothing runs before an
explicit confirm, and the server decides whether writes are allowed.

## Progressive disclosure and lazy sources

The Day-0 rail lists Overview, Workers and Decisions. **Show all views**
lists every workspace and persists the choice in `keel.views.all`. Without a
stored choice, the full rail unlocks when loaded evidence shows more than one
host, experiment receipts, factories, accounts or Method data. The open view
always stays listed.

`useResource(null)` fetches nothing and keeps the last settled data.
`activeSources` in the store decides what loads: the core sources (shell,
status, workers, decisions, control, auth session and jobs), the open
view's sources, and the rail health sources when every view is listed. The
first Overview mount makes eight requests.

**Take control** records a takeover lease through the existing POST.
**Hand back** releases it. The dialog's Task ID identifies the milestone.
The server answers `terminal_transport: "cli_only"` with `write_enabled:
false`, so Studio shows a copyable attach command and never claims a browser
shell. A backend `resume_command` wins over the generated command.
