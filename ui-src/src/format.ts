// Number, time and shell formatting shared by every panel.
export const GIB = 1024 ** 3;
export const MIB = 1024 ** 2;
export const gib = (bytes: number | null | undefined) =>
  bytes == null ? "Unavailable" : `${(bytes / GIB).toFixed(1)} GiB`;
export const mib = (bytes: number) => `${(bytes / MIB).toFixed(1)} MiB`;
export const storage = (bytes: number) =>
  bytes >= GIB
    ? gib(bytes)
    : bytes >= MIB
      ? mib(bytes)
      : `${(bytes ?? 0).toLocaleString()} B`;
export const plural = (count: number, word: string) =>
  `${count} ${word}${count === 1 ? "" : "s"}`;
export const words = (text: string) => String(text ?? "").replaceAll("_", " ");
export const short = (text: string, limit = 26) =>
  text.length > limit ? `${text.slice(0, limit - 1)}…` : text;
export const stamp = (utc?: string | null) =>
  utc ? utc.replace("T", " ").slice(0, 16) : "time unknown";
export const took = (ms?: number | null) =>
  ms == null
    ? "–"
    : ms >= 1000
      ? `${(ms / 1000).toFixed(1)} s`
      : `${Math.round(ms)} ms`;
export const runTone = (status: string) =>
  /fail|error/.test(status)
    ? "bad"
    : /succe|ok|complete/.test(status)
      ? "good"
      : /run|queue/.test(status)
        ? "warn"
        : "";
/** Quote one argument for display in a copyable shell command. */
export const shellWord = (arg: string) =>
  /^[\w./:=@%+-]+$/.test(arg) ? arg : `'${arg.replaceAll("'", "'\\''")}'`;

const CRON_MONTHS: Record<string, string> = {
  jan: "1",
  feb: "2",
  mar: "3",
  apr: "4",
  may: "5",
  jun: "6",
  jul: "7",
  aug: "8",
  sep: "9",
  oct: "10",
  nov: "11",
  dec: "12",
};
const CRON_DAYS: Record<string, string> = {
  sun: "0",
  mon: "1",
  tue: "2",
  wed: "3",
  thu: "4",
  fri: "5",
  sat: "6",
};
// Expand one five-field cron expression into the minutes it fires, in UTC.
function cronField(
  expression: string,
  low: number,
  high: number,
  names?: Record<string, string>,
) {
  const normalized = names
    ? expression.replace(
        /[a-z]{3}/gi,
        (token) => names[token.toLowerCase()] ?? token,
      )
    : expression;
  const hits = new Set<number>();
  for (const part of normalized.split(",")) {
    const match = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(part);
    if (!match) return null;
    const from = match[1] === "*" ? low : Number(match[1]);
    const to =
      match[1] === "*"
        ? high
        : match[2]
          ? Number(match[2])
          : match[3]
            ? high
            : from;
    const step = Number(match[3] ?? 1);
    if (!step || from < low || to > high) return null;
    for (let value = from; value <= to; value += step) hits.add(value);
  }
  return hits;
}

/** Firing positions of a cron expression as fractions of the window, or null when it does not parse. */
export function cronFirings(cron: string, start: number, hours: number) {
  const fields = cron.trim().split(/\s+/);
  if (fields.length !== 5) return null;
  const [minute, hour, day, month, weekday] = (
    [
      [0, 59, undefined],
      [0, 23, undefined],
      [1, 31, undefined],
      [1, 12, CRON_MONTHS],
      [0, 7, CRON_DAYS],
    ] as [number, number, Record<string, string> | undefined][]
  ).map(([low, high, names], index) =>
    cronField(fields[index], low, high, names),
  );
  if (!minute || !hour || !day || !month || !weekday) return null;
  if (weekday.has(7)) weekday.add(0);
  const anyDay = fields[2] === "*",
    anyWeekday = fields[4] === "*";
  const firings: number[] = [];
  for (let offset = 0; offset < hours * 60; offset += 1) {
    const at = new Date(start + offset * 60000);
    if (
      !minute.has(at.getUTCMinutes()) ||
      !hour.has(at.getUTCHours()) ||
      !month.has(at.getUTCMonth() + 1)
    )
      continue;
    const onDay = day.has(at.getUTCDate()),
      onWeekday = weekday.has(at.getUTCDay());
    // Standard cron treats restricted day fields as alternatives.
    if (anyDay || anyWeekday ? onDay && onWeekday : onDay || onWeekday)
      firings.push(offset / (hours * 60));
  }
  return firings;
}
