import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { AddMachineModal } from "./AddMachineModal";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function jsonResponse(body: unknown, ok = true, status = 200) {
  return {
    ok,
    status,
    body: {
      getReader() {
        let done = false;
        const encoded = new TextEncoder().encode(JSON.stringify(body));
        return {
          read: async () => {
            if (done) return { done: true, value: undefined };
            done = true;
            return { done: false, value: encoded };
          },
          cancel: async () => {},
        };
      },
    },
    text: async () => JSON.stringify(body),
  };
}

describe("AddMachineModal", () => {
  it("guides Tailscale discovery, fingerprint pin, Plan, and Confirm", async () => {
    const user = userEvent.setup();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === "/api/hosts/discover") {
        return jsonResponse({
          tailscale_available: true,
          ssh_config_checked: false,
          notes: [],
          candidates: [
            {
              id: "build-linux",
              label: "build-linux",
              source: "tailscale",
              host: "build-linux.tailnet.ts.net",
              ip: "100.64.0.10",
              os: "linux",
              online: true,
              supported: true,
              in_fleet: false,
              suggested_profile: "linux-worker",
              suggested_user: "tester",
              suggested_identity: "tester@build-linux.tailnet.ts.net",
            },
          ],
        });
      }
      if (url === "/api/auth/session") {
        return jsonResponse({ interactive: true, csrf_token: "csrf-secret" });
      }
      if (url === "/api/hosts/probe") {
        return jsonResponse({
          probe: {
            status: "unknown_host_key",
            summary: "Verify host key",
            host_key: {
              host: "build-linux.tailnet.ts.net",
              fingerprint: "SHA256:mockFingerprint",
              key_line: "build-linux.tailnet.ts.net ssh-ed25519 AAAA",
              verify_command:
                "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub",
            },
            diagnostic: "",
          },
          id: "build-linux",
          profile: "linux-worker",
          identity: "tester@build-linux.tailnet.ts.net",
          host: "build-linux.tailnet.ts.net",
          config_path: "/home/tester/.config/keel/fleet.yaml",
          yaml_preview: "schema_version: '2'\nrung: 3\n",
          already_in_fleet: false,
        });
      }
      if (url === "/api/actions/plan") {
        return jsonResponse({
          plan_id: "plan-1",
          summary: "Onboard host",
          command_preview: "keel host add --id build-linux ...",
          affected_paths: ["/home/tester/.config/keel/fleet.yaml"],
          expires_utc: "2026-12-15T18:00:00Z",
        });
      }
      if (url === "/api/actions/confirm") {
        return jsonResponse({
          status: "succeeded",
          summary: "Onboard host",
          output_preview: "Added build-linux",
        });
      }
      throw new Error(`Unexpected fetch ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const onAdded = vi.fn();

    render(
      <AddMachineModal
        open
        onOpenChange={() => {}}
        interactive
        onAdded={onAdded}
      />,
    );

    expect(await screen.findByText("build-linux")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Test & preview" }));
    expect(await screen.findByText("SHA256:mockFingerprint")).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Review & add machine" }),
    ).toBeNull();

    await user.click(screen.getByRole("checkbox"));
    await user.click(
      screen.getByRole("button", { name: "Review & add machine" }),
    );
    expect(
      await screen.findByRole("button", { name: "Confirm & add machine" }),
    ).toBeTruthy();
    await user.click(
      screen.getByRole("button", { name: "Confirm & add machine" }),
    );
    expect(await screen.findByText("Added build-linux")).toBeTruthy();
    expect(onAdded).toHaveBeenCalledTimes(1);
  });

  it("shows Tailscale SSH and pubkey tabs on auth_denied and disables writes in read-only", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url === "/api/hosts/discover") {
          return jsonResponse({
            tailscale_available: true,
            ssh_config_checked: true,
            notes: [],
            candidates: [
              {
                id: "box",
                label: "box",
                source: "tailscale",
                host: "box.tailnet.ts.net",
                os: "linux",
                online: true,
                supported: true,
                in_fleet: false,
                suggested_profile: "linux-worker",
                suggested_user: "tester",
                suggested_identity: "tester@box.tailnet.ts.net",
              },
            ],
          });
        }
        if (url === "/api/auth/session") {
          return jsonResponse({ interactive: true, csrf_token: "csrf" });
        }
        if (url === "/api/hosts/probe") {
          return jsonResponse({
            probe: {
              status: "auth_denied",
              summary: "SSH reached host, auth denied",
              auth_help: {
                tailscale_ssh_command: "sudo tailscale set --ssh",
                authorized_keys_command:
                  "mkdir -p ~/.ssh && printf key >> ~/.ssh/authorized_keys",
                has_local_pubkey: true,
              },
              diagnostic: "Permission denied (publickey)",
            },
            id: "box",
            profile: "linux-worker",
            identity: "tester@box.tailnet.ts.net",
            host: "box.tailnet.ts.net",
            config_path: "/home/tester/.config/keel/fleet.yaml",
            yaml_preview: "schema_version: '2'",
            already_in_fleet: false,
          });
        }
        throw new Error(`Unexpected fetch ${url}`);
      }),
    );

    render(
      <AddMachineModal
        open
        onOpenChange={() => {}}
        interactive={false}
        onAdded={() => {}}
      />,
    );
    expect(await screen.findByText(/Discovery is read-only here/)).toBeTruthy();
    expect(
      (
        screen.getByRole("button", {
          name: "Test & preview",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);

    cleanup();
    render(
      <AddMachineModal
        open
        onOpenChange={() => {}}
        interactive
        onAdded={() => {}}
      />,
    );
    await screen.findByText("box");
    await user.click(screen.getByRole("button", { name: "Test & preview" }));
    expect(await screen.findByText("sudo tailscale set --ssh")).toBeTruthy();
    await user.click(screen.getByRole("tab", { name: "SSH pubkey" }));
    expect(screen.getByText(/>> ~\/\.ssh\/authorized_keys/)).toBeTruthy();
  });
});

const KEY_LINE = "edge.tailnet.ts.net ssh-ed25519 AAAAedge";

/** Serves one discovered peer and a queue of probe results; records plans. */
function serveOnboarding(probes: Record<string, unknown>[]) {
  const plans: Record<string, unknown>[] = [];
  const confirms: unknown[] = [];
  const queue = [...probes];
  const fetchMock = vi.fn(
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/hosts/discover")
        return jsonResponse({
          notes: [],
          candidates: [
            {
              id: "edge",
              label: "edge",
              source: "tailscale",
              host: "edge.tailnet.ts.net",
              ip: "100.64.0.20",
              os: "linux",
              online: true,
              supported: true,
              in_fleet: false,
              suggested_profile: "linux-worker",
              suggested_user: "tester",
              suggested_identity: "tester@edge.tailnet.ts.net",
              tailscale_health: {
                online: true,
                key_expiring_soon: true,
                path_kind: "peer_relay",
              },
            },
          ],
        });
      if (url === "/api/auth/session")
        return jsonResponse({ interactive: true, csrf_token: "csrf" });
      if (url === "/api/hosts/probe")
        return jsonResponse({
          probe: queue.length > 1 ? queue.shift() : queue[0],
          id: "edge",
          profile: "linux-worker",
          identity: "tester@edge.tailnet.ts.net",
          host: "edge.tailnet.ts.net",
          config_path: "/home/tester/.config/keel/fleet.yaml",
          yaml_preview: "schema_version: '2'",
          already_in_fleet: false,
        });
      if (url === "/api/actions/plan") {
        plans.push(JSON.parse(String(init?.body)).params);
        return jsonResponse({
          plan_id: "plan-edge",
          summary: "Onboard edge",
          command_preview: "keel host add --id edge",
          affected_paths: ["/home/tester/.config/keel/fleet.yaml"],
          expires_utc: "2026-12-16T18:00:00Z",
        });
      }
      if (url === "/api/actions/confirm") {
        confirms.push(JSON.parse(String(init?.body)));
        return jsonResponse({ status: "succeeded", summary: "Added edge" });
      }
      throw new Error(`Unexpected fetch ${url}`);
    },
  );
  vi.stubGlobal("fetch", fetchMock);
  return { plans, confirms };
}

interface KeyExtras {
  source?: string;
  rotation_detected?: boolean;
  conflict_detected?: boolean;
  previous_fingerprint?: string;
  note?: string;
}
const hostKey = (extra: KeyExtras = {}) => ({
  host: "edge.tailnet.ts.net",
  fingerprint: "SHA256:offeredEdgeKey",
  key_line: KEY_LINE,
  verify_command: "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub",
  ...extra,
});

async function openAndProbe(user: ReturnType<typeof userEvent.setup>) {
  render(
    <AddMachineModal
      open
      onOpenChange={() => {}}
      interactive
      onAdded={() => {}}
    />,
  );
  await screen.findByText("edge");
  await user.click(screen.getByRole("button", { name: "Test & preview" }));
}

describe("AddMachineModal Spec 37 host-key trust", () => {
  it("shows discovered peer health and relieves TOFU for coordination-verified keys", async () => {
    const user = userEvent.setup();
    const { plans } = serveOnboarding([
      {
        status: "unknown_host_key",
        summary: "Verify host key",
        host_key: hostKey({
          source: "tailscale_coordination",
          rotation_detected: false,
          conflict_detected: false,
        }),
        diagnostic: "",
      },
    ]);
    await openAndProbe(user);
    const peers = within(
      screen.getByRole("listbox", { name: "Discovered machines" }),
    );
    expect(peers.getByText("Key expires <7d")).toBeTruthy();
    expect(peers.getByText("Peer Relay")).toBeTruthy();

    const badge = await screen.findByText(
      "Verified via Tailscale coordination",
      { selector: ".pill" },
    );
    expect(badge.className).toContain("good");
    expect(badge.parentElement?.textContent).toContain("SHA256:offeredEdgeKey");
    // No manual fingerprint or rotation tick is needed for a clean match.
    expect(screen.queryByRole("checkbox")).toBeNull();
    await user.click(
      screen.getByRole("button", { name: "Review & add machine" }),
    );
    await screen.findByRole("button", { name: "Confirm & add machine" });
    expect(plans[0]).toEqual({
      id: "edge",
      profile: "linux-worker",
      identity: "tester@edge.tailnet.ts.net",
      pin_host_key: KEY_LINE,
    });
  });

  it.each([
    [
      "a changed key",
      {
        status: "host_key_changed",
        summary: "Host key changed",
        host_key: hostKey({
          source: "tailscale_coordination",
          rotation_detected: true,
          previous_fingerprint: "SHA256:previousEdgeKey",
        }),
        diagnostic: "",
      },
      "Host key changed",
      null,
    ],
    [
      "an OpenSSH vs Tailscale SSH conflict",
      {
        status: "unknown_host_key",
        summary: "Verify host key",
        host_key: hostKey({
          source: "tailscale_coordination",
          conflict_detected: true,
          previous_fingerprint: "SHA256:coordinationEdgeKey",
          note: "Live sshd key differs from Tailscale sshHostKeys",
        }),
        diagnostic: "",
      },
      "Host key conflict between OpenSSH and Tailscale SSH",
      "Live sshd key differs from Tailscale sshHostKeys",
    ],
  ])(
    "fails closed on %s until the rotation is confirmed",
    async (_label, probe, heading, note) => {
      const user = userEvent.setup();
      const { plans, confirms } = serveOnboarding([probe]);
      await openAndProbe(user);
      const alert = within(
        (await screen.findByRole("heading", { name: heading })).closest(
          "[role=alert]",
        ) as HTMLElement,
      );
      expect(
        alert.getByText(String(probe.host_key.previous_fingerprint)),
      ).toBeTruthy();
      expect(alert.getByText("SHA256:offeredEdgeKey")).toBeTruthy();
      if (note) expect(alert.getByText(note)).toBeTruthy();
      expect(
        screen.queryByText("Verified via Tailscale coordination", {
          selector: ".pill",
        }),
      ).toBeNull();
      expect(
        screen.queryByRole("button", { name: "Review & add machine" }),
      ).toBeNull();

      await user.click(
        alert.getByRole("checkbox", {
          name: "Confirm host key change (update known_hosts)",
        }),
      );
      await user.click(
        screen.getByRole("button", { name: "Review & add machine" }),
      );
      await user.click(
        await screen.findByRole("button", { name: "Confirm & add machine" }),
      );
      expect(plans).toEqual([
        {
          id: "edge",
          profile: "linux-worker",
          identity: "tester@edge.tailnet.ts.net",
          pin_host_key: KEY_LINE,
          confirm_key_rotation: true,
        },
      ]);
      expect(confirms).toEqual([{ plan_id: "plan-edge" }]);
    },
  );

  it("resets the rotation confirmation when the probe is retried", async () => {
    const user = userEvent.setup();
    const changed = {
      status: "host_key_changed",
      summary: "Host key changed",
      host_key: hostKey({
        rotation_detected: true,
        previous_fingerprint: "SHA256:previousEdgeKey",
      }),
      diagnostic: "",
    };
    serveOnboarding([changed, changed]);
    await openAndProbe(user);
    const tick = await screen.findByRole("checkbox", {
      name: "Confirm host key change (update known_hosts)",
    });
    await user.click(tick);
    expect(
      screen.getByRole("button", { name: "Review & add machine" }),
    ).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Retry test" }));
    await waitFor(() =>
      expect(
        (
          screen.getByRole("checkbox", {
            name: "Confirm host key change (update known_hosts)",
          }) as HTMLInputElement
        ).checked,
      ).toBe(false),
    );
    expect(
      screen.queryByRole("button", { name: "Review & add machine" }),
    ).toBeNull();
  });
});
