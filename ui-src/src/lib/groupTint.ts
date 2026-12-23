// Stable per-machine group tints (P2-5, decision D6). A tint is a secondary
// cue only: every tinted item still shows the machine name and a state glyph.

/** The number of `--group-N` tokens in tokens.css. */
export const GROUP_COUNT = 8;
/** The background tint strength. Spec: 3–6%, never more. */
export const GROUP_TINT_PERCENT = 5;

/** FNV-1a: a small, stable string hash. */
export function hashId(id: string): number {
  let hash = 0x811c9dc5;
  for (let index = 0; index < id.length; index += 1) {
    hash ^= id.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

/** Where machine → tint assignments are remembered, per browser. */
export const TINT_STORE_KEY = "keel.group-tints";

let assigned: Map<string, number> | null = null;

function load(): Map<string, number> {
  if (assigned) return assigned;
  assigned = new Map();
  try {
    const raw = JSON.parse(
      globalThis.localStorage?.getItem(TINT_STORE_KEY) ?? "{}",
    ) as Record<string, unknown>;
    for (const [id, slot] of Object.entries(raw ?? {}))
      if (
        Number.isInteger(slot) &&
        Number(slot) >= 0 &&
        Number(slot) < GROUP_COUNT
      )
        assigned.set(id, Number(slot));
  } catch {
    // A corrupt or unavailable store starts fresh.
  }
  return assigned;
}

function save(map: Map<string, number>) {
  try {
    globalThis.localStorage?.setItem(
      TINT_STORE_KEY,
      JSON.stringify(Object.fromEntries(map)),
    );
  } catch {
    // Storage is a cache; tints still work for this session without it.
  }
}

/** Forget every remembered assignment (tests and a full reset). */
export function resetGroupTints() {
  assigned = new Map();
  try {
    globalThis.localStorage?.removeItem(TINT_STORE_KEY);
  } catch {
    // Nothing to clear.
  }
}

/**
 * Give each machine a colour index that never changes while it stays known.
 * A machine keeps the slot it was first given (remembered per browser), so a
 * machine joining or leaving never recolours the others. A newly seen machine
 * prefers its hash slot and otherwise takes the first slot no present machine
 * uses, so up to eight machines never share a tint. New machines are placed
 * in name order, so input order does not matter. Beyond eight, slots repeat by
 * hash.
 */
export function allocateGroupTints(ids: Iterable<string>): Map<string, number> {
  const unique = [...new Set(ids)].filter(Boolean).sort();
  const memory = load();
  const result = new Map<string, number>();
  const used = new Set<number>();
  // Present machines keep their remembered slots, unless two remembered
  // machines collide (one was reassigned while the other was away).
  const fresh: string[] = [];
  for (const id of unique) {
    const slot = memory.get(id);
    if (slot !== undefined && !used.has(slot)) {
      used.add(slot);
      result.set(id, slot);
    } else fresh.push(id);
  }
  let changed = false;
  for (const id of fresh) {
    const preferred = hashId(id) % GROUP_COUNT;
    let slot = preferred;
    if (used.size < GROUP_COUNT) {
      for (let step = 0; used.has(slot) && step < GROUP_COUNT; step += 1)
        slot = (slot + 1) % GROUP_COUNT;
    }
    used.add(slot);
    result.set(id, slot);
    if (memory.get(id) !== slot) {
      memory.set(id, slot);
      changed = true;
    }
  }
  if (changed) save(memory);
  return result;
}

/** The class that selects one machine's tint, or none for an unknown machine. */
export const groupClass = (tints: Map<string, number>, id: string): string =>
  tints.has(id) ? `group-${tints.get(id)}` : "";
