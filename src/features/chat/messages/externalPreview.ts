import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { useEffect, useState, type RefObject } from "react";
import { decodedBytes } from "./imageBudget.ts";
import { useImageBudget } from "./useImageBudget.ts";
import { AttachmentLease } from "../../../data/AttachmentLease.ts";

// Allow some headroom for cropping. Rust enforces the per-kind upper bounds.
const previewSizes = { icon: 64, article: 192, cover: 384, poster: 640, link: 640, direct: 1280 };
type PreviewKind = keyof typeof previewSizes;

// Metadata has no decoded pixels and remains independent of image eviction.
export function useNearViewport(ref: RefObject<Element | null>, enabled = true) {
  const [nearby, setNearby] = useState(typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const node = ref.current;
    if (!enabled || !node || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver((entries) => {
      setNearby(entries[entries.length - 1].isIntersecting);
    }, { root: node.closest("[data-timeline-scroll]"), rootMargin: "300px 0px" });
    observer.observe(node);
    return () => observer.disconnect();
  }, [ref, enabled]);
  return enabled && nearby;
}

function previewPixels(kind: PreviewKind) {
  const width = kind === "direct" ? Math.max(previewSizes.direct, globalThis.innerWidth || 0) : previewSizes[kind];
  return 64 * Math.ceil(width * Math.max(1, globalThis.window?.devicePixelRatio || 1) / 64);
}

export function usePreviewBudget(ref: RefObject<Element | null>, kind: PreviewKind, enabled = true, visibleOnly = false) {
  const edge = previewPixels(kind);
  return useImageBudget(ref, decodedBytes(edge), { enabled, visibleOnly });
}

// Rust coalesces matching downloads and pins one file for all its consumers.
// Never cache a local URL beyond the lifetime of its lease.
export function subscribePreviewImage(url: string, kind: PreviewKind, publish: (src: string | null) => void) {
  const pixels = previewPixels(kind);
  const lease = new AttachmentLease(crypto.randomUUID(), null, {
    acquire: (_, leaseId) => invoke<string>("get_external_preview_image", { url, kind, pixels, leaseId }),
    release: (leaseId) => invoke("release_matrix_media", { leaseId }),
    cancelPending: true,
  });
  let active = true;
  void lease.path.then((path) => {
    if (active) publish(convertFileSrc(path));
  }).catch(() => {
    lease.dispose();
    if (active) publish(null);
  });
  return () => {
    active = false;
    lease.dispose();
  };
}

// undefined while disabled/loading, null on failure so callers can try a fallback.
export function usePreviewImage(url: string | null | undefined, kind: PreviewKind) {
  const [result, setResult] = useState<{ url: string; kind: PreviewKind; src: string | null }>();
  useEffect(() => {
    setResult(undefined);
    if (!url) return;
    return subscribePreviewImage(url, kind, (src) => setResult({ url, kind, src }));
  }, [url, kind]);
  return url && result?.url === url && result.kind === kind ? result.src : undefined;
}
