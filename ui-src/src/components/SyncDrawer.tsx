// Fleet sync is a guarded action: a dry-run plan first, then an explicit confirm.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { postJson } from "../api";
import { useReturnFocus } from "../lib/returnFocus";
import { label, type Row } from "../model";

export function SyncDrawer({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const returnFocus = useReturnFocus();
  const [plan, setPlan] = useState<Row>({});
  const [receipt, setReceipt] = useState<Row>({});
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  async function run(confirm: boolean) {
    setBusy(true);
    setError("");
    try {
      if (confirm) {
        setReceipt(
          await postJson("/api/actions/confirm", { plan_id: plan.plan_id }),
        );
        setPlan({});
      } else {
        setReceipt({});
        setPlan(
          await postJson("/api/actions/plan", {
            action_id: "fleet.sync",
            params: {},
          }),
        );
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : "Plan failed");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog.Root
      open={open}
      onOpenChange={(value) => {
        onOpenChange(value);
        if (!value) {
          setPlan({});
          setReceipt({});
          setError("");
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="modal sync-modal" {...returnFocus}>
          <p className="eyebrow">Guarded action</p>
          <Dialog.Title>Fleet sync</Dialog.Title>
          <Dialog.Description className="hint">
            Preview declared drift. Review the exact command and affected paths
            before applying.
          </Dialog.Description>
          <button
            type="button"
            className="primary"
            disabled={busy}
            onClick={() => void run(false)}
          >
            Create dry-run plan
          </button>
          {plan.plan_id !== undefined && (
            <>
              <h3>{label(plan.summary)}</h3>
              <pre className="log">{label(plan.command_preview)}</pre>
              <p>What this can touch: {label(plan.blast_radius)}</p>
              <pre className="log">
                {JSON.stringify(plan.affected_paths, null, 2)}
              </pre>
              <p className="hint">Expires: {label(plan.expires_utc)}</p>
              <button
                type="button"
                disabled={busy}
                onClick={() => void run(true)}
              >
                Sync fleet
              </button>
            </>
          )}
          {Object.keys(receipt).length > 0 && (
            <>
              <h3>Receipt</h3>
              <pre className="log">{JSON.stringify(receipt, null, 2)}</pre>
            </>
          )}
          {error && (
            <p role="alert" className="hint bad">
              {error}
            </p>
          )}
          <Dialog.Close>Close</Dialog.Close>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
