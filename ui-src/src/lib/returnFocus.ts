import { useRef } from "react";

/**
 * Focus return for a Radix dialog opened from state rather than a
 * `Dialog.Trigger`. Radix only refocuses its own trigger, so without this,
 * closing such a dialog by Escape or Close strands focus on the page body.
 * Spread the result onto `Dialog.Content`.
 */
export function useReturnFocus() {
  const opener = useRef<HTMLElement | null>(null);
  return {
    onOpenAutoFocus: () => {
      // Runs before Radix moves focus inside, so this is the launcher.
      const active = document.activeElement;
      opener.current =
        active instanceof HTMLElement && active !== document.body
          ? active
          : null;
    },
    onCloseAutoFocus: (event: Event) => {
      const back = opener.current;
      opener.current = null;
      if (!back?.isConnected) return;
      event.preventDefault();
      back.focus({ preventScroll: true });
    },
  };
}
