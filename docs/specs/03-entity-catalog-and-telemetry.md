# Spec 03: Two-Tier Entity Catalog and Fleet-Wide Telemetry

- **Status:** Draft — Ready for Review
- **Date:** 2026-12-05
- **Decision records:** ADR-0003
- **Terms:** `Entity catalog`

---

## 1. Problem and Goals

Three concrete visibility gaps remain in `keel ui`:

1. **Unlinked Repository Inventory:** `catalog.rs` parses `catalog-info.yaml`,
   but `47 of 48` repositories currently show `Unlinked` because no repo-local
   manifests exist and no estate-level override exists for forks or scratch
   checkouts (which should not be dirtied with extra files).
2. **Local-Only Skill Telemetry:** Skill usage is read only from the host
   running `keel ui`. Skills invoked on remote fleet hosts appear `Dormant`, and
   skills with `0` observed invocations are conflated with previously active
   skills that went quiet.
3. **Partial GitHub Actions Visibility:** When the local `gh` token lacks `user`
   billing scope, `GET /api/ci` reports `Billing scope unavailable` and leaves
   `recent_runs` empty instead of still surfacing live workflow runs.

This specification closes all three gaps generically via typed configuration.

### Non-Goals

- Importing or exposing third-party catalog brand names in Keel UI copy.
- Provisioning or managing self-hosted GitHub Actions runners (staying on
  GitHub-hosted runners).

---

## 2. Two-Tier Entity Catalog (`keel catalog`)

### 2.1 Resolution Order

For every discovered repository, Keel resolves catalog metadata in strict order:

1. **Repo-local `catalog-info.yaml`** (authoritative for first-party owned
   repositories): standard entity fields (`metadata.name`, `metadata.description`,
   `metadata.tags`, `spec.type`, `spec.lifecycle`, `spec.owner`, `spec.system`,
   `spec.dependsOn`, plus optional `metadata.annotations["keel.dev/ai-dlc"]`).
2. **Estate-level catalog registry (`estate/catalog/*.yaml` or `catalog.overrides`
   in `fleet-v2.yaml`):** authoritative for **forks, upstream clones, and
   scratch/demo checkouts** without committing extra files into third-party
   trees. Supports glob or repo-name matching and explicit lifecycle classes:
   `production | experimental | fork | reference | scratch | archived`.
3. **Unlinked fallback:** Only repos matching neither tier appear as `Unlinked`
   with a one-click copyable `keel catalog init` command.

### 2.2 Dry-Run-First `keel catalog init`

```sh
keel catalog init --repo <path> [--system <name>] [--lifecycle <state>] [--dry-run | --apply]
keel catalog audit --config <fleet-v2.yaml> [--json]
```

- Infers `metadata.name`, primary language/stack (`Cargo.toml`, `package.json`,
  `pyproject.toml`, `go.mod`), `git remote` upstream vs fork status, and
  existing CI workflows automatically.
- Defaults to `--dry-run`, printing the exact proposed `catalog-info.yaml` (for
  first-party repos) or estate override stanza (automatically recommended when
  an `upstream` remote is detected so forks stay clean!).
- `keel catalog audit` validates descriptors for repositories and context
  hubs declared in fleet factories. It reads overrides from `estate/catalog`
  beside the fleet manifest, reports coverage, and exits with an error when
  a `dependsOn` reference cannot be resolved.
- For a fork, use `--apply --estate-destination <path>` to write the previewed
  override outside the checkout.

### 2.3 `4 Catalog` Studio Grouping

- Group projects by **`system`** first, showing active lifecycles (`production`,
  `experimental`, `fork`) by default.
- Collapse `scratch`, `reference`, and `archived` repositories behind a compact
  filter pill so real products stay prominent.

---

## 3. Cross-Host Skill Telemetry and Honest Dormancy

### 3.1 Configurable Dormancy Policy

Extend `method` in `fleet-v2.yaml`:

```yaml
method:
  playbooks_path: "~/workspace/playbooks"
  telemetry:
    dormant_after_days: 30     # configurable; default 30
    cross_host: true           # aggregate across all configured hosts
    include_mlflow_tags: true  # merge agent.kit.skill tags from tracing
```

### 3.2 Honest Four-State Skill Lifecycle

Split the collapsed `dormant` state into four unambiguous states:

| State | Rule | Meaning |
|---|---|---|
| `review_needed` | `friction_count > 0` or open backpass review flag | Needs operator inspection regardless of recency |
| `active` | `invocations_window > 0` within `dormant_after_days` on **any** host | Actively used across the fleet |
| `dormant` | `invocations_total > 0` AND `invocations_window == 0` | Previously used, quiet for `> dormant_after_days` |
| `unused` | `invocations_total == 0` across all observed hosts/sources | Installed but never observed in sampled history |

### 3.3 Lightweight Cross-Host Aggregation

- Add `keel method telemetry --local --json` emitting a compact per-host skill
  usage map (`skill -> { count_7d, count_window, count_total, last_utc, harnesses, friction }`).
- On `keel ui` / `keel method` refresh, `keel` queries remote hosts in parallel
  via `keel method telemetry --local --json` over SSH (bounded timeout + cached
  TTL) and optionally merges `agent.kit.skill` counts from MLflow 3.x traces.
- Deduplicate counts by `(session_id, skill, timestamp_bucket)` so traces and
  local transcripts never double-count the same invocation.

---

## 4. Live GitHub Actions CI Billing and Fallback

### 4.1 Read-Only Billing Credential Path

Extend `ci_budget` in `fleet-v2.yaml`:

```yaml
ci_budget:
  monthly_included_minutes: 2000
  warn_pct: 70
  red_pct: 90
  billing_token_ref: "keychain:keel-gh-billing"   # or env:KEEL_GH_BILLING_TOKEN
  watched_repos: []                                # empty = derive from catalog
```

- Provide `keel ci auth init --dry-run | --apply` to guide storing a narrow
  read-only PAT (`user` billing + `actions:read`) in the OS keychain without
  widening the default `gh` CLI token.
- Never print token material in logs, receipts, or API responses.

### 4.2 Decoupled `recent_runs` Probe

- Decouple workflow-run fetching (`GET /repos/{owner}/{repo}/actions/runs`)
  from billing-endpoint fetching (`GET /users/{user}/settings/billing/actions`).
- When billing scope is unavailable, `probe_source` reports
  `runs_only_no_billing_scope` and **still populates `recent_runs`, failing
  workflows, and estimated runtime minutes** alongside a copyable
  `keel ci auth init` setup hint.

---

## 5. Performance, Memory, and Bounded-Buffer Budgets

| Surface / Hot Path | Latency Budget | Memory / Size Budget | Bound / Guard |
|---|---|---|---|
| Two-tier catalog scan (`<= 100` repos) | `< 150ms` local | `<= 4 MiB` parsed entities | Max `64 KiB` per `catalog-info.yaml`; bounded directory depth `<= 2` |
| Cross-host skill telemetry merge (`3..=10` hosts) | `< 1.5s` cold; `< 10ms` cached (`60s` TTL) | `<= 2 MiB` per host JSON payload | Per-host SSH timeout `5s`; degrade cleanly with stale badge if a host is offline |
| GitHub Actions CI probe (`recent_runs` + billing) | `< 2.0s` cold; `< 10ms` cached (`120s` TTL) | Max `50` recent runs retained across watched repos | Hard HTTP response cap `512 KiB`; `ETag` conditional requests to protect API rate limits |

---

## 6. Verification and Conformance Gates

1. **Catalog Unit & Integration Tests (`cargo test --locked`):**
   - Precedence tests verifying repo-local `catalog-info.yaml` > estate override
     > `Unlinked`.
   - Fork detection test ensuring `keel catalog init` recommends an estate
     override rather than modifying a forked checkout.
   - `keel catalog audit` test catching broken `dependsOn` references.
2. **Skill Telemetry Tests:**
   - Pure merge tests verifying 4-state classification (`review_needed`, `active`,
     `dormant`, `unused`), configurable `dormant_after_days`, cross-host
     deduplication, and graceful degradation when one host is unreachable.
3. **CI Probe Tests:**
   - Offline HTTP fixture tests verifying `recent_runs` still populates when
     billing returns `403`, and verifying zero token leakage in JSON/stderr.

---

## 7. Implementation Slices

1. **Slice 3A — Two-Tier Catalog & `keel catalog init/audit`:** Add estate
   override parsing, `catalog init` (dry-run-first), `catalog audit`, and
   `4 Catalog` system/lifecycle grouping.
2. **Slice 3B — Cross-Host Skill Telemetry:** Add `keel method telemetry --local`,
   parallel SSH merge, MLflow tag merge, `dormant_after_days`, and `unused` vs
   `dormant` UI badges.
3. **Slice 3C — Live CI Billing Auth & `recent_runs` Decoupling:** Add
   `billing_token_ref`, `keel ci auth init`, decoupled `recent_runs` probe, and
   `ETag` caching.
