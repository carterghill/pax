import { useCallback, useEffect, useRef, useState, type RefObject, type SyntheticEvent } from "react";
import { observeImage } from "./imageBudget.ts";

export function useImageBudget(
  ref: RefObject<Element | null>,
  estimatedBytes: number,
  { enabled = true, visibleOnly = false } = {},
) {
  const [active, setActive] = useState(false);
  const observer = useRef<ReturnType<typeof observeImage> | null>(null);
  const supported = typeof IntersectionObserver !== "undefined";

  useEffect(() => {
    const node = ref.current;
    setActive(false);
    if (!enabled || !supported || !node) return;
    const subscription = observeImage(node, estimatedBytes, visibleOnly, setActive);
    observer.current = subscription;
    return () => {
      subscription.dispose();
      observer.current = null;
    };
  }, [ref, enabled, estimatedBytes, visibleOnly, supported]);

  const measure = useCallback(({ currentTarget }: SyntheticEvent<HTMLImageElement>) => {
    observer.current?.measure(currentTarget.naturalWidth, currentTarget.naturalHeight);
  }, []);
  return { active: enabled && (!supported || active), measure };
}
