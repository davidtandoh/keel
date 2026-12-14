// Workspace 1: the full-viewport fleet floor with its floating drafting furniture.
import { useEffect, useRef, useState } from "react";
import { plural } from "../format";
import { traceStore, providers } from "../console/model";
import { openHost, pickFloor } from "../console/inspectors";
import { useConsole } from "../console/store";
import { Command } from "../components/kit";
import { createFloorStage, type LayerName } from "../stage/stageEngine";

const LAYER_CHIPS: [LayerName, string][] = [
  ["boundaries", "Boundaries"],
  ["ssh", "SSH Control"],
  ["trace", "Trace Streams"],
  ["quota", "Quota & Load"],
  ["alerts", "Advisor Alerts"],
];

export function FloorView() {
  const c = useConsole();
  const latest = useRef(c);
  latest.current = c;
  const gl = useRef<HTMLCanvasElement>(null);
  const ink = useRef<HTMLCanvasElement>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const [iso, setIso] = useState(false);
  const [layers, setLayers] = useState<Record<string, boolean>>(() =>
    Object.fromEntries(LAYER_CHIPS.map(([name]) => [name, true])),
  );
  const zoomed = useRef(false);
  const { stage, floor, view, theme, e } = c;

  useEffect(() => {
    if (!gl.current || !ink.current) return;
    const engine = createFloorStage(gl.current, ink.current, {
      pick: (kind, id) => pickFloor(latest.current, kind, id),
      focus: setFocused,
    });
    stage.current = engine;
    return () => {
      engine.destroy();
      stage.current = null;
    };
  }, [stage]);
  useEffect(() => {
    if (floor) stage.current?.setModel(floor);
  }, [floor, stage]);
  useEffect(() => stage.current?.setActive(view === "floor"), [view, stage]);
  useEffect(() => stage.current?.theme(), [theme, stage]);
  // Day 0: a single host opens straight into its engine bay.
  useEffect(() => {
    if (floor?.hosts.length === 1 && !zoomed.current) {
      zoomed.current = true;
      stage.current?.focus(floor.hosts[0].id);
    }
  }, [floor, stage]);

  const toggleProjection = () =>
    setIso((current) => {
      stage.current?.setMode(!current);
      return !current;
    });
  useEffect(() => {
    if (view !== "floor") return;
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
      toggleProjection();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [view]);

  const hosts = floor?.hosts ?? [];
  const links = floor?.links ?? [];
  const topology = e.shell?.topology;
  const online = (e.status?.hosts ?? []).filter(
    (host: { data?: unknown }) => host.data,
  ).length;
  const day0 = () =>
    c.open("Day 0 · rung 1", "Add a host", () => (
      <>
        <p>
          This floor has one host, so the console opens inside its engine bay.
          Declare more hosts in fleet.yaml to grow the fleet.
        </p>
        <h3>1 · Write a manifest for this host</h3>
        <Command text="keel init --profile laptop" />
        <h3>2 · Preview a new host entry</h3>
        <Command text="keel host add --help" />
        <h3>3 · Serve the fleet</h3>
        <Command text="keel ui --config fleet.yaml" />
      </>
    ));

  return (
    <section
      id="floor"
      className="view view-floor"
      aria-label="Floor"
      hidden={view !== "floor"}
    >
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
      <div className="hud hud-top">
        <div className="hud-left">
          <nav className="crumbs" aria-label="Zoom level">
            <button type="button" onClick={() => stage.current?.focus(null)}>
              Fleet
            </button>
            {focused && (
              <>
                <span aria-hidden="true">›</span>
                <span className="crumb-host" aria-current="true">
                  {focused}
                </span>
              </>
            )}
          </nav>
          <button
            type="button"
            aria-pressed={iso}
            title="Toggle projection (Space)"
            onClick={toggleProjection}
          >
            Iso ↔ 3D
          </button>
          <button type="button" onClick={() => stage.current?.focus(null)}>
            Fit view
          </button>
          {hosts.length === 1 && (
            <button type="button" className="day0" onClick={day0}>
              Day 0 · one host · Add Host / fleet.yaml
            </button>
          )}
        </div>
        <div className="chips" role="group" aria-label="Stage layers">
          {LAYER_CHIPS.map(([name, label]) => (
            <button
              key={name}
              type="button"
              aria-pressed={layers[name]}
              onClick={() => {
                stage.current?.setLayer(name, !layers[name]);
                setLayers({ ...layers, [name]: !layers[name] });
              }}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
      <div className="hud hud-bottom">
        <div className="titleblock">
          <span className="eyebrow">Fleet floor · sheet 1</span>
          <span className="mono">
            {e.status
              ? `${online} / ${hosts.length} hosts online`
              : `${plural(hosts.length, "host")} declared`}
          </span>
          <span className="mono">
            {iso ? "Isometric projection" : "3D perspective"}
          </span>
        </div>
        <div className="chips rail" role="group" aria-label="Fly to host">
          {hosts.map((host) => (
            <button
              key={host.id}
              type="button"
              className={host.badge?.[1] ?? host.outline}
              aria-label={`Fly to ${host.summary}`}
              onClick={() => {
                stage.current?.focus(host.id);
                stage.current?.select("host", host.id);
                openHost(c, host.id);
              }}
            >
              {host.title}
              {host.badge && (
                <b className={`count ${host.badge[1]}`}>{host.issues.length}</b>
              )}
            </button>
          ))}
        </div>
        <div className="legend">
          <span>
            <i className="key key-control" />
            Control plane
          </span>
          <span>
            <i className="key key-ssh" />
            SSH exec, one way
          </span>
          <span>
            <i className="key key-raw" />
            Raw trace
          </span>
          <span>
            <i className="key key-trace" />
            Redacted trace
          </span>
          <span>
            <i className="key key-egress" />
            Provider egress
          </span>
        </div>
      </div>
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
              Control plane · Omnigent on {topology.control_plane.omnigent_host}{" "}
              via{" "}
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
                {link.paused ? " Dispatch paused." : ""}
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
    </section>
  );
}
