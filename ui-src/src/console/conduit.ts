// Plain-language problems for each trace pipeline part. The tracing report
// carries one flat warning list; this files each warning under the part it is
// about, once, with a fix a person can act on.
import { harnessName } from "../vocab";
import type { Api } from "./model";

export interface ConduitIssue {
  problem: string;
  fix: string;
  /** The server's own wording and codes, for a tooltip. */
  raw: string;
  /** The guided tracing setup can fix it. */
  setup?: boolean;
}

export function conduitIssues(
  report: Api | null,
): Record<string, ConduitIssue[]> {
  const issues: Record<string, ConduitIssue[]> = {};
  if (!report) return issues;
  const host = report.topology?.primary_host ?? "the trace host";
  const add = (id: string, issue: ConduitIssue) => {
    const list = (issues[id] ??= []);
    const same = list.find(({ problem }) => problem === issue.problem);
    if (same) same.raw += ` · ${issue.raw}`;
    else list.push(issue);
  };
  const harnesses = Object.entries<Api>(report.harnesses ?? {});
  const serve = report.tailscale_serve;
  for (const raw of (Array.isArray(report.warnings) ? report.warnings : []).map(
    String,
  )) {
    const [harness, state] =
      harnesses.find(([id]) => raw.startsWith(harnessName(id))) ?? [];
    if (harness) {
      // A harness without any config is simply not set up, not a fault.
      if (!state?.present) continue;
      const name = harnessName(harness);
      add(
        `harness:${harness}`,
        raw.includes("MLFLOW_EXPERIMENT_NAME")
          ? {
              problem: `${name} sets an experiment name the privacy filter can't use.`,
              fix: `Remove MLFLOW_EXPERIMENT_NAME from ${name}'s settings.`,
              raw,
            }
          : {
              problem: `${name}'s settings don't match this trace store.`,
              fix: "Run tracing setup again to point it here.",
              raw,
              setup: true,
            },
      );
    } else if (/^collector \w+ is unavailable/.test(raw)) {
      const probe = raw.split(" ")[1];
      const code = report.collector?.[probe]?.http_status;
      add("collector", {
        problem: "The trace collector isn't responding.",
        fix: `Start the collector on ${host}, then re-check.`,
        raw: code == null ? raw : `${raw} (HTTP ${code})`,
      });
    } else if (raw.startsWith("MLflow rejected")) {
      add("ui", {
        problem: "The trace viewer refuses its own web address.",
        fix: `Add the viewer's address to MLflow's allowed hosts on ${host}, then re-check.`,
        raw,
      });
    } else if (raw.startsWith("MLflow UI Host check")) {
      add("ui", {
        problem: "Keel couldn't confirm that the trace viewer opens.",
        fix: `Check that MLflow is running on ${host}, then re-check.`,
        raw,
      });
    } else if (raw.startsWith("Tailscale Serve")) {
      const fix =
        serve?.available === false
          ? `Start Tailscale on ${host}, then re-check.`
          : `Turn on Tailscale Serve for it on ${host}, then re-check.`;
      if (!serve?.ingest_advertised)
        add("manifold", {
          problem: "Your other machines can't send traces here.",
          fix,
          raw,
        });
      if (!serve?.ui_advertised)
        add("ui", {
          problem: "Your other devices can't open the trace viewer.",
          fix,
          raw,
        });
    } else if (/trace reader: auth_required/.test(raw)) {
      add("collector", {
        problem: "The trace store needs a sign-in.",
        fix: "Check the reader's credentials, then re-check.",
        raw,
      });
    } else {
      // An unrecognised warning stays visible in the server's words.
      add("collector", {
        problem: raw,
        fix: "Fix this on the trace host, then re-check.",
        raw,
      });
    }
  }
  const store = report.storage_diagnostics?.status;
  if (store === "watch" || store === "oversized")
    add("store", {
      problem:
        store === "watch"
          ? "The trace store is getting large."
          : "The trace store is too large.",
      fix: `Keep traces for a shorter time, or clear old ones on ${host}.`,
      raw: report.storage_diagnostics.note ?? store,
    });
  return issues;
}
