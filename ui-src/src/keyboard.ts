/** Keep page shortcuts out of editors and composition sessions. */
export function isTyping(target: EventTarget | null) {
  return (
    target instanceof Element &&
    Boolean(
      target.closest(
        "input, textarea, select, [contenteditable]:not([contenteditable=false]), .terminal, .xterm",
      ),
    )
  );
}
