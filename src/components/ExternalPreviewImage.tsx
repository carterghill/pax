import { isTauri } from "@tauri-apps/api/core";
import { useRef, useState, type ComponentProps } from "react";
import { useNearViewport, usePreviewImage } from "../features/chat/messages/externalPreview";
import { imageDimensions, measuredImageDimensions, rememberImageDimensions } from "../utils/directImageUrl";

// Only mount inside the message's media permission check. Viewer links keep
// the original URL. Formats the resizer can't shrink keep their browser path.
export default function ExternalPreviewImage({
  src, kind = "direct", width, height, style, ...props
}: ComponentProps<"img"> & { src: string; kind?: "link" | "direct" }) {
  const ref = useRef<HTMLSpanElement>(null);
  const local = isTauri() && /^https?:\/\//i.test(src) && !/\.(gif|svg|bmp|avif)$/i.test(src.split(/[?#]/, 1)[0]);
  const nearby = useNearViewport(ref, local);
  const preview = usePreviewImage(nearby ? src : null, kind);
  // A cropped link thumbnail must never set the width of a direct photo
  // that happens to use the same URL.
  const measurementKey = kind === "direct" ? src : `link:${src}`;
  const [measured, setMeasured] = useState(() => measuredImageDimensions(measurementKey));
  const size = imageDimensions(width, height) ?? measured;
  const image = (
    <img
      {...props}
      src={local ? preview ?? undefined : src}
      width={size?.width}
      height={size?.height}
      loading="lazy"
      decoding="async"
      style={!local ? style : {
        display: "block", maxWidth: "100%", objectFit: style?.objectFit,
        ...(size && { position: "absolute", inset: 0, width: "100%", height: "100%" }),
      }}
      onLoad={(event) => {
        rememberImageDimensions(event.currentTarget, measurementKey);
        if (!size) setMeasured(measuredImageDimensions(measurementKey));
      }}
    />
  );
  if (!local) return image;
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
