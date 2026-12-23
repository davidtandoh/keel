// The structured decision contract (Spec 01): optional `priority`, `context`,
// `recommendation`, `options`, `allow_free_text`, `worker_ref`, `about`,
// `evidence` and `asked_utc` fields on a decision item. Every field is
// optional. A missing field keeps today's card, so old servers still render.
import { useSyncExternalStore } from "react";
import type { Api } from "./model";

export type Priority = "p0" | "p1" | "p2" | "p3";
const PRIORITY_ORDER: Priority[] = ["p0", "p1", "p2", "p3"];

/** Priority as a word and a pill tone. Green never appears on a decision. */
const PRIORITY_WORDS: Record<Priority, [label: string, tone: string]> = {
  p0: ["Urgent", "bad"],
  p1: ["Soon", "warn"],
  p2: ["Soon", "warn"],
  p3: ["Can wait", ""],
};
/** Where an item without `priority` sorts, from its severity. */
const SEVERITY_PRIORITY: Record<string, Priority> = {
  urgent: "p0",
  warning: "p1",
  info: "p3",
};

const isPriority = (value: unknown): value is Priority =>
  PRIORITY_ORDER.includes(value as Priority);

/** The declared priority, else the rank the item's severity maps to. */
export const priorityOf = (item: Api): Priority =>
  isPriority(item?.priority)
    ? item.priority
    : (SEVERITY_PRIORITY[String(item?.severity)] ?? "p3");

/** Severity as a priority word (P2-2), for callers without a full item. */
export const decisionPriority = (severity: unknown): [string, string] =>
  PRIORITY_WORDS[SEVERITY_PRIORITY[String(severity)] ?? "p3"];

/** The word and tone a card shows: `priority` when set, else severity. */
export const priorityWord = (item: Api): [string, string] =>
  PRIORITY_WORDS[priorityOf(item)];

const askedMs = (item: Api): number | null => {
  if (typeof item?.asked_utc !== "string") return null;
  const ms = Date.parse(item.asked_utc);
  return Number.isFinite(ms) ? ms : null;
};

/**
 * Queue order: priority, then the oldest `asked_utc` (undated last), then
 * `id`, so a refresh never reshuffles equal items.
 */
export function compareDecisions(a: Api, b: Api): number {
  const rank =
    PRIORITY_ORDER.indexOf(priorityOf(a)) -
    PRIORITY_ORDER.indexOf(priorityOf(b));
  if (rank) return rank;
  const [left, right] = [askedMs(a), askedMs(b)];
  if (left !== right) {
    if (left === null) return 1;
    if (right === null) return -1;
    return left - right;
  }
  const [x, y] = [String(a?.id ?? ""), String(b?.id ?? "")];
  return x < y ? -1 : x > y ? 1 : 0;
}

/** A free-text or reply answer: at most this many UTF-8 bytes, trimmed. */
export const MAX_ANSWER_BYTES = 2000;
export const utf8Bytes = (text: string) =>
  new TextEncoder().encode(text).length;

/** Trim and bound an answer. Empty and oversized answers are refused. */
export function checkAnswer(
  raw: string,
): { text: string; error?: undefined } | { text?: undefined; error: string } {
  const text = raw.trim();
  if (!text) return { error: "Write an answer first." };
  const bytes = utf8Bytes(text);
  if (bytes > MAX_ANSWER_BYTES)
    return {
      error: `Too long: ${bytes} of ${MAX_ANSWER_BYTES} bytes. Shorten the answer.`,
    };
  return { text };
}

/** One normalized option, keyed A–F in the card. */
export interface ContractOption {
  id: string;
  label: string;
  detail?: string;
  kind: "action" | "reply";
  actionId?: string;
  actionParams: Record<string, unknown>;
  replyText?: string;
  recommended: boolean;
}
export const OPTION_KEYS = ["A", "B", "C", "D", "E", "F"];

const filled = (value: unknown): value is string =>
  typeof value === "string" && value.trim().length > 0;

/**
 * The options a card may offer. Partial evidence offers none (fail closed);
 * reply options need reply delivery to this worker; ids are unique; at most
 * one option is recommended, else none is.
 */
export function contractOptions(
  item: Api,
  replyAvailable: boolean,
): ContractOption[] {
  if (item?.evidence?.complete === false) return [];
  const listed: Api[] = Array.isArray(item?.options) ? item.options : [];
  const seen = new Set<string>();
  const options: (ContractOption & { flagged: boolean })[] = [];
  for (const option of listed) {
    if (!option || !filled(option.label)) continue;
    // Older servers sent `{label, action_id}` rows without a kind or id.
    const kind = option.kind === "reply" ? "reply" : "action";
    if (option.kind !== undefined && option.kind !== kind) continue;
    const id = filled(option.id) ? option.id : option.label;
    if (seen.has(id)) continue;
    if (kind === "action" && !filled(option.action_id)) continue;
    if (
      kind === "reply" &&
      (!replyAvailable ||
        !filled(option.reply_text) ||
        utf8Bytes(option.reply_text.trim()) > MAX_ANSWER_BYTES)
    )
      continue;
    seen.add(id);
    options.push({
      id,
      label: option.label,
      detail: typeof option.detail === "string" ? option.detail : undefined,
      kind,
      actionId: kind === "action" ? option.action_id : undefined,
      actionParams:
        option.action_params && typeof option.action_params === "object"
          ? option.action_params
          : {},
      replyText: kind === "reply" ? option.reply_text.trim() : undefined,
      recommended: false,
      flagged: option.recommended === true,
    });
    if (options.length === OPTION_KEYS.length) break;
  }
  const named = item?.recommendation?.option_id;
  const flagged = options.filter((option) => option.flagged);
  const pick =
    typeof named === "string"
      ? options.find((option) => option.id === named)
      : flagged.length === 1
        ? flagged[0]
        : undefined;
  return options.map(({ flagged: _flagged, ...option }) => ({
    ...option,
    recommended: pick !== undefined && option.id === pick.id,
  }));
}

/** Quiet "Recommended: …" text, shown only when there are no options. */
export const recommendationText = (
  item: Api,
  options: readonly unknown[],
): string | null =>
  !options.length &&
  filled(item?.recommendation?.text) &&
  item.recommendation.option_id === undefined
    ? item.recommendation.text.trim()
    : null;

/** The plain-language context, which replaces the derived `why` line. */
export const decisionContext = (item: Api): string | null =>
  filled(item?.context) ? item.context.trim() : null;

/** The worker a reply goes to: `worker_ref`, else a worker question's params. */
export function replyTarget(item: Api): { host: string; key: string } | null {
  const ref = item?.worker_ref;
  if (filled(ref?.host) && filled(ref?.worker_id))
    return { host: ref.host, key: ref.worker_id };
  const params = item?.action_params ?? {};
  if (
    typeof item?.id === "string" &&
    item.id.startsWith("worker:") &&
    filled(params.host) &&
    Number.isInteger(params.pid)
  )
    return { host: params.host, key: `${params.host}:${params.pid}` };
  return null;
}

/**
 * What the operator answered. An answer never resolves a decision: only the
 * action receipt or the worker's own state removes it from the queue.
 */
export interface DecisionAnswer {
  decision_id: string;
  selected_option_id?: string;
  text?: string;
  later?: boolean;
  answered_utc: string;
  delivery?: string;
}

// Answers are shared by every card for the same decision, so the dock and
// the Decisions page show the same answer and receipt.
const answers = new Map<string, DecisionAnswer>();
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((listener) => listener());

export function recordAnswer(answer: DecisionAnswer) {
  answers.set(answer.decision_id, answer);
  notify();
}
/** Update the delivery state of a recorded answer, if there is one. */
export function updateAnswerDelivery(decisionId: string, delivery: string) {
  const answer = answers.get(decisionId);
  if (!answer || answer.delivery === delivery) return;
  answers.set(decisionId, { ...answer, delivery });
  notify();
}
export const clearAnswers = () => {
  answers.clear();
  notify();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};
export const useDecisionAnswer = (decisionId: string) =>
  useSyncExternalStore(subscribe, () => answers.get(decisionId));

/** Receipt words for an answer recorded by another view of this decision. */
export const DELIVERY_WORDS: Record<string, string> = {
  sending: "Sending…",
  slow: "Sending…",
  sent: "Sent · confirming on next check",
  delivered: "Delivered",
  failed: "Not delivered",
  unknown: "Outcome unknown",
};
