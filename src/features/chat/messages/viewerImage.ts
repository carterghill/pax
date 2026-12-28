import { invoke } from "@tauri-apps/api/core";
import { AttachmentLease } from "../../../data/AttachmentLease.ts";

// Match the dialog's 960px cap and the image's 92vw × 85vh bounds.
// Round up to share display copies across similar window sizes.
export function viewerPixels(width: number, height: number, scale: number) {
  const longest = Math.max(Math.min(width * 0.92, 960), height * 0.85);
  return Math.ceil(longest * Math.max(1, scale) / 128) * 128;
}

export function acquireViewerImage(url: string, sourcePath: string | null, pixels: number) {
  if (!(pixels > 0 && pixels <= 4096)) return null;
  if (sourcePath) {
    // The native cache names files by their detected type.
    if (!/\.(jpg|png|webp)$/i.test(sourcePath)) return null;
  } else if (!/^https?:\/\//i.test(url) || /\.(gif|svg|bmp|avif)$/i.test(url.split(/[?#]/, 1)[0])) {
    return null;
  }

  return new AttachmentLease(crypto.randomUUID(), null, {
    acquire: (_, leaseId) => sourcePath
      ? invoke<string>("get_viewer_image_preview", { sourcePath, pixels, leaseId })
      : invoke<string>("get_external_preview_image", { url, kind: "viewer", pixels, leaseId }),
    release: (leaseId) => invoke("release_matrix_media", { leaseId }),
    cancelPending: true,
  });
}
