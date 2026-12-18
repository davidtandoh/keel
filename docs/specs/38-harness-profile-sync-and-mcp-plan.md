# 38 · Cross-machine harness profile sync and read-only MCP plan

Status — Implemented

The owner approved ADR-0039 for implementation on 2026-12-16.

## Purpose

Carry portable preferences to configured machines while keeping each
machine's identity, history and local projects under its owner's control.

## Three buckets

| Policy | Scope |
|---|---|
| Sync | Select only the preferences below. Install missing top-level skills and plugins. Keep existing assets. |
| Merge | Keep every target `trustedWorkspaces` entry. Append unique source directories in order after checking them on the target. |
| Exclude | Skip denied names before opening entries. Never put denied settings in the bundle or report. Preserve existing target fields locally. |

Paths are relative to the home directory on each machine.

- `.gemini/antigravity-cli/settings.json` supplies `colorScheme`, `model`,
  `toolPermission`, `permissions` and the workspace merge input.
- `.gemini/config/config.json` supplies the `plugins` map by plugin name
  and the `userSettings` preferences `permissionGrantsV2Migrated` and
  `sandboxEnabledAtV2Migration`. Keep target registration entries absent
  from the source.
- `.claude/settings.json` supplies `model`, `theme`, `alwaysThinkingEnabled`
  and `permissions`.
- `.codex/config.toml` supplies only top-level `model`, `model_reasoning_effort`,
  `model_reasoning_summary`, `model_verbosity`, `personality` and `theme`.
- Install missing `.agents/skills` before `.gemini/config/skills`. Preserve
  relative links to real entries inside these roots. Skip broken links,
  escapes and links through other links. Copy missing entries in
  `.gemini/config/plugins` recursively, excluding links, hidden files and
  backups. Leave existing skill and plugin trees intact.

Exclude `antigravity-oauth-token`, `oauth_creds.json`, `installation_id`,
`remoteControlHostname`, `conversation_summaries.db*`, `brain`, `conversations`,
`log`, `daemon`, `crashes`, `*.key`, `*.pem`, `*.p12`, `*secret*`, `*token*`,
`*credential*`, `.agent-kit-backups`, `.DS_Store` and `sidecars`. Match without
regard to case. Never follow a linked configuration or asset directory.

## Flow and limits

### Preview

`keel fleet sync --include-profiles` defaults to `--dry-run`. Read the
allowlisted settings and workspace paths once. Build one manifest of
top-level names and types under the three asset roots. Check relative
links against real source destinations. Do not enumerate nested directories,
read asset contents or encode files during preview.

Send the manifest to each host. For Secure Shell (SSH), pass JSON on
standard input to `keel fleet sync-host -`. The request limit remains
8 MiB. Ordinary command-line sync without profiles keeps the positional
request and response.

Each target compares settings, workspace directories and top-level paths
without writing. Its `profiles_sync` reports `setting_keys`,
`trusted_workspaces_added`, `missing_skills`, `missing_plugins` and
`excluded_secret_paths_skipped`. The preview counts exclusions it can
observe in the settings, manifest and target link checks. Only apply can
count exclusions inside missing trees.

If an SSH preview fails, mark that host `unavailable` with a generic error.
Keep the other hosts' results. The read-only Model Context Protocol (MCP)
tool `keel_fleet_sync_plan` accepts only the optional boolean
`include_profiles` (default true). A partial preview is a successful plan.
Return host labels, availability, setting keys, asset names and counts.
Omit paths, values, connection details, commands and raw errors. Profile
previews and MCP use executable presence and recent account receipts.
Ordinary command-line sync keeps its existing probes.

### Apply

1. Repeat the preview. If any host is unavailable or returns an invalid
   selection, stop before writing on any host. Check the receipt size.
2. For each host, apply settings, the workspace merge, Personal Agent Kit
   (PAK) updates and Spotlight markers once. Save each replaced document
   with a `.bak-YYYYMMDDHHMMSS` UTC suffix before atomic replacement.
   Use mode 0600 for documents and backups.
3. Walk only that host's missing top-level entries. Check names before
   reading files. Check content before encoding and after decoding. Limit
   files to 2 MiB, paths to 24 levels and sorted directory listings to
   65,536 entries each.
4. Stream at most 4,096 asset entries and 4 MiB of serialized JSON per
   apply request. Split large trees between files. Send shared skills
   before Gemini skills and plugins. Send directories before children and
   links after regular files. Recheck parents and link destinations on
   the target, including those installed in earlier batches.
5. Count each installed top-level entry once. Combine the settings and asset
   results into one per-host summary and publish the receipt atomically.
   A failure after preflight can leave partial changes. Inspect incomplete
   trees before retrying because existing top-level entries are preserved.

## Verification

Exercise local and simulated SSH hosts, large trees, byte and entry limits,
offline peers, trust filtering, links, denied data, repeated apply, private
backups, receipts and MCP redaction in `spec38_harness_profile_sync`.
Run the record, standalone link and Rust gates. Live fleet rollout requires
separate operator approval.
