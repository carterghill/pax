import { useEffect, useMemo, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { decode } from "blurhash";
import { decodedBytes } from "../features/chat/messages/imageBudget";
import { useImageBudget } from "../features/chat/messages/useImageBudget";
import { acquireMatrixMedia } from "../features/chat/media";
import { useTheme } from "../theme/ThemeContext";
import { inlineMediaAspectBoxStyle, matrixPreviewEdge } from "../utils/inlineMediaLayout";

const INLINE_IMAGE_MAX_HEIGHT = 400;
// Learn missing dimensions for subsequent mounts without retaining the event
// (which can contain decryption keys) beyond its lifetime in the message cache.
const measuredSizes = new WeakMap<object, { width: number; height: number }>();

export function matrixImageBox(width?: number, height?: number, sticker = false) {
  const frame = inlineMediaAspectBoxStyle(width ?? 0, height ?? 0, sticker ? 160 : INLINE_IMAGE_MAX_HEIGHT);
  return frame && sticker ? { ...frame, maxWidth: "min(100%, 160px)" } : frame;
}
const BLURHASH_W = 32;
const BLURHASH_H = 32;

function formatInvokeError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

export function decodeBlurhashToDataUrl(
  hash: string,
  width: number,
  height: number,
): string | null {
  try {
    const pixels = decode(hash, width, height);
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const imageData = ctx.createImageData(width, height);
    imageData.data.set(pixels);
    ctx.putImageData(imageData, 0, 0);
    return canvas.toDataURL();
  } catch {
    return null;
  }
}

interface MessageMatrixImageProps {
  request: unknown;
  metaWidth?: number;
  metaHeight?: number;
  blurhash?: string;
  stickerAlt?: string;
  onExpand?: () => void;
  inline?: { alt: string; title?: string; fitTile?: boolean; emoticon?: boolean };
}

export default function MessageMatrixImage({
  request,
  metaWidth,
  metaHeight,
  blurhash,
  stickerAlt,
  onExpand,
  inline,
}: MessageMatrixImageProps) {
  const { palette, typography, spacing } = useTheme();
  const [src, setSrc] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [errorDetail, setErrorDetail] = useState<string | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const wrapperRef = useRef<HTMLElement>(null);
  const isInline = !!inline;
  const sticker = !!stickerAlt;
  const maxSize = sticker ? 160 : INLINE_IMAGE_MAX_HEIGHT;
  // Freeze the fallback until remount. Changing it on load shifts every
  // following message, even if the user has already scrolled past this row.
  const [measured] = useState(() => !inline && request && typeof request === "object"
    ? measuredSizes.get(request) : undefined);
  const width = metaWidth ?? measured?.width;
  const height = metaHeight ?? measured?.height;
  const frame = matrixImageBox(width, height, sticker);
  const requestKey = JSON.stringify(request);
  const original = !sticker && !isInline && (request as { format?: unknown } | null)?.format === "File";
  const scale = globalThis.devicePixelRatio || 1;
  // Original GIFs share the viewer lease. Inline stickers and emoji use
  // the existing animation-safe resizer instead of decoding huge stills.
  const edge = original ? undefined
    : inline?.emoticon ? matrixPreviewEdge(64, 64, true, scale)
    : inline?.fitTile ? matrixPreviewEdge(160, 160, true, scale)
    : isInline && !frame ? undefined
    : matrixPreviewEdge(width ?? 0, height ?? 0, sticker, scale);
  const estimate = width && height ? decodedBytes(width, height, edge) : decodedBytes(edge ?? 1024);
  // The sticker picker already unmounts tiles outside its own viewport.
  const budget = useImageBudget(wrapperRef, estimate, { enabled: !inline?.fitTile, visibleOnly: original });
  const active = inline?.fitTile || budget.active;
  const [inlineSize, setInlineSize] = useState<{ width: number; height: number }>();

  const blurhashDataUrl = useMemo(
    () => (active && !loaded && blurhash ? decodeBlurhashToDataUrl(blurhash, BLURHASH_W, BLURHASH_H) : null),
    [active, loaded, blurhash],
  );

  useEffect(() => {
    let cancelled = false;
    setSrc(null);
    setLoaded(false);
    setFailed(false);
    setErrorDetail(null);
    if (!active) return;

    let parsed: unknown;
    try {
      parsed = JSON.parse(requestKey);
    } catch {
      if (!cancelled) {
        setFailed(true);
        setErrorDetail("Invalid image request data.");
      }
      return () => {
        cancelled = true;
      };
    }

    const media = acquireMatrixMedia(parsed, edge);
    media.path
      .then((path) => {
        if (!cancelled) setSrc(convertFileSrc(path));
      })
      .catch((err) => {
        if (cancelled) return;
        const msg = formatInvokeError(err);
        console.error("get_matrix_image_path:", msg);
        setFailed(true);
        setErrorDetail(msg.length > 200 ? `${msg.slice(0, 200)}…` : msg);
      });

    return () => {
      cancelled = true;
      media.dispose();
    };
  }, [requestKey, active, edge]);

  useEffect(() => {
    const img = imgRef.current;
    return () => {
      if (img) img.src = "";
    };
  }, [src]);

  if (inline) {
    const box = frame ?? matrixImageBox(inlineSize?.width, inlineSize?.height);
    const image = active && src && !failed ? (
      <img
        ref={imgRef}
        src={src}
        alt={inline.alt}
        title={inline.title}
        width={metaWidth}
        height={metaHeight}
        decoding="async"
        draggable={false}
        onError={() => setFailed(true)}
        onLoad={(event) => {
          budget.measure(event);
          if (!box && !inline.fitTile) {
            const { naturalWidth, naturalHeight } = event.currentTarget;
            setInlineSize({ width: naturalWidth, height: naturalHeight });
          }
        }}
        style={inline.fitTile
          ? { position: "absolute", inset: "5%", width: "90%", height: "90%", objectFit: "contain" }
          : box
          ? { display: "block", width: "100%", height: "100%", objectFit: "contain" }
          : inline.emoticon
          ? { display: "block", height: "1.35em", maxWidth: "3em", width: "auto", objectFit: "contain" }
          : { display: "block", maxWidth: "100%", maxHeight: INLINE_IMAGE_MAX_HEIGHT, height: "auto" }}
      />
    ) : null;
    if (inline.fitTile) {
      return image ?? (failed ? <span>{inline.alt}</span> : <Loader2 size={16} aria-label="Loading sticker" />);
    }
    return (
      <span
        ref={(node) => { wrapperRef.current = node; }}
        title={inline.title}
        style={inline.emoticon && box
          ? { display: "inline-block", height: "1.35em", maxWidth: "3em", aspectRatio: box.aspectRatio, verticalAlign: "-0.28em" }
          : { display: "inline-block", maxWidth: "100%", ...box, verticalAlign: "middle" }}
      >
        {image ?? (failed ? inline.alt || "Image unavailable" : !box ? inline.alt : null)}
      </span>
    );
  }

  const failure = failed && (
    <div style={{ position: "absolute", inset: 0, overflow: "auto" }}>
      <p
        style={{
          margin: 0,
          color: palette.textSecondary,
          fontSize: typography.fontSizeSmall,
        }}
      >
        {stickerAlt ? `Sticker unavailable · ${stickerAlt}` : "Could not load image."}
      </p>
      {errorDetail ? (
        <p
          style={{
            margin: `${spacing.unit}px 0 0`,
            color: palette.textSecondary,
            fontSize: typography.fontSizeSmall * 0.92,
            opacity: 0.85,
            wordBreak: "break-word",
            fontFamily: "ui-monospace, monospace",
          }}
        >
          {errorDetail}
        </p>
      ) : null}
    </div>
  );

  const handleError = () => {
    setFailed(true);
    setErrorDetail("Image could not be displayed (file missing or invalid).");
    setSrc(null);
  };

  const imgProps = {
    ref: imgRef,
    src: src ?? undefined,
    alt: stickerAlt ?? "",
    title: stickerAlt,
    width: metaWidth,
    height: metaHeight,
    decoding: "async" as const,
    draggable: false,
    onLoad: (event: React.SyntheticEvent<HTMLImageElement>) => {
      const { naturalWidth, naturalHeight } = event.currentTarget;
      budget.measure(event);
      if (!frame && request && typeof request === "object" && naturalWidth && naturalHeight) {
        measuredSizes.set(request, { width: naturalWidth, height: naturalHeight });
      }
      setLoaded(true);
    },
    onError: handleError,
  };

  const imgStyle: React.CSSProperties = {
    position: "absolute",
    inset: 0,
    width: "100%",
    height: "100%",
    objectFit: frame ? "contain" : "scale-down",
    borderRadius: spacing.unit,
    display: "block",
  };

  const Wrapper = onExpand ? "span" : "div";
  const wrapperProps = onExpand
    ? {
        role: "button" as const,
        tabIndex: 0,
        onClick: onExpand,
        onKeyDown: (e: React.KeyboardEvent) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onExpand();
          }
        },
      }
    : {};

  return (
    <Wrapper
      ref={(node) => { wrapperRef.current = node; }}
      {...wrapperProps}
      style={{
        display: "inline-block",
        ...(frame ?? { width: maxSize, aspectRatio: "1" }),
        maxWidth: stickerAlt ? `min(100%, ${maxSize}px)` : "100%",
        marginTop: spacing.unit,
        marginBottom: spacing.unit,
        borderRadius: spacing.unit,
        outline: "none",
        position: "relative",
        cursor: onExpand ? "pointer" : undefined,
      }}
    >
      {failure}
      {active && !loaded && !failed && (
        <div
          style={{
            position: "absolute",
            inset: 0,
            borderRadius: spacing.unit,
            overflow: "hidden",
            backgroundColor: palette.bgTertiary,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            color: palette.textSecondary,
          }}
          aria-busy
          aria-label="Loading image"
        >
          {blurhashDataUrl && (
            <img
              src={blurhashDataUrl}
              alt=""
              aria-hidden
              style={{
                position: "absolute",
                inset: 0,
                width: "100%",
                height: "100%",
                objectFit: "cover",
                borderRadius: spacing.unit,
              }}
            />
          )}
          <Loader2
            size={22}
            strokeWidth={2}
            style={{
              animation: "spin 0.9s linear infinite",
              position: "relative",
            }}
            aria-hidden
          />
        </div>
      )}
      {active && src && (
        <img
          {...imgProps}
          style={{
            ...imgStyle,
            ...(!loaded && { opacity: 0, pointerEvents: "none" }),
          }}
        />
      )}
    </Wrapper>
  );
}
