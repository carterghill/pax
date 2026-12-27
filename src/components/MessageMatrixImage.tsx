import { useEffect, useMemo, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { decode } from "blurhash";
import { acquireMatrixMedia } from "../features/chat/media";
import { useTheme } from "../theme/ThemeContext";
import { inlineMediaAspectBoxStyle } from "../utils/inlineMediaLayout";

const INLINE_IMAGE_MAX_HEIGHT = 400;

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
  const frame = matrixImageBox(metaWidth, metaHeight, !!stickerAlt);
  // Only unload rows with a stable box. Inline emoticons and images without
  // dimensions must keep their intrinsic size for text layout and scroll anchoring.
  const defer = !inline && !!frame && typeof IntersectionObserver !== "undefined";
  const [nearby, setNearby] = useState(false);
  const active = !defer || nearby;

  const requestKey = JSON.stringify(request);

  useEffect(() => {
    const node = wrapperRef.current;
    if (!defer || !node) return;
    const observer = new IntersectionObserver(([entry]) => setNearby(entry.isIntersecting), {
      root: node.closest("[data-timeline-scroll]"),
      rootMargin: "1000px 0px",
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [defer, failed, !!onExpand]);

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

    const media = acquireMatrixMedia(parsed);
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
  }, [requestKey, active]);

  useEffect(() => {
    const img = imgRef.current;
    return () => {
      if (img) img.src = "";
    };
  }, [src]);

  const maxSize = stickerAlt ? 160 : INLINE_IMAGE_MAX_HEIGHT;
  if (inline) {
    if (failed || !src) {
      if (inline.fitTile) return failed ? <span>{inline.alt}</span> : <Loader2 size={16} aria-label="Loading sticker" />;
      return <span title={inline.title} style={frame ? { ...frame, display: "inline-block", verticalAlign: "middle" } : undefined}>
        {inline.alt || (failed ? "Image unavailable" : null)}
      </span>;
    }
    return (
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
        style={inline.emoticon
          ? { height: "1.35em", maxWidth: "3em", width: "auto", objectFit: "contain", verticalAlign: "-0.28em" }
          : inline.fitTile
          ? { position: "absolute", inset: "5%", width: "90%", height: "90%", objectFit: "contain" }
          : { maxWidth: "100%", maxHeight: INLINE_IMAGE_MAX_HEIGHT, ...frame, height: "auto", objectFit: "contain", verticalAlign: "middle" }}
      />
    );
  }

  if (failed) {
    return (
      <div style={{ marginTop: spacing.unit }}>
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
  }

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
    onLoad: () => setLoaded(true),
    onError: handleError,
  };

  const imgStyle: React.CSSProperties = {
    width: "auto",
    maxWidth: "100%",
    maxHeight: maxSize,
    height: "auto",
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
        ...(frame ?? (!loaded ? { width: maxSize, aspectRatio: "1" } : {})),
        maxWidth: stickerAlt ? `min(100%, ${maxSize}px)` : "100%",
        marginTop: spacing.unit,
        marginBottom: spacing.unit,
        borderRadius: spacing.unit,
        outline: "none",
        position: "relative",
        cursor: onExpand ? "pointer" : undefined,
      }}
    >
      {active && !loaded && (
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
      {src && (
        <img
          {...imgProps}
          style={{
            ...imgStyle,
            ...(frame && { position: "absolute", inset: 0, width: "100%", height: "100%", objectFit: "contain" }),
            ...(!loaded && { position: "absolute", opacity: 0, pointerEvents: "none" }),
          }}
        />
      )}
    </Wrapper>
  );
}
