import type { CSSProperties } from "react";

/** Request pixels for the largest possible bubble at this display scale.
 * Round up so similar frames share files and narrowing the room needs no fetch. */
export function matrixPreviewEdge(width: number, height: number, sticker: boolean, pixelRatio: number) {
  const maxHeight = sticker ? 160 : 400;
  const known = width > 0 && height > 0 && Number.isFinite(width) && Number.isFinite(height);
  const longest = known
    ? Math.max(width, height) * Math.min(1, maxHeight / height, sticker ? 160 / width : 1)
    : maxHeight;
  const scale = Number.isFinite(pixelRatio) ? Math.max(1, pixelRatio) : 1;
  return Math.min(4096, Math.ceil(longest * scale / 64) * 64);
}

/**
 * Matrix `info.w` / `info.h` describe the full media; the bubble uses max-width 100%
 * and max-height. Mirror that so loading placeholders match the final layout (CLS).
 */
export function inlineMediaAspectBoxStyle(
  naturalWidth: number,
  naturalHeight: number,
  maxHeightPx: number,
): Pick<CSSProperties, "width" | "maxWidth" | "aspectRatio" | "maxHeight"> | null {
  if (
    !Number.isFinite(naturalWidth) ||
    !Number.isFinite(naturalHeight) ||
    naturalWidth <= 0 ||
    naturalHeight <= 0
  ) {
    return null;
  }
  const fittedWidth = (naturalWidth / naturalHeight) * maxHeightPx;
  return {
    width: Math.min(naturalWidth, fittedWidth),
    maxWidth: "100%",
    aspectRatio: `${naturalWidth} / ${naturalHeight}`,
    maxHeight: maxHeightPx,
  };
}
