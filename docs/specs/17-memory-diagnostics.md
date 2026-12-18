# 17 · Read bounded memory diagnostics

Status — Implemented

Approved on 2026-12-13. David approved the focused update to infra #139:
“Fix and verify diagnostics plus bounded fleet reads and redacted MCP results.”
ADR-0018 records the decision.
The original patch at `09a9a8b` predates this approval and these records.

## Contract

- Preserve unknown swap as unknown. Report evidence of active pressure
  independently of swap occupancy and tmpfs size. Attribute possible
  contributors without treating correlation as proof.
- Keep process sampling off ordinary routing and governor probes. Detailed
  local diagnostics use bounded samples, output and deadlines. An incomplete
  descriptor scan leaves directory activity unknown.
- Reuse host diagnostics within a read. Bound fleet concurrency and elapsed
  time. Represent unavailable and timed-out hosts in coverage.
- Preserve existing CLI and MCP entry points. The MCP projection uses an
  allowlist and excludes process names and IDs, paths, credentials, private
  host details and command strings.

## Verification and budget

Use synthetic samples for low, missing and high swap, active pressure with
tmpfs, incomplete scans, unavailable hosts and redaction. Preserve the
existing 500 ms cold governor gate. Limit diagnostic collection to two
concurrent host probes and a five-second fleet collection budget. Record
elapsed time and peak memory on Linux. Report platform checks separately.

### Fleet coverage fixtures (CR-001)

- Time out one synthetic host probe while other hosts return a partial reply
  and a transport failure. Keep all host rows. Report `partial`,
  `unavailable`, and `timed_out` separately. Preserve known pressure and
  unknown swap in the partial reply. See
  `fleet_diagnostics_report_missing_pressure_failed_and_timed_out_hosts`
  in [Advisor tests](../../tests/advise.rs).
- Stall three peers under the shared five-second budget. Verify that only
  two peer probes start, and that the remaining peer still appears as
  `timed_out`. Exhaust the budget before Doctor isolation and verify that
  no isolation probe starts. See
  `status_inspect_and_cli_doctor_share_the_two_slot_fleet_budget`
  in [MCP and Doctor tests](../../tests/hooks_mcp_init.rs).
- Distinguish an identity-only reply (`missing`) from partial measurement
  and timeout. Retain coverage through CLI, MCP and Studio. Verify Studio
  reuses its diagnostic sample. See
  `decisions_and_advisor_use_bounded_provider_free_shared_diagnostics`
  in [Decisions tests](../../tests/v2_accounts_coordinators_decisions.rs).
  The [probe tests](../../src/probe.rs) distinguish unknown metrics from zero.
  `cold_cli_schema_and_governor_complete_within_budget` in
  [security conformance](../../tests/security_conformance.rs) protects the
  lightweight path.

### MCP envelope fixtures (CR-002)

Apply the diagnostic allowlist to successful reports and failed reports
that contain observations, including host timeout and partial coverage.
Check fixed statuses and numeric observations. Reject unknown check IDs
and verify that synthetic private host identifiers, process names and IDs,
paths, commands, raw errors and secret markers never cross the envelope.
Return the fixed diagnostic error for collection failures and fixed
protocol errors for invalid requests.

- `mcp_exchanges_messages_through_a_live_pipe` in
  [MCP and Doctor tests](../../tests/hooks_mcp_init.rs) exercises all six
  diagnostics, both Advisor modes and the required Doctor failure.
  `doctor_projection_preserves_tailscale_failure_and_redacts_details`,
  `advisor_projection_preserves_tool_comparison_outcomes` and
  `diagnostic_projection_copies_only_typed_observations_and_known_labels`
  in [MCP projection tests](../../src/mcp.rs) verify fixed labels and
  exclusion of unlisted data.
- Use the fleet fixtures above to check fixed partial, unavailable and
  timeout states on the wire with private synthetic probe output. Check the
  complete error envelope for all six diagnostics in
  `diagnostic_tool_errors_do_not_return_private_configuration_paths`
  in [MCP and Doctor tests](../../tests/hooks_mcp_init.rs).

The system reports observations. It does not place workers, remediate,
delete files, change services or credentials, deploy, or call providers.
