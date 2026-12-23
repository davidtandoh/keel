import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useRef, useState } from "react";
import { Values } from "../components/kit";
import { isTyping } from "../keyboard";

/** Workers stays mounted across views, so help is available throughout Studio. */
export function WorkerShortcuts() {
  const [open, setOpen] = useState(false);
  const origin = useRef<HTMLElement | null>(null);
  useEffect(() => {
    function help(event: KeyboardEvent) {
      if (
        event.key !== "?" ||
        event.defaultPrevented ||
        event.isComposing ||
        event.metaKey ||
        event.altKey ||
        event.ctrlKey ||
        isTyping(event.target) ||
        document.querySelector(
          '[role="dialog"][aria-modal="true"], [role="dialog"][data-state="open"]',
        )
      )
        return;
      event.preventDefault();
      origin.current = document.activeElement as HTMLElement;
      setOpen(true);
    }
    document.addEventListener("keydown", help);
    return () => document.removeEventListener("keydown", help);
  }, []);
  return (
    <Dialog.Root open={open} onOpenChange={setOpen}>
      <Dialog.Trigger
        aria-label="Worker shortcuts"
        title="Worker shortcuts (?)"
      >
        ?
      </Dialog.Trigger>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content
          className="modal worker-shortcuts"
          onCloseAutoFocus={(event) => {
            if (origin.current?.isConnected) {
              event.preventDefault();
              origin.current.focus();
            }
            origin.current = null;
          }}
        >
          <Dialog.Title>Worker shortcuts</Dialog.Title>
          <Dialog.Description>
            Press ? anywhere in Studio outside text fields and menus to open
            this reference. List and detail shortcuts apply on Workers.
          </Dialog.Description>
          <h3>List</h3>
          <Values
            rows={[
              ["j / k or ↓ / ↑", "Next / previous visible worker"],
              [
                "n / N",
                "Next / previous Needs you worker, wrapping at either end",
              ],
              ["Enter", "Focus the decision or worker detail"],
              ["g then m / a", "Group by machine / attention"],
              ["/", "Focus the active filter"],
            ]}
          />
          <h3>Detail</h3>
          <Values
            rows={[
              ["A–F", "Choose a decision option"],
              ["Enter", "Send the choice or open its review"],
              ["L", "Leave the decision for later"],
              ["R", "Focus Nudge when available"],
              ["T", "Review Take control"],
              ["Esc", "Return to the list"],
              ["?", "Show shortcuts"],
            ]}
          />
          <Dialog.Close>Close</Dialog.Close>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
