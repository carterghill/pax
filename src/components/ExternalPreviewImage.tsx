import { isTauri } from "@tauri-apps/api/core";
import { useRef, useState, type ComponentProps } from "react";
import { usePreviewBudget, usePreviewImage } from "../features/chat/messages/externalPreview";
import { imageDimensions, measuredImageDimensions, rememberImageDimensions } from "../utils/directImageUrl";

// Only mount inside the message's media permission check. Viewer links keep
// the original URL. Formats the resizer can't shrink keep their browser path.
export default function ExternalPreviewImage({
  src, kind = "direct", width, height, style, ...props
}: ComponentProps<"img"> & { src: string; kind?: "link" | "direct" }) {
  const ref = useRef<HTMLSpanElement>(null);
  const desktop = isTauri() && /^https?:\/\//i.test(src);
  const local = desktop && !/\.(gif|svg|bmp|avif)$/i.test(src.split(/[?#]/, 1)[0]);
  const { active, measure } = usePreviewBudget(ref, kind, desktop, !local);
  const file = usePreviewImage(active && local ? src : null, kind);
  const preview = local ? file : !desktop || active ? src : undefined;
  // A cropped link thumbnail must never set the width of a direct photo
  // that happens to use the same URL.
  const measurementKey = kind === "direct" ? src : `link:${src}`;
  const [measured, setMeasured] = useState(() => measuredImageDimensions(measurementKey));
  const size = imageDimensions(width, height) ?? measured;
  const image = (
    <img
      {...props}
      src={preview ?? undefined}
      width={size?.width}
      height={size?.height}
      loading="lazy"
      decoding="async"
      style={!desktop ? style : {
        display: "block", maxWidth: "100%", objectFit: style?.objectFit,
        ...(size && { position: "absolute", inset: 0, width: "100%", height: "100%" }),
      }}
      onLoad={(event) => {
        measure(event);
        rememberImageDimensions(event.currentTarget, measurementKey);
        if (!size) setMeasured(measuredImageDimensions(measurementKey));
      }}
    />
  );
  if (!desktop) return image;
  // WebView2 can give an img without src a square intrinsic ratio. Keep the
  // measured box independent of the image through eviction and reacquisition.
  return (
    <span ref={ref} style={{
      position: "relative", overflow: "hidden", width: size?.width, ...style,
      ...(size && { aspectRatio: `${size.width} / ${size.height}` }),
    }}>
      {preview ? image : preview === null ? props.alt || "Image unavailable" : null}
    </span>
  );
}
