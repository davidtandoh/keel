---
name: keel-setup
description: Guide a developer through Day-0 Keel onboarding, private worker registration, tracing configuration and the local Ops Console.
---

# Set up Keel

Keep the fleet manifest, SSH details and diagnostic output private. Keep
credentials in the operator's secret provider.

## 1. Preview local onboarding

1. Run `keel --version`. If the binary is missing, follow the
   [build instructions](../../README.md#build-from-source).
2. For a new workspace with no manifest, use the
   [discovery path](../../docs/context.md) to preview local projects and
   tools. For a profile, knowledge base and registration instructions,
   follow the steps below instead. Choose one manifest writer.
   Run `keel onboard --profile laptop --output fleet.yaml --kb-dir kb`.
   Use `station` for a macOS station or `worker` for a Linux worker.
   Pass `--tracing-host <id>` if a Linux worker will host tracing. Keel
   declares the remote host for completion in step 2.
3. Review the reported hardware budget, package commands, manifest, knowledge
   base paths and harness registrations. Use `--json` for structured output.
4. Preview a package with `keel component install --tool <name>`. For a
   pinned binary or tar archive, pass a trusted `--lock fleet.lock.json`.
   Add `--apply` only with the developer's approval.
5. Add `--apply` to the reviewed `keel onboard` command to save the manifest
   and create the knowledge base scaffold. Existing knowledge files are
   preserved. Register MCP using the displayed command or JSON entry for
   each chosen harness. Call `keel_doctor` through that harness to verify it.
6. If you have a local method checkout, run
   `keel method sync --source ./method-checkout --json` to preview harness
   instructions. Add `--apply` to write the reviewed files.

## 2. Register a Rung 2 or 3 worker

1. Preview the operation using the worker's real tailnet address and account.
   Replace the example values before running the command.

   ```sh
   keel host onboard --config fleet.yaml --id worker --profile linux-worker \
     --user worker --host worker.example.ts.net --set-tracing-primary
   ```

   Use `station` for a macOS worker. Use `--set-tracing-primary` when that
   host should receive fleet traces.
2. If the plan reports Tailscale needs sign-in, have the developer run
   `tailscale up` interactively. Have the developer run the displayed key
   generation and remote bootstrap commands. Verify the worker's host-key
   fingerprint through a trusted console before adding it to `known_hosts`.
   Merge the displayed SSH stanza locally. The worker account needs only its
   dedicated public key and narrow task-specific privileges.
3. Add `--apply` to the reviewed host onboarding command to update
   `fleet.yaml`. Keel saves the previous manifest in `fleet.yaml.bak`.
4. Confirm direct, noninteractive SSH access before using fleet-wide
   `keel status` or `keel inspect`.

## 3. Review rendered state and open the console

1. Run `keel plan --config fleet.yaml`. Review the service definition and the
   exporter endpoint, timeout and spool cap. Confirm that the advertised
   endpoint resolves inside the tailnet from each exporter.
2. To write the reviewed files, run
   `keel apply --config fleet.yaml --state-dir .keel --apply --json`.
   Have the runtime owner activate the service and configure its tailnet route.
   Use a spool-capable exporter to enforce the declared spool and drop policy.
3. Run `keel doctor --config fleet.yaml --json` on hosts where managed services
   run. Fix listener warnings by binding to loopback and using Tailscale
   Serve, or binding to the service's Tailscale IP.
4. Run `keel ui --config fleet.yaml` to review the fleet from the local console.
