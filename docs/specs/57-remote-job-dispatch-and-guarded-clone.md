# Spec 57: Remote `job.dispatch`, Guarded Clone and Live Placement

- **Linked ADR:** ADR-0058
- **Status:** Approved (2026-12-23, Phase 0 addendum for Spec 54)
- **Related:** [Spec 54](54-launch-anywhere-tag-routing-and-clone-hints.md)

## Goal

Define the remote `job.dispatch` contract required as Phase 0 of Spec 54,
together with the security boundaries for Phase 2 (remote repository scanning
and guarded clone) and Phase 3 (live **Anywhere** and **With a tag** placement
in `actions.rs` and Studio).

## Schema contract

`job.dispatch` keeps `agent`, `cwd` and `prompt`, and adds optional `host`,
`repo` and `placement`:

```json
{
  "agent": "codex",
  "prompt": "Fix the failing date test",
  "repo": "https://git.example.com/acme/payments-api.git",
  "placement": { "strategy": "auto", "tags": ["linux", "gpu"] }
}
```

Rules:

- `deny_unknown_fields` / `additionalProperties: false`. Clients cannot send
  clone paths, temporary directories or claimed health states.
- `host` and `placement` are mutually exclusive.
- `placement.strategy` must be `"auto"`.
- `repo` is normalized with `placement::normalize_remote_url` and checked with
  `local_file::reject_secrets`. Credentials, queries and fragments are stripped
  before storage, display, logs or receipts.
- Legacy local calls supplying `agent`, `cwd` and `prompt` without `host`,
  `repo` or `placement` remain valid.

## Security boundaries

1. **Workspace-root containment.** Every clone target is computed as
   `<root>/<safe_folder_name>` where `<root>` passes
   `workspace_roots::valid_root_entry` and `<safe_folder_name>` is a single
   component without `/`, `\`, `.`, `..`, whitespace, control characters or a
   leading `-`.
2. **Argv safety and no shell interpolation.** Git clone arguments are built as
   an explicit argv slice with `--` separators, `-c core.hooksPath=/dev/null`,
   `-c core.symlinks=false` and `--no-recurse-submodules`. OpenSSH arguments
   use `BatchMode=yes`, `StrictHostKeyChecking=yes`, `ForwardAgent=no`,
   `ClearAllForwardings=yes`, `PermitLocalCommand=no`, `UpdateHostKeys=no`,
   `ControlPath=none`, `ProxyCommand=none`, `ProxyJump=none`,
   `RemoteCommand=none`, `-T` and `--`.
3. **Explicit confirmation before remote clone.** No clone runs during
   preview or plan creation. The plan preview discloses the target host,
   credential-free remote URL, exact target path and default-branch notice.
4. **Honest refusal on unavailable probes.** A failed, timed-out, unreachable
   or truncated scan (over 64 repositories) reports `not_checked` or
   `unreachable`. It never reports absence and never shows a clone hint.
5. **No overwrite and isolated temp cleanup.** Clones write into a unique
   temporary folder under the validated root, verify the cloned remote
   identity, and atomically move to the final path only if absent. Existing
   directories and symlinks fail with `clone_path_taken`. On clone failure,
   only the created temporary folder is removed and no worker starts.
6. **Two-phase admission.** Admission runs before cloning and again after
   cloning completes. If the second check fails, the completed clone remains,
   no worker starts and the receipt records the clone path.
7. **Pinned confirm.** Confirm checks stop state, expiry, config digest and
   re-probes only the planned host. It never switches to another machine.

## Testability

`keel::remote_dispatch::RemoteTransport` abstracts host probing, repository
scanning, guarded cloning and admission checks so offline tests cover every
branch without live SSH.

## Acceptance criteria

1. `validate_clone_url` rejects secrets, local paths, `file://`, whitespace,
   control characters and leading `-`, and strips credentials/queries/fragments.
2. `resolve_clone_target` enforces strict containment under `workspace_roots`.
3. Argv builders produce safe, injection-free `git` and `ssh` argv vectors.
4. Scans failing, timing out or hitting the 64-repo cap return `not_checked`
   and block planning.
5. Guarded clone refuses before Confirm, refuses `clone_path_taken`, cleans up
   only its temp directory on failure, and enforces second admission (AC-11).
6. Placement plan/confirm pins one host, refuses with full exclusion reasons
   when none qualifies, and refuses without fallback when the planned host
   turns ineligible at Confirm (AC-12).
7. Studio enables **Anywhere** and **With a tag** only when `job.dispatch`
   advertises `placement`, preserves honest disabled placeholders otherwise,
   and supports keyboard navigation, `aria-describedby` and polite live-region
   announcements (AC-13..AC-15).
