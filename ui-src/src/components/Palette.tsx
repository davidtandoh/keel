// The ⌘K search palette. Local commands filter as you type; an optional
// remote search adds bounded, redacted session hits after a short pause.
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { VIEWS, type ViewId } from "../console/store";
import { fuzzyMatch } from "../model";
export interface PaletteItem {
  id: string;
  label: string;
  detail: string;
  run: () => void;
}

/** Keep the first item for each id, so no entry is listed twice. */
export function uniqueById<T extends { id: string }>(items: T[]): T[] {
  const seen = new Set<string>();
  return items.filter((item) => !seen.has(item.id) && seen.add(item.id));
}

/** One palette entry per workspace, keyed by view id. */
export function workspaceItems(show: (view: ViewId) => void): PaletteItem[] {
  return uniqueById(
    VIEWS.map(([id, label], index) => ({
      id: `view-${id}`,
      label,
      detail: index < 9 ? `Workspace · key ${index + 1}` : "Workspace",
      run: () => show(id),
    })),
  );
}
/** Pause after the last keystroke before the remote search runs. */
const SEARCH_DEBOUNCE_MS = 220;
export function Palette({
  items,
  open,
  onOpenChange,
  search,
}: {
  items: PaletteItem[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  search?: (query: string) => Promise<PaletteItem[]>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const node = dialog.current;
    if (!node || node.open === open) return;
    if (open) node.showModal();
    else node.close();
  }, [open]);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState(0);
  const [remote, setRemote] = useState<PaletteItem[]>([]);
  const [note, setNote] = useState("");
  const local = uniqueById(items)
    .filter((item) => fuzzyMatch(`${item.label} ${item.detail}`, query))
    .slice(0, 30);
  const matches = uniqueById([...local, ...remote]);
  useEffect(() => {
    setQuery("");
    setSelected(0);
  }, [open]);
  useEffect(() => {
    setRemote([]);
    const needle = query.trim();
    if (!open || !search || !needle) return setNote("");
    let live = true;
    setNote("Searching sessions…");
    const timer = window.setTimeout(() => {
      search(needle)
        .then((hits) => {
          if (!live) return;
          setRemote(hits);
          setNote(
            `${hits.length} session ${hits.length === 1 ? "hit" : "hits"}`,
          );
        })
        // A query without a word is rejected. The local results stay.
        .catch(
          () => live && setNote("Session search needs at least one word."),
        );
    }, SEARCH_DEBOUNCE_MS);
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
    // The search function is stable for one open palette.
  }, [query, open]);
  const choose = (index: number) => {
    const item = matches[index];
    if (item) {
      onOpenChange(false);
      item.run();
    }
  };
  return (
    <dialog
      ref={dialog}
      className="palette"
      aria-labelledby="palette-title"
      aria-describedby="palette-description"
      onCancel={(event) => {
        event.preventDefault();
        onOpenChange(false);
      }}
      onClick={(event) => {
        if (event.target !== event.currentTarget) return;
        const { left, right, top, bottom } =
          event.currentTarget.getBoundingClientRect();
        if (
          event.clientX < left ||
          event.clientX >= right ||
          event.clientY < top ||
          event.clientY >= bottom
        )
          onOpenChange(false);
      }}
    >
      <div className="palette-head">
        <h2 id="palette-title" className="sr-only">
          Search the console
        </h2>
        <p id="palette-description" className="sr-only">
          Workspaces, hosts, workers, projects, decisions and redacted session
          turns
        </p>
        <input
          autoFocus
          type="search"
          maxLength={120}
          autoComplete="off"
          placeholder="Search workspaces, hosts, workers, projects and sessions"
          aria-label="Search commands"
          role="combobox"
          aria-expanded="true"
          aria-controls="palette-results"
          aria-activedescendant={
            matches[selected] ? `option-${selected}` : undefined
          }
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setSelected(0);
          }}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown" || e.key === "ArrowUp") {
              e.preventDefault();
              setSelected((n) =>
                Math.max(
                  0,
                  Math.min(
                    matches.length - 1,
                    n + (e.key === "ArrowDown" ? 1 : -1),
                  ),
                ),
              );
            }
            if (e.key === "Escape") {
              e.preventDefault();
              onOpenChange(false);
              return;
            }
            if (e.key === "Enter") {
              e.preventDefault();
              choose(selected);
            }
          }}
        />
        <button
          type="button"
          title="Close (Esc)"
          onClick={() => onOpenChange(false)}
        >
          Esc
        </button>
      </div>
      <div
        id="palette-results"
        className="palette-results scroll"
        role="listbox"
      >
        {matches.map((item, i) => (
          <button
            id={`option-${i}`}
            key={item.id}
            type="button"
            className={`row ${i === selected ? "is-active" : ""}`}
            role="option"
            aria-selected={i === selected}
            onClick={() => choose(i)}
          >
            <span className="row-top">
              <span>{item.label}</span>
            </span>
            <span className="hint">{item.detail}</span>
          </button>
        ))}
        {!matches.length && <p className="empty">No matching commands.</p>}
      </div>
      <p className="hint palette-foot" role="status">
        {note || "↑ ↓ to move · Enter to open · previews are redacted"}
      </p>
    </dialog>
  );
}
