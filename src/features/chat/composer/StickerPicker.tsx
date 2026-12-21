import { useEffect, useRef, useState } from "react";
import { ImagePlus, Search, Sticker as StickerIcon } from "lucide-react";
import MessageMatrixImage from "../../../components/MessageMatrixImage";
import { useTheme } from "../../../theme/ThemeContext";
import { getStickerPacks, type PackSticker, type StickerPack } from "../api";
import { formatInvokeErr } from "../formatInvokeErr";

export type StickerChoice = PackSticker | { file: File; body: string; width: number; height: number };

interface StickerPickerProps {
  roomId: string | null;
  disabled: boolean;
  onSelect: (choice: StickerChoice) => void;
}

function StickerTile({ sticker, onSelect }: {
  sticker: PackSticker;
  onSelect: (choice: StickerChoice) => void;
}) {
  const { palette, spacing } = useTheme();
  const button = useRef<HTMLButtonElement>(null);
  const [visible, setVisible] = useState(false);

  // Only acquire media leases for the visible part of large packs.
  useEffect(() => {
    const el = button.current;
    if (!el) return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  return (
    <button
      type="button"
      ref={button}
      title={sticker.body}
      aria-label={`Send sticker ${sticker.body}`}
      onClick={() => onSelect(sticker)}
      onMouseEnter={(e) => { e.currentTarget.style.background = palette.bgHover; }}
      onMouseLeave={(e) => { e.currentTarget.style.background = "transparent"; }}
      style={{
        position: "relative", display: "grid", placeItems: "center", width: "100%", aspectRatio: "1", minWidth: 0,
        borderRadius: spacing.unit * 2, padding: spacing.unit, border: 0, cursor: "pointer",
        overflow: "hidden", background: "transparent", color: palette.textSecondary,
      }}
    >
      {visible && (
        <MessageMatrixImage
          request={{ source: { url: sticker.url }, format: "File" }}
          key={sticker.url}
          inline={{ alt: sticker.body, fitTile: true }}
        />
      )}
    </button>
  );
}

export default function StickerPicker({ roomId, disabled, onSelect }: StickerPickerProps) {
  const { palette, typography, spacing: { unit } } = useTheme();
  const [packs, setPacks] = useState<StickerPack[] | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [preview, setPreview] = useState("");
  const [body, setBody] = useState("");
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  const [invalid, setInvalid] = useState(false);

  useEffect(() => {
    let active = true;
    getStickerPacks(roomId).then(
      (result) => { if (active) setPacks(result); },
      (err) => { if (active) setError(formatInvokeErr(err)); },
    );
    return () => { active = false; };
  }, [roomId]);

  useEffect(() => {
    if (!file) return;
    const url = URL.createObjectURL(file);
    setPreview(url);
    return () => URL.revokeObjectURL(url);
  }, [file]);

  const search = query.trim().toLowerCase();
  const matches = !search ? packs : packs?.map(({ name, stickers }) => ({
    name,
    stickers: stickers.filter((s) => `${name} ${s.shortcode} ${s.body}`.toLowerCase().includes(search)),
  })).filter((pack) => pack.stickers.length);

  const control = {
    background: palette.bgSecondary, border: `1px solid ${palette.border}`, color: palette.textPrimary,
    borderRadius: unit * 1.5, padding: unit * 2, font: "inherit", minWidth: 0,
  };
  const button = { ...control, display: "flex", alignItems: "center", justifyContent: "center", gap: unit * 2, cursor: "pointer" };
  return (
    <div style={{
      background: palette.bgPrimary, color: palette.textSecondary, fontSize: typography.fontSizeSmall,
      fontFamily: typography.fontFamily, display: "flex", flexDirection: "column", gap: unit * 2,
      height: 380, boxSizing: "border-box", padding: unit * 3, overflow: "auto", overflowWrap: "anywhere",
    }}>
      {disabled ? (
        <div>Finish editing or sending your message before sending a sticker.</div>
      ) : file ? (
        <>
          {invalid ? <div role="alert">Choose a PNG, JPEG, WebP or GIF image.</div> : (
            <>
              {preview && <img
                src={preview}
                alt="Sticker preview"
                style={{ flex: 1, minHeight: 70, height: 160, objectFit: "contain" }}
                onError={() => setInvalid(true)}
                onLoad={({ currentTarget: img }) => {
                  const scale = Math.min(1, 256 / Math.max(img.naturalWidth, img.naturalHeight));
                  setSize({
                    width: Math.max(1, Math.round(img.naturalWidth * scale)),
                    height: Math.max(1, Math.round(img.naturalHeight * scale)),
                  });
                }}
              />}
              <input style={control} aria-label="Sticker description" placeholder="Sticker description"
                value={body} onChange={(e) => setBody(e.target.value)} maxLength={250} />
              <button type="button" style={button} disabled={!size}
                onClick={() => size && onSelect({ file, body: body.trim() || "Sticker", ...size })}>
                Send sticker
              </button>
            </>
          )}
          <button type="button" style={button} onClick={() => { setFile(null); setPreview(""); }}>Cancel</button>
        </>
      ) : (
        <>
          {!!packs?.length && (
            <label style={{ ...control, display: "flex", alignItems: "center", gap: unit * 2 }}>
              <Search size={16} aria-hidden />
              <input type="search" placeholder="Search stickers" aria-label="Search stickers"
                value={query} onChange={(e) => setQuery(e.target.value)}
                style={{ flex: 1, minWidth: 0, border: 0, outline: 0, font: "inherit", color: "inherit", background: "transparent" }} />
            </label>
          )}
          <div style={{ flex: 1, overflowY: "auto", minHeight: 70 }}>
            {error ? <div role="alert">Could not load sticker packs. {error}</div>
              : !packs ? <div role="status">Loading stickers…</div>
              : !packs.length ? (
                <div style={{ display: "grid", justifyItems: "center", gap: unit * 2, textAlign: "center", padding: unit * 6 }}>
                  <StickerIcon size={36} strokeWidth={1.5} aria-hidden />
                  <strong style={{ color: palette.textPrimary }}>No sticker packs here yet</strong>
                  Room and personal packs will appear here. You can also send an image as a sticker.
                </div>
              ) : !matches?.length ? <div>No matching stickers</div> : matches.map(({ name, stickers }, i) => (
                <section key={i} style={{ marginBottom: unit * 2 }}>
                  <strong style={{ display: "block", padding: unit }}>{name}</strong>
                  <div style={{ display: "grid", gridTemplateColumns: "repeat(4, minmax(0, 1fr))" }}>
                    {stickers.map((sticker) => (
                      <StickerTile key={sticker.shortcode} sticker={sticker} onSelect={onSelect} />
                    ))}
                  </div>
                </section>
              ))}
          </div>
          <input type="file" ref={input} hidden accept="image/png,image/jpeg,image/webp,image/gif"
            onChange={(e) => {
              const image = e.target.files?.[0];
              if (!image) return;
              setInvalid(!["image/png", "image/jpeg", "image/webp", "image/gif"].includes(image.type));
              setSize(null);
              setBody("");
              setFile(image);
            }} />
          <button type="button" style={button} onClick={() => input.current?.click()}>
            <ImagePlus size={17} aria-hidden /> Choose image as sticker
          </button>
        </>
      )}
    </div>
  );
}
