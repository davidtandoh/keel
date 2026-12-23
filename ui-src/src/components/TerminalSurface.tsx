import { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { terminalDocument } from "./terminalDocument";
import { TerminalSession } from "./terminalSession";
import { object } from "../model";
interface Props {
  workerId: string;
  writeEnabled: boolean;
  onDisconnect: () => void;
}
export default function TerminalSurface({
  workerId,
  writeEnabled,
  onDisconnect,
}: Props) {
  const element = useRef<HTMLDivElement>(null);
  const session = useRef<TerminalSession>();
  const terminal = useRef<Terminal>();
  const disconnect = useRef(onDisconnect);
  disconnect.current = onDisconnect;
  const [attempt, setAttempt] = useState(0);
  const [status, setStatus] = useState("Connecting in Watch Mode");
  useEffect(() => {
    if (!element.current) return;
    const scopedDocument = terminalDocument(document);
    const readTheme = () => {
      const cs = getComputedStyle(document.documentElement);
      return {
        background: cs.getPropertyValue("--bg").trim() || "#0e131b",
        foreground: cs.getPropertyValue("--text").trim() || "#dbe5f2",
      };
    };
    const term = new Terminal({
      documentOverride: scopedDocument.document,
      disableStdin: true,
      scrollback: 500,
      cols: 80,
      rows: 24,
      fontSize: 12,
      theme: readTheme(),
      allowProposedApi: false,
    });
    const themeObserver = new MutationObserver(() => {
      term.options.theme = readTheme();
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(element.current);
    terminal.current = term;
    const url = new URL(
      `/api/workers/${encodeURIComponent(workerId)}/terminal`,
      location.href,
    );
    url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(url);
    socket.binaryType = "arraybuffer";
    const bridge = new TerminalSession((data) => {
      if (
        socket.readyState === WebSocket.OPEN &&
        socket.bufferedAmount < 256 * 1024
      )
        socket.send(data);
    });
    session.current = bridge;
    let queued = 0;
    let disposed = false;
    const resize = () => {
      if (!disposed) {
        fit.fit();
        bridge.resize(term.cols, term.rows);
      }
    };
    const observer = new ResizeObserver(resize);
    observer.observe(element.current);
    socket.onopen = () => {
      setStatus("Watch Mode · input locked");
      resize();
    };
    socket.onmessage = (event) => {
      if (event.data instanceof ArrayBuffer) {
        queued += event.data.byteLength;
        if (queued > 256 * 1024) {
          socket.close(1009, "Output budget exceeded");
          return;
        }
        const bytes = new Uint8Array(event.data);
        term.write(bytes, () => {
          queued -= bytes.byteLength;
        });
      } else {
        try {
          const message = object(JSON.parse(String(event.data).slice(0, 4096)));
          if (message.type === "mode_change") {
            bridge.mode(message.write_enabled === true);
            term.options.disableStdin = !bridge.writable;
            const detail =
              typeof message.detail === "string" && message.detail
                ? ` · ${message.detail}`
                : "";
            setStatus(
              bridge.writable
                ? `Human Driving${detail}`
                : `Watch Mode${detail || " · input locked"}`,
            );
          } else if (
            message.type === "error" &&
            typeof message.message === "string"
          ) {
            setStatus(message.message);
          }
        } catch {
          socket.close(1002, "Invalid terminal control");
        }
      }
    };
    socket.onclose = () => {
      if (disposed) return;
      bridge.disconnected();
      term.options.disableStdin = true;
      setStatus("Terminal unavailable · reconnect in Watch Mode");
      disconnect.current();
    };
    socket.onerror = () =>
      setStatus("Terminal unavailable · check session backend");
    const input = term.onData((data) => bridge.input(data));
    return () => {
      disposed = true;
      bridge.disconnected();
      observer.disconnect();
      themeObserver.disconnect();
      input.dispose();
      socket.close();
      term.dispose();
      scopedDocument.dispose();
      session.current = undefined;
      terminal.current = undefined;
    };
  }, [workerId, attempt]);
  useEffect(() => {
    session.current?.consent(writeEnabled);
    if (terminal.current)
      terminal.current.options.disableStdin = !session.current?.writable;
  }, [writeEnabled, attempt]);
  return (
    <section
      className="terminal-surface"
      role="region"
      aria-label={`Terminal for ${workerId}`}
    >
      <div className="terminal-status">
        <span role="status" aria-live="polite">
          {status}
        </span>
        <button
          type="button"
          onClick={() => {
            disconnect.current();
            setAttempt((n) => n + 1);
          }}
        >
          Reconnect
        </button>
      </div>
      <div className="terminal-body" ref={element} />
    </section>
  );
}
