// Workspace 1: the fleet floor. A flat map answers "is everything fine?"; the
// 3D stage is one click away and mounts only while it is open.
import { useEffect, useMemo, useRef, useState } from "react";
import { brandId } from "../components/BrandMark";
import { Layers } from "lucide-react";
import {
  controlPlaneLabel,
  providers,
  statusCommand,
  traceStore,
  type Api,
} from "../console/model";
import { openHost, pickFloor } from "../console/inspectors";
import { useConsole } from "../console/store";
import { AddMachineModal } from "../components/AddMachineModal";
import { DomainIcon } from "../components/icons";
import { connectionMode, hostOs, machineTints } from "../components/PeerHealth";
import { RunAction } from "../components/RunAction";
import { StatusIcon } from "../components/TraceStatus";
import { isWorker, persist, stored } from "../model";
import { scopedWorkers } from "./Workers";
import { createFloorStage, type LayerName } from "../stage/stageEngine";
import { fleetVerdict, FloorMap, hostStatus } from "./FloorMap";
import { fleetHeadlineFor, floorVerdict } from "../console/headline";

/** Each row doubles as the colour key, so the canvas carries no legend. */
const LAYERS: {
  name: LayerName;
  label: string;
  note: string;
  keys: string[];
  on: boolean;
}[] = [
  {
    name: "ssh",
    label: "Remote control",
    note: "SSH and control plane links",
    keys: ["ssh", "control"],
    on: true,
  },
  {
    name: "trace",
    label: "Traces",
    note: "Agent activity sent between machines",
    keys: ["trace"],
    on: true,
  },
  {
    name: "alerts",
    label: "Alerts",
    note: "Sign-in issues and advisor findings",
    keys: [],
    on: true,
  },
  {
    name: "quota",
    label: "AI provider limits",
    note: "Quota left with each provider",
    keys: ["egress"],
    on: false,
  },
  {
    name: "boundaries",
    label: "Private network",
    note: "What stays inside your tailnet",
    keys: ["boundary"],
    on: false,
  },
];
type Mode = "2d" | "3d";
const MODE_KEY = "keel.floor.view";

function LayersMenu({
  layers,
  onToggle,
  iso,
  onIso,
}: {
  layers: Record<string, boolean>;
  onToggle: (name: LayerName) => void;
  iso: boolean;
  /** Present only in 3D, where the projection can change. */
  onIso?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open]);
  return (
    <div
      ref={root}
      className="floor-layers"
      onBlur={(event) => {
        if (event.relatedTarget && !root.current?.contains(event.relatedTarget))
          setOpen(false);
      }}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        // Escape closes the menu before it reaches the drawer or the stage.
        event.stopPropagation();
        setOpen(false);
        trigger.current?.focus();
      }}
    >
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-controls="floor-layers-menu"
        onClick={() => setOpen(!open)}
      >
        <Layers size={14} aria-hidden="true" />
        Layers
      </button>
      <div
        id="floor-layers-menu"
        className="floor-menu"
        role="group"
        aria-label="Layers"
        hidden={!open}
      >
        {LAYERS.map(({ name, label, note, keys }) => (
          <label key={name}>
            <input
              type="checkbox"
              checked={layers[name]}
              onChange={() => onToggle(name)}
            />
            <span>
              {label}
              <span className="hint">{note}</span>
            </span>
            <span className="floor-keys" aria-hidden="true">
              {keys.map((key) => (
                <i key={key} className={`key key-${key}`} />
              ))}
            </span>
          </label>
        ))}
        {onIso && (
          <label className="floor-menu-view">
            <input type="checkbox" checked={iso} onChange={onIso} />
            <span>
              Isometric camera
              <span className="hint">Press Space to switch</span>
            </span>
          </label>
        )}
      </div>
    </div>
  );
}

/** The harnesses with a worker on each host, from the last worker scan. */
function runningHarnesses(report: Api | null): Record<string, string[]> {
  const byHost: Record<string, string[]> = {};
  const roster: unknown[] = Array.isArray(report?.workers)
    ? report.workers
    : [];
  for (const worker of roster.filter(isWorker)) {
    const seen = (byHost[worker.host] ??= []);
    const id = brandId(worker.harness);
    if (!seen.includes(id)) seen.push(id);
  }
  return byHost;
}

export function FloorView() {
  const c = useConsole();
  const latest = useRef(c);
  latest.current = c;
  const gl = useRef<HTMLCanvasElement>(null);
  const ink = useRef<HTMLCanvasElement>(null);
  const entered = useRef(false);
  const [mode, setMode] = useState<Mode>(() =>
    stored(MODE_KEY, "2d") === "3d" ? "3d" : "2d",
  );
  const [focused, setFocused] = useState<string | null>(null);
  const [iso, setIso] = useState(false);
  const [adding, setAdding] = useState(false);
  const [layers, setLayers] = useState<Record<string, boolean>>(() =>
    Object.fromEntries(LAYERS.map(({ name, on }) => [name, on])),
  );
  const { stage, floor, view, theme, e } = c;
  const is3d = mode === "3d";
  // The open host inspector marks its card, wherever it was opened from.
  const selected =
    c.drawer?.eyebrow === "Host engine bay" ? c.drawer.title : null;

  // The stage starts fresh on every visit to 3D, so the effects below replay
  // the model, layers and projection into it.
  useEffect(() => {
    if (!is3d || !gl.current || !ink.current) return;
    const engine = createFloorStage(gl.current, ink.current, {
      pick: (kind, id) => pickFloor(latest.current, kind, id),
      focus: setFocused,
    });
    stage.current = engine;
    entered.current = false;
    return () => {
      engine.destroy();
      stage.current = null;
      setFocused(null);
    };
  }, [stage, is3d]);
  useEffect(() => {
    for (const { name } of LAYERS) stage.current?.setLayer(name, layers[name]);
  }, [layers, stage, is3d]);
  useEffect(() => {
    if (!floor || !stage.current) return;
    stage.current.setModel(floor);
    // A single machine opens straight into its engine bay, once per visit.
    if (floor.hosts.length === 1 && !entered.current) {
      entered.current = true;
      stage.current.focus(floor.hosts[0].id);
    }
  }, [floor, stage, is3d]);
  useEffect(() => stage.current?.setMode(iso), [iso, stage, is3d]);
  useEffect(
    () => stage.current?.setActive(view === "floor"),
    [view, stage, is3d],
  );
  useEffect(() => stage.current?.theme(), [theme, stage, is3d]);

  useEffect(() => {
    if (view !== "floor" || !is3d) return;
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as Element;
      if (
        event.key !== " " ||
        event.metaKey ||
        event.ctrlKey ||
        event.altKey ||
        target.closest?.(
          "button, a, summary, input, textarea, select, [role=button], [role=dialog]",
        )
      )
        return;
      event.preventDefault();
      setIso((current) => !current);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [view, is3d]);

  const hosts = floor?.hosts ?? [];
  const links = floor?.links ?? [];
  const os = Object.fromEntries(hosts.map(({ id }) => [id, hostOs(e, id)]));
  const active = useMemo(() => runningHarnesses(e.workers), [e.workers]);
  const workerCounts = useMemo(() => {
    const counts: Record<string, number> = {};
    // The same factory-scoped roster Workers shows, so a jump never
    // promises workers the filtered page will not list.
    for (const worker of scopedWorkers(c))
      counts[worker.host] = (counts[worker.host] ?? 0) + 1;
    return counts;
  }, [c]);
  const tints = useMemo(
    () => machineTints(e, Object.keys(workerCounts)),
    [e, workerCounts],
  );
  const modes = Object.fromEntries(
    hosts.map(({ id }) => [id, connectionMode(e, id)]),
  );
  const topology = e.shell?.topology;
  const [verdict, verdictTone] = floorVerdict(
    fleetVerdict(hosts),
    fleetHeadlineFor(c),
  );
  const choose = (next: Mode) => {
    persist(MODE_KEY, next);
    setMode(next);
  };
  const grow = () =>
    c.open("Grow your fleet", "Add a machine", (c) => (
      <>
        <p>
          Keel watches one machine now. Connect another over SSH and it joins
          this map. Nothing changes until you confirm the plan.
        </p>
        <h3>1 · Set up this machine</h3>
        {c.e.shell?.meta?.config_loaded ? (
          <p className="floor-done">
            <StatusIcon tone="good" />
            Done. Keel has a fleet file for this machine.
          </p>
        ) : (
          <RunAction
            label="Open setup"
            onOpen={() => c.openSetupHub?.()}
            command="keel init --write"
          />
        )}
        <h3>2 · Connect another machine</h3>
        <RunAction
          label="Find a machine"
          icon="network"
          onOpen={() => setAdding(true)}
          command="keel host add --config fleet.yaml --id ID --profile linux-worker --ssh HOST"
        />
        <h3>3 · Check the fleet</h3>
        <RunAction
          label="Check machines"
          source="status"
          command={statusCommand}
        />
      </>
    ));

  return (
    <section
      id="floor"
      className="view view-floor"
      aria-label="Floor"
      hidden={view !== "floor"}
    >
      {is3d ? (
        <div id="topology-map" className="stage">
          <canvas ref={gl} className="stage-canvas" aria-hidden="true" />
          <canvas
            ref={ink}
            className="stage-canvas ink-layer"
            tabIndex={0}
            role="application"
            aria-label="Interactive 3D fleet floor"
            aria-describedby="floor-help"
          />
        </div>
      ) : floor ? (
        <FloorMap
          model={floor}
          layers={layers}
          selected={selected}
          os={os}
          active={active}
          onPick={(kind, id) => pickFloor(c, kind, id)}
          onAdd={grow}
          tints={tints}
          modes={modes}
          workers={workerCounts}
          onWorkers={c.showWorkersOn}
        />
      ) : (
        <p className="fm-empty hint">Loading your machines…</p>
      )}
      <div className="hud hud-top">
        {floor && (
          <h2 className="floor-verdict">
            <StatusIcon tone={verdictTone} />
            {verdict}
          </h2>
        )}
        <div className="floor-tools">
          {is3d && hosts.length === 1 && (
            <button type="button" onClick={grow}>
              <DomainIcon name="create" />
              Add a machine
            </button>
          )}
          {is3d && (
            <button type="button" onClick={() => stage.current?.focus(null)}>
              {focused && hosts.length > 1 ? "Back to fleet" : "Fit view"}
            </button>
          )}
          <LayersMenu
            layers={layers}
            onToggle={(name) => setLayers({ ...layers, [name]: !layers[name] })}
            iso={iso}
            onIso={is3d ? () => setIso(!iso) : undefined}
          />
          <div className="floor-switch" role="group" aria-label="Floor view">
            <button
              type="button"
              aria-pressed={!is3d}
              onClick={() => choose("2d")}
            >
              Map
            </button>
            <button
              type="button"
              aria-pressed={is3d}
              onClick={() => choose("3d")}
            >
              3D
            </button>
          </div>
        </div>
      </div>
      {is3d && (
        <div className="hud hud-bottom">
          <div
            className="chips floor-fly"
            role="group"
            aria-label="Fly to host"
          >
            {hosts.map((host) => {
              const [word, tone] = hostStatus(host);
              return (
                <button
                  key={host.id}
                  type="button"
                  aria-label={`Fly to ${host.id}, ${word}`}
                  aria-pressed={focused === host.id}
                  onClick={() => {
                    stage.current?.focus(host.id);
                    stage.current?.select("host", host.id);
                    openHost(c, host.id);
                  }}
                >
                  <StatusIcon tone={tone} />
                  {host.title}
                </button>
              );
            })}
          </div>
        </div>
      )}
      <p id="floor-help" className="sr-only">
        Drag to orbit, scroll to zoom, and double-click a host to fly into its
        engine bay. Arrow keys orbit and plus or minus zoom. The host buttons
        below the stage reach every host from the keyboard.
      </p>
      <details className="reading">
        <summary>Text view</summary>
        <ul>
          {topology?.control_plane && (
            <li>
              {controlPlaneLabel(topology.control_plane)} on{" "}
              {topology.control_plane.host} via{" "}
              {topology.control_plane.exposure === "tailscale-serve"
                ? "Tailscale Serve"
                : "loopback"}
              .
            </li>
          )}
          {links.map((link, index) =>
            link.type === "ssh" ? (
              <li key={index}>
                Execution · {link.from} reaches {link.to} over SSH, one way.
                {link.paused ? ` ${link.tip[2]}.` : ""}
              </li>
            ) : link.type === "trace" ? (
              <li key={index}>
                Observation · {link.from} sends {link.label} to {link.to} ·{" "}
                {traceStore(topology.tracing)}.
              </li>
            ) : null,
          )}
          {topology?.tracing && !links.some(({ type }) => type === "trace") && (
            <li>
              Observation · {topology.tracing.primary_host} is the trace store.
              No remote exporters declared.
            </li>
          )}
          {hosts.map((host) => (
            <li key={host.id}>Host · {host.summary}.</li>
          ))}
          {providers(e).map((provider) => (
            <li key={provider.id}>
              Provider · {provider.label}, {provider.reading}.
            </li>
          ))}
        </ul>
      </details>
      <AddMachineModal
        open={adding}
        onOpenChange={setAdding}
        interactive={e.session?.interactive === true}
        onAdded={() => c.refresh(true)}
      />
    </section>
  );
}
