import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type HTMLAttributes,
} from "react";

interface GlideRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * A segmented chip/filter bar that glides one calm pill behind the active
 * button (`aria-pressed="true"` or `aria-selected="true"`). Falls back cleanly
 * when no button is active or geometry is unavailable (e.g. headless DOM tests).
 */
export function ChipGroup({
  className,
  children,
  ...rest
}: HTMLAttributes<HTMLDivElement>) {
  const ref = useRef<HTMLDivElement>(null);
  const [rect, setRect] = useState<GlideRect | null>(null);

  const measure = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const active = el.querySelector<HTMLElement>(
      ':scope > button[aria-pressed="true"], :scope > button[aria-selected="true"]',
    );
    if (!active) {
      setRect(null);
      return;
    }
    const w = active.offsetWidth;
    const h = active.offsetHeight;
    if (w <= 0 || h <= 0) {
      setRect(null);
      return;
    }
    const next = { x: active.offsetLeft, y: active.offsetTop, w, h };
    setRect((prev) =>
      prev &&
      prev.x === next.x &&
      prev.y === next.y &&
      prev.w === next.w &&
      prev.h === next.h
        ? prev
        : next,
    );
  }, []);

  useLayoutEffect(() => {
    measure();
  });

  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);

  const cls = ["chips", "has-glide", rect ? "glide-ready" : "", className ?? ""]
    .filter(Boolean)
    .join(" ");

  return (
    <div ref={ref} className={cls} {...rest}>
      {rect && (
        <span
          aria-hidden="true"
          className="chips-glide"
          style={{
            width: `${rect.w}px`,
            height: `${rect.h}px`,
            transform: `translate3d(${rect.x}px, ${rect.y}px, 0)`,
          }}
        />
      )}
      {children}
    </div>
  );
}
