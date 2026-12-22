import { useCallback, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { imageDimensions, measuredImageDimensions, type ImageDimensions } from "../utils/directImageUrl";
import { useTheme } from "../theme/ThemeContext";
import { Eye, EyeOff } from "lucide-react";
import { useMediaPreviewConfig, useRoomMediaScope } from "../context/MediaPreviewContext";
import { shouldShowMediaPreviews } from "../utils/mediaPreviewConfig";
import { decodeBlurhashToDataUrl } from "./MessageMatrixImage";

function giphyStill(source?: string) {
  // Request only the fixed-height still, without the original tracking parameters.
  const id = source?.match(/^https:\/\/media\d*\.giphy\.com\/media\/(?:[\w-]+\/)*([\w-]+)\/[\w-]+\.gif(?:[?#]|$)/i)?.[1];
  return id ? `https://media.giphy.com/media/${id}/100_s.gif` : undefined;
}

function captureFrame(image: HTMLImageElement | null) {
  if (!image?.naturalWidth || !image.naturalHeight) return null;
  const frame = document.createElement("canvas");
  frame.width = 16;
  frame.height = 12;
  const context = frame.getContext("2d");
  if (!context) return null;
  context.drawImage(image, 0, 0, frame.width, frame.height);
  return frame;
}

export default function ImagePreview({ children, gif, showLabel, hideLabel, visible, onChange, source, blurhash, size }: {
  children: ReactNode;
  gif: boolean;
  showLabel: string;
  hideLabel: string;
  visible: boolean;
  onChange: (visible: boolean) => void;
  size?: Pick<CSSProperties, "width" | "aspectRatio" | "maxWidth" | "maxHeight"> | null;
  source?: string;
  blurhash?: string;
}) {
  const { spacing } = useTheme();
  const show = gif ? "Show GIF preview" : showLabel;
  const hide = gif ? "Hide GIF preview" : hideLabel;
  const [capturedSize, setCapturedSize] = useState<ImageDimensions>();
  const [stillRatio, setStillRatio] = useState<number>();
  const frame = useRef<HTMLCanvasElement | null>(null);
  const { config, choicesLoaded } = useMediaPreviewConfig();
  const { roomId, joinRule } = useRoomMediaScope();
  const still = !visible && choicesLoaded && shouldShowMediaPreviews(config, roomId, joinRule)
    ? (gif ? giphyStill(source) : undefined) ?? (blurhash && decodeBlurhashToDataUrl(blurhash, 16, 12))
    : undefined;
  const drawThumbnail = useCallback((canvas: HTMLCanvasElement | null) => {
    if (!canvas) return;
    const context = canvas.getContext("2d");
    if (!context) return;
    context.clearRect(0, 0, 16, 12);
    if (frame.current) {
      context.drawImage(frame.current, 0, 0);
    } else if (still) {
      const image = new Image();
      image.referrerPolicy = "no-referrer";
      image.onload = () => {
        context.drawImage(image, 0, 0, 16, 12);
        if (source && image.naturalHeight) setStillRatio(image.naturalWidth / image.naturalHeight);
      };
      image.src = still;
      return () => { image.onload = null; };
    }
  }, [source, still]);

  if (!visible) {
    const dimensions = capturedSize ?? (source ? measuredImageDimensions(source) : undefined);
    const box = size ?? (dimensions
      ? { width: dimensions.width, aspectRatio: `${dimensions.width} / ${dimensions.height}` }
      : { width: 160, aspectRatio: stillRatio ?? 1 });
    return (
      <button
        type="button"
        aria-label={show}
        title={show}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          onChange(true);
        }}
        style={{
          position: "relative", display: "grid", placeItems: "center", overflow: "hidden",
          maxWidth: "100%", ...box, marginBlock: spacing.unit, padding: 0,
          border: 0, borderRadius: spacing.unit, cursor: "pointer", background: "linear-gradient(135deg, #748494, #414953)",
        }}
      >
        <canvas
          width={16} height={12} aria-hidden
          ref={drawThumbnail}
          style={{ position: "absolute", inset: 0, width: "100%", height: "100%", filter: "blur(9px)", transform: "scale(1.2)" }}
        />
        <span style={{
          position: "relative", display: "flex", alignItems: "center", gap: 5, padding: gif ? "5px 9px" : 6,
          borderRadius: 16, background: "rgba(0,0,0,0.5)", color: "white", fontSize: 12,
        }}>
          <Eye size={14} aria-hidden />{gif && "GIF"}
        </span>
      </button>
    );
  }
  return (
    <span style={{ display: "grid", position: "relative", width: "fit-content", maxWidth: "100%" }}>
      {children}
      <button
        type="button"
        title={hide}
        aria-label={hide}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          const image = event.currentTarget.parentElement?.querySelector("img") ?? null;
          setCapturedSize(imageDimensions(image?.clientWidth, image?.clientHeight));
          frame.current = captureFrame(image);
          onChange(false);
        }}
        style={{
          position: "absolute", bottom: spacing.unit + 6, right: 6, display: "grid", placeItems: "center",
          width: 26, height: 26, padding: 0, border: 0, borderRadius: "50%",
          background: "rgba(0, 0, 0, 0.48)", color: "white", cursor: "pointer",
        }}
      >
        <EyeOff size={14} aria-hidden />
      </button>
    </span>
  );
}
