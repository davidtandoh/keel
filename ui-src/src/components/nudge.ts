// One nudge sender for every surface that writes to a worker: the dock's
// Nudge box and a decision card's reply or free-text answer. Each send is an
// idempotent POST to /api/workers/{id}/nudge with an honest delivery receipt.
import { useEffect, useRef } from "react";
import { postJson } from "../api";
import type { Row } from "../model";
import { useDelivery, type Delivery, type DeliveryMode } from "./kit";

const capabilityOn = (source: unknown, name: string): boolean => {
  if (!source || typeof source !== "object") return false;
  const caps = (source as Record<string, unknown>).capabilities;
  if (Array.isArray(caps)) return caps.includes(name);
  return Boolean(
    caps && typeof caps === "object" && (caps as Row)[name] === true,
  );
};

/**
 * Whether this server can deliver a nudge to this worker. Nudge is off unless
 * the session (or the worker itself) advertises the `nudge` capability, or the
 * operator's session lists the worker's host in `nudge_hosts`, so no surface
 * offers a control the server would reject.
 */
export function canNudge(session: unknown, worker: { host: string }): boolean {
  const hosts =
    session && typeof session === "object"
      ? (session as Row).nudge_hosts
      : undefined;
  return (
    capabilityOn(session, "nudge") ||
    capabilityOn(worker, "nudge") ||
    (Array.isArray(hosts) && hosts.includes(worker.host))
  );
}

/** One activity event's identity, so a send knows which events predate it. */
export const eventKey = (event: Row) =>
  [
    event.message_id ?? event.id ?? "",
    event.timestamp ?? "",
    event.kind ?? "",
    event.label ?? "",
    event.preview ?? "",
  ].join("\u0000");

const normalized = (text: unknown) =>
  String(text ?? "")
    .replace(/\s+/g, " ")
    .trim();
const messageIdOf = (response: unknown): string | null => {
  const row = (response ?? {}) as Row;
  const id = row.message_id ?? row.nudge_id;
  return typeof id === "string" || typeof id === "number" ? String(id) : null;
};

export interface SentNudge {
  text: string;
  /** The server-issued message id, when the response carries one. */
  id: string | null;
  /** Events already in the feed before the send; they never confirm it. */
  before: Set<string>;
}

/** A fresh idempotency key for one nudge. Retries of the same send reuse it. */
const newClientMessageId = () =>
  typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `n-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;

/**
 * True when an activity event acknowledges this nudge: an event carrying a
 * message id confirms only when it is this nudge's id; an event without one
 * confirms only as a new user event whose whole text equals the message.
 * Never a substring match.
 */
export function acknowledgesNudge(event: Row, sent: SentNudge): boolean {
  const eventId = event.message_id ?? event.nudge_id;
  if (eventId !== undefined && eventId !== null && eventId !== "")
    return sent.id !== null && String(eventId) === sent.id;
  return (
    event.kind === "user" &&
    !sent.before.has(eventKey(event)) &&
    normalized(event.preview) === normalized(sent.text)
  );
}

const NO_EVENTS: Row[] = [];

export interface NudgeSender {
  delivery: Delivery;
  /** Send trimmed, non-empty text. Callers validate their own size bound. */
  submit: (text: string) => void;
  /** The text the last send carried, so Retry shows what it resends. */
  sentText: () => string | undefined;
}

/**
 * Send nudges to one worker. Delivered needs an explicit acknowledgement: in
 * the response, or a later activity event carrying the message id (or exactly
 * its text). Without activity events only the response can confirm.
 */
export function useNudgeSender(
  workerKey: string,
  mode: DeliveryMode,
  events: Row[] = NO_EVENTS,
): NudgeSender {
  const delivery = useDelivery(mode);
  const sent = useRef<SentNudge | null>(null);
  const { confirm, phase } = delivery;
  useEffect(() => {
    const last = sent.current;
    if (!last || !["sending", "slow", "sent", "unknown"].includes(phase))
      return;
    if (events.some((event) => acknowledgesNudge(event, last))) confirm();
  }, [events, phase, confirm]);
  const submit = (raw: string) => {
    const text = raw.trim();
    if (!text) return;
    const record: SentNudge = {
      text,
      id: null,
      before: new Set(events.map(eventKey)),
    };
    sent.current = record;
    let clientMessageId = newClientMessageId();
    let refused = false;
    void delivery.send(async () => {
      // A `failed` receipt means nothing was written, so Retry is a new
      // nudge. After a lost response or `unknown`, the same id makes the
      // server replay its receipt instead of typing the prompt twice.
      if (refused) clientMessageId = newClientMessageId();
      const response = await postJson(
        `/api/workers/${encodeURIComponent(workerKey)}/nudge`,
        { text, client_message_id: clientMessageId },
      );
      record.id = messageIdOf(response);
      refused = response.status === "failed";
      return response;
    });
  };
  return { delivery, submit, sentText: () => sent.current?.text };
}
