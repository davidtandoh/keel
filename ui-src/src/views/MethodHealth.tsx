// Method's Health popover: delivery target, safety and autonomy from /api/slo.
import { useEffect, useId, useRef, useState } from "react";
import type { Api, ResourceState } from "../console/model";
import { plural } from "../format";
import { Pill } from "../components/kit";
import { StatusIcon } from "../components/TraceStatus";

interface Reading {
  name: string;
  tone: string;
  word: string;
  detail: string;
  /** The raw evidence, kept in a tooltip. */
  raw: string;
}

const BUDGET: Record<string, [string, string, string]> = {
  intact: ["good", "On track", "Runs are meeting the reliability target."],
  burning: ["warn", "Slipping", "Recent runs fail more often than planned."],
  exhausted: ["bad", "Missed", "Too many runs failed in this period."],
};

export function healthReadings(slo: Api | null): Reading[] {
  if (!slo?.budget_state) return [];
  const state = String(slo.budget_state);
  const low = slo.sample_sufficiency === "low";
  const sample = low ? " · low sample" : "";
  const violations: number | null = slo.tier_2?.violations ?? null;
  const level: string | null = slo.recommended_autonomy ?? null;
  const [tone, word, detail] = BUDGET[state] ?? [
    "",
    state,
    "Studio does not recognise this state.",
  ];
  // Too few runs cannot prove health, so only a problem keeps its colour.
  const thin = low && tone === "good";
  return [
    {
      name: "Reliability",
      tone: thin ? "" : tone,
      word: thin ? "Too few runs" : word,
      detail: thin
        ? "No problem so far, but there are too few runs to be sure."
        : detail,
      raw: `SLO: ${state}${sample}`,
    },
    {
      name: "Safety",
      tone: violations ? "bad" : violations == null || low ? "" : "good",
      word: violations
        ? plural(violations, "violation")
        : violations == null
          ? "Not measured"
          : low
            ? "None so far"
            : "No violations",
      detail: violations
        ? "An agent broke a safety rule. Review it before giving more freedom."
        : "Counts runs where an agent broke a safety rule.",
      raw: `Tier-2 safety: ${violations ?? "–"} violations${sample}`,
    },
    {
      name: "Autonomy",
      tone: "",
      word: level ? `Level ${level.replace(/^L/, "")}` : "Not measured",
      detail: "The suggested limit on what agents may do alone.",
      raw: `Autonomy: ${level ?? "–"}`,
    },
  ];
}

export function MethodHealth({
  slo,
  state,
  multiHost = false,
}: {
  slo: Api | null;
  state?: ResourceState;
  multiHost?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const id = useId();
  useEffect(() => {
    if (!open) return;
    const leave = (event: Event) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", leave);
    document.addEventListener("focusin", leave);
    return () => {
      document.removeEventListener("pointerdown", leave);
      document.removeEventListener("focusin", leave);
    };
  }, [open]);
  const readings = healthReadings(slo);
  const isError =
    state?.status === "error" ||
    slo?.status === "unavailable" ||
    typeof slo?.error === "string";
  const isLoading = state?.status === "loading" && !readings.length && !isError;
  const fallback = !readings.length
    ? isLoading
      ? {
          tone: "",
          word: "Loading…",
          detail: "Checking local SLO receipts on this host.",
          raw: "SLO: loading",
        }
      : isError
        ? {
            tone: "warn",
            word: "Unavailable",
            detail:
              state?.error ||
              (typeof slo?.error === "string"
                ? slo.error
                : "Could not load /api/slo from the Studio host."),
            raw: "SLO: unavailable",
          }
        : {
            tone: "",
            word: "Unconfigured",
            detail:
              "No local SLO receipts or milestones are configured on this host yet.",
            raw: "SLO: unconfigured",
          }
    : null;
  const worst =
    readings.find(({ tone }) => tone === "bad") ??
    readings.find(({ tone }) => tone === "warn") ??
    readings[0] ??
    fallback!;
  return (
    <div
      ref={root}
      className="method-health"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        event.stopPropagation();
        setOpen(false);
        button.current?.focus();
      }}
    >
      <button
        ref={button}
        type="button"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen((value) => !value)}
      >
        <StatusIcon tone={worst.tone} />
        Health · {worst.word}
      </button>
      {open && (
        <div id={id} className="health-pop" role="group" aria-label="Health">
          {multiHost && (
            <div className="health-scope">
              <Pill
                quiet
                title="Reads local SLO receipts on the Studio host only"
              >
                Local host
              </Pill>
            </div>
          )}
          {readings.length ? (
            readings.map(({ name, tone, word, detail, raw }) => (
              <div key={name} className="health-reading" title={raw}>
                {/* A level is a setting, not a verdict, so it carries no ring. */}
                {name === "Autonomy" ? <i /> : <StatusIcon tone={tone} />}
                <strong>{name}</strong>
                <span>{word}</span>
                <p>{detail}</p>
              </div>
            ))
          ) : (
            <div className="health-reading" title={fallback!.raw}>
              <StatusIcon tone={fallback!.tone} />
              <strong>SLO status</strong>
              <span>{fallback!.word}</span>
              <p>{fallback!.detail}</p>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
