// Live updates in a remote host's details (P3-5, D8). On plain SSH the host
// offers a quiet "Enable live updates" retry; with the helper installed it
// offers a guarded "Remove live updates helper". Both go through Plan →
// Confirm, and both appear only when this Keel server advertises the action.
import type { Console } from "../console/store";
import {
  LIVE_UPDATES_ENABLE,
  LIVE_UPDATES_REMOVE,
  useCapabilities,
} from "../lib/capabilities";
import { CONNECTION_WORDS, connectionMode } from "./PeerHealth";

export function HostLiveUpdates({ c, host }: { c: Console; host: string }) {
  const caps = useCapabilities();
  const mode = connectionMode(c.e, host);
  if (!mode) return null;
  const polling = mode === "polling";
  const [word, tip] = CONNECTION_WORDS[mode];
  const can = polling ? caps.liveUpdatesEnable : caps.liveUpdatesRemove;
  return (
    <div className="live-updates" data-mode={mode}>
      <span className="hint">
        <strong>{word}.</strong> {tip}.
      </span>
      {can ? (
        <button
          type="button"
          className={polling ? "link-button" : undefined}
          onClick={() =>
            c.plan(polling ? LIVE_UPDATES_ENABLE : LIVE_UPDATES_REMOVE, {
              host,
            })
          }
        >
          {polling ? "Enable live updates" : "Remove live updates helper"}
        </button>
      ) : (
        caps.loaded && (
          <span className="hint">
            {polling
              ? "Live updates aren't available from this Keel server yet, so this machine stays on plain SSH."
              : "Removing the helper isn't available from this Keel server yet."}
          </span>
        )
      )}
    </div>
  );
}
