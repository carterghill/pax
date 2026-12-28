// Estimate one decoded RGBA surface. This controls what Pax keeps mounted,
// not WebView2's private caches, GPU copies or individual animation frames.
const MiB = 1024 * 1024;
const TARGET = 12 * MiB;
const PREFETCH_LIMIT = 4 * MiB;
const PREFETCH_COUNT = 6;
const PREFETCH_DELAY_MS = 100;

export function decodedBytes(width: number, height = width, maxEdge?: number) {
  const longest = Math.max(width, height);
  const pixels = maxEdge && longest > maxEdge
    ? maxEdge * Math.ceil(Math.min(width, height) * maxEdge / longest)
    : Math.ceil(width) * Math.ceil(height);
  const bytes = pixels * 4;
  return Number.isFinite(bytes) && bytes > 0 ? bytes : PREFETCH_LIMIT;
}

type Entry = {
  bytes: number;
  visible: boolean;
  nearby: boolean;
  active: boolean;
  timer?: ReturnType<typeof setTimeout>;
  notify: (active: boolean) => void;
};

// All timelines, threads and feed results in this webview compete for the
// same spare room. Only intersecting entries participate in each update.
const candidates = new Set<Entry>();
let scheduled = false;

function activate(entry: Entry, active: boolean) {
  if (entry.active === active) return;
  entry.active = active;
  entry.notify(active);
}

function rebalance() {
  if (scheduled) return;
  scheduled = true;
  queueMicrotask(() => {
    scheduled = false;
    let spare = TARGET;
    let count = PREFETCH_COUNT;
    for (const entry of candidates) {
      if (!entry.visible) continue;
      activate(entry, true);
      spare -= entry.bytes;
    }
    spare = Math.min(spare, PREFETCH_LIMIT);
    // Prefer an already loaded neighbor to replacing it on every scroll.
    for (const warm of [true, false]) {
      for (const entry of candidates) {
        if (entry.visible || entry.active !== warm || entry.timer !== undefined) continue;
        const fits = count > 0 && entry.bytes <= spare;
        if (fits) {
          spare -= entry.bytes;
          count--;
        }
        activate(entry, fits);
      }
    }
  });
}

function createObservers(root: Element | null) {
  const entries = new Map<Element, Entry>();
  function update(changes: IntersectionObserverEntry[], field: "visible" | "nearby") {
    for (const change of changes) {
      const entry = entries.get(change.target);
      if (!entry || entry[field] === change.isIntersecting) continue;
      entry[field] = change.isIntersecting;
      if (entry.visible || !entry.nearby) {
        clearTimeout(entry.timer);
        entry.timer = undefined;
      } else if (!entry.active && entry.timer === undefined) {
        // Don't start speculative IPC for rows flying past during a scroll.
        entry.timer = setTimeout(() => {
          entry.timer = undefined;
          rebalance();
        }, PREFETCH_DELAY_MS);
      }
      if (entry.visible || entry.nearby) {
        candidates.add(entry);
      } else {
        candidates.delete(entry);
        activate(entry, false);
      }
    }
    rebalance();
  }
  const visible = new IntersectionObserver((changes) => update(changes, "visible"), { root });
  const nearby = new IntersectionObserver((changes) => update(changes, "nearby"), {
    root, rootMargin: "320px 0px",
  });
  return { entries, visible, nearby };
}

const roots = new Map<Element | null, ReturnType<typeof createObservers>>();

export function observeImage(node: Element, bytes: number, visibleOnly: boolean, notify: Entry["notify"]) {
  const root = node.closest("[data-timeline-scroll]");
  const group = roots.get(root) ?? createObservers(root);
  roots.set(root, group);
  const entry: Entry = { bytes, visible: false, nearby: false, active: false, notify };
  group.entries.set(node, entry);
  group.visible.observe(node);
  if (!visibleOnly) group.nearby.observe(node);
  return {
    // Keep the measured cost across eviction. Resetting to the estimate on
    // release could repeatedly reload an unexpectedly large preview.
    measure(width: number, height: number) {
      if (!width || !height) return;
      entry.bytes = decodedBytes(width, height);
      rebalance();
    },
    dispose() {
      clearTimeout(entry.timer);
      group.entries.delete(node);
      group.visible.unobserve(node);
      group.nearby.unobserve(node);
      if (!group.entries.size) {
        group.visible.disconnect();
        group.nearby.disconnect();
        roots.delete(root);
      }
      if (candidates.delete(entry)) rebalance();
    },
  };
}
