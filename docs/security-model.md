# Keel security model

Keel reads a private fleet manifest, runs read-only probes, and reports results
to the operator. Explicit apply commands can also write local state and
launch bounded jobs. The manifest is untrusted input. The operator supplies the
local tools on PATH, the SSH configuration and known host keys, and the
remote accounts that run the probes.

- **Manifest admission.** Keel opens a regular manifest file and rejects a
  symlink at the file itself. The descriptor read is capped at 1 MiB plus one
  byte. A YAML preflight limits nesting to 32 levels and parsing to 32,768
  events. It rejects anchors, aliases, tags, merge keys, shell interpolation,
  path traversal segments, and control characters. The closed schema rejects
  duplicate mapping keys and unknown fields. JSON failures identify the
  violated rule or input location without quoting rejected keys or values.
- **SSH.** Keel accepts an ASCII alias or `user@host` from a restricted
  character set and validates it before invocation. The SSH client receives
  `--` before the destination and a single remote command with each argument
  shell-quoted. Probes require an existing trusted host key and use
  noninteractive authentication.
- **Inspection.** Codex configuration reads stop after 1 MiB plus one byte.
  Probes cap stdout at 4 MiB and use explicit timeouts. Worktree inspection
  skips symlinked managed paths below the host's home directory and rejects
  traversal in reported paths. Codex inspection reports a separate error for
  symlinked configuration paths. These path checks assume the operator
  controls the filesystem during inspection.
- **Method discovery.** Keel checks local method paths and their ancestors
  before reading and refuses symlinked files and directories. Inventory
  scans cap directory entries and file sizes. Skill telemetry samples up to
  2 MiB per file and at most 16 receipt or report files per directory. The
  console receives install metadata, headings, aggregate counters, and
  structured review flags. History prompt text, receipt notes, and hook
  command arguments stay outside the responses.
- **Provider quota.** Keel runs the operator's quota adapter, named by `KEEL_QUOTA_CMD`, with a four-second
  deadline. It disables credential refresh and blocks writes to the quota
  cache and temporary helper paths. Output contains known provider
  identifiers, structured status, and Keel's own recovery hints. Raw probe text and account fields stay
  outside the response.
- **Fleet sync.** The default command previews every declared host and
  profile. Apply checks each host before making changes. The host script
  refuses linked profile and marker paths. It creates profile directories
  with mode 0700 and Spotlight markers as regular files. Only the declared
  Claude rules installer can update instructions. Sign-in remains a human
  action. Keel writes an atomic receipt after a successful apply.
- **Front-door health.** Keel queries only aggregate outbox counts and a
  timestamp from the configured relay host. It rejects linked state paths,
  reads SQLite in immutable read-only mode, and does not select packet text,
  webhooks, or credentials. The UI caches the report for 15 seconds.
- **Voice broker.** Voice is disabled unless `keel ui --enable-voice` is set.
  The session route uses the action mutation guard and is unavailable under
  `--read-only`. The provider key stays in server memory and enters curl
  through standard input. The browser receives only the SDP answer, the
  three permitted tool names, and the visual confirmation requirement.
  Voice cannot confirm an action plan.
- **MLflow reader.** Keel accepts Basic Auth from environment variables or a
  private regular JSON credentials file. The file and its parent path must
  not be symlinks. Group or world read permissions reject the file. Keel
  passes the credentials to `curl` through standard input, not arguments.
- **Milestone execution.** The loop ledger and lease serialize local effects.
  A separate build worktree contains candidate commits. The milestone
  worktree follows only commits that pass the locked-path and configured
  preservation gate, then receive an acceptance event in the opposite-provider
  quality-assurance phase. Gate
  evidence and frozen findings have bounded private storage. The executor
  never changes `main`.
- **Auto-routing.** A pure scorer admits only fresh signed-in accounts above
  the quota floor and inside declared account boundaries. Unreachable hosts
  and RED hosts are ineligible. Factory preferences apply after admission.
  Remote dispatch uses a validated SSH identity and noninteractive host-key
  checks.
- **Factory scope.** Only the fleet manifest grants repository scope. A scoped
  milestone records an exact repository root after Keel checks paths for
  symlinks and verifies that Git uses metadata in that checkout. Hub manifests
  are bounded, read-only inspection data. Repo status suppresses optional Git
  locks and skips dirty checks if Git detects executable content filters.
  The scope check guards Keel's choice of checkout. Configured gate commands
  execute under the operator's normal OS permissions.
- **Deploy verification.** The verifier makes one bounded GET with a five-second
  limit. It accepts HTTPS or loopback HTTP and checks both the status and
  expected content. It does not deploy or follow redirects.
- **Disclosure.** Probe stderr is discarded, except that `ssh -V` parses only a
  bounded `OpenSSH_*` token from the first line. Successful diagnostic reports
  can include private hostnames and file paths. Keep them within the fleet's
  operating boundary. The public source tree is tested for private identifiers
  and credential markers.
- **Fleet privilege boundary.** Consistent user-tool paths (`~/.local/bin`,
  `/usr/local/bin`) do not weaken host security when paired with segregated
  privilege: run agents under an unprivileged worker account with zero general
  `sudo` (only narrow SHA-pinned wrappers), keep admin accounts interactive,
  use tailnet-only SSH with `ForwardAgent no`, and maintain a one-way trust
  graph (workstations and control plane connect to workers; workers never hold
  keys back to workstations or the control plane).
- **Conformance.** The offline suite exercises manifest rejection, SSH
  argument boundaries, bounded reads, and diagnostic disclosure. It checks
  a 500 ms debug startup budget for schema and governor status and a maximum
  of ten direct dependencies.
- **Tool drift.** Component sync uses status probes to propose upgrade
  commands. Sync apply writes a local receipt. Package commands use a fixed
  allowlist. The existing upgrade command controls fleet rollout.
- **State backup.** Backup checks the database and destination path for
  symlinks. It runs SQLite read-only against the source and writes to an
  exclusive private directory. Keel publishes the snapshot and latest
  receipt after the snapshot digest succeeds. Git probes use the local
  upstream ref with optional locks and the filesystem monitor disabled.
  The operator controls the filesystem during backup.
