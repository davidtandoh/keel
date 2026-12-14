import { label, object, type Row } from "./model";
/** Locate a delivery loop on the stage pipeline from its phase evidence. */
export function loopStage(loop: Row): {
  stage: string;
  blocked: boolean;
  completed: boolean;
} {
  const phase = object(loop.phase);
  const kind = label(phase.kind, label(loop.stage, ""));
  const blocked =
    /paused|awaiting|blocked/.test(kind) ||
    /blocked|paused/.test(label(loop.state, ""));
  const completed =
    /complete|done|merged/.test(kind) ||
    /complete|done|merged/.test(label(loop.state, ""));
  let cursor = phase;
  let current = kind;
  for (let depth = 0; depth < 4 && current !== "awaiting_human"; depth += 1) {
    const next = object(cursor.previous_phase ?? cursor.resume_phase);
    const nextKind = label(next.kind, "");
    if (!nextKind) break;
    cursor = next;
    current = nextKind;
  }
  const stage = /planning|spec/.test(current)
    ? "spec"
    : /building|repairing|build/.test(current)
      ? "build"
      : /cross_model_q_?a|preservation_gate|review/.test(current)
        ? "review"
        : /complete|ship/.test(current)
          ? "ship"
          : /awaiting_human|human/.test(current)
            ? "human"
            : /envelope/.test(current)
              ? "envelope"
              : "unknown";
  return { stage, blocked, completed };
}
