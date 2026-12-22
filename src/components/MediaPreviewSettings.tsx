import { useEffect, useId, useState } from "react";
import { useMediaPreviewSettings } from "../context/MediaPreviewContext";
import { useTheme } from "../theme/ThemeContext";
import {
  PENDING_MEDIA_PREVIEW_CONFIG,
  mediaPreviewSelection,
  resolveMediaPreviewPolicy,
  shouldShowInviteAvatars,
  type MediaPreviewChange,
  type MediaPreviewPolicy,
} from "../utils/mediaPreviewConfig";

const labels = {
  on: "Always",
  private: "Private rooms only",
  off: "Never",
};

export default function MediaPreviewSettings({ roomId }: { roomId?: string }) {
  const { palette, typography, spacing } = useTheme();
  const { config, saving, save } = useMediaPreviewSettings();
  const name = useId();
  const [status, setStatus] = useState<"idle" | "saved" | "error">("idle");

  useEffect(() => {
    if (status !== "saved") return;
    const timer = window.setTimeout(() => setStatus("idle"), 2500);
    return () => window.clearTimeout(timer);
  }, [status]);

  async function update(change: MediaPreviewChange) {
    setStatus("idle");
    try {
      await save(roomId ?? null, change);
      setStatus("saved");
    } catch {
      setStatus("error");
    }
  }

  const hint = { color: palette.textSecondary, fontSize: typography.fontSizeSmall, lineHeight: 1.5 };
  if (config === PENDING_MEDIA_PREVIEW_CONFIG) {
    return <p role="status" style={hint}>Waiting for media settings to sync. Automatic previews are paused.</p>;
  }

  const selected = mediaPreviewSelection(config, roomId);
  const options: { value: MediaPreviewPolicy | "inherit"; label: string; detail: string }[] = [
    { value: "on", label: labels.on, detail: "Show images, stickers and other media as you read." },
    { value: "private", label: labels.private, detail: "Show media when joining requires an invitation, approval or membership in another room." },
    { value: "off", label: labels.off, detail: "Select a preview to reveal it." },
  ];
  if (roomId) {
    options.unshift({
      value: "inherit", label: "Use global setting",
      detail: `Currently “${labels[resolveMediaPreviewPolicy(config)]}”. Follows changes in Privacy & Media.`,
    });
  }

  const row = {
    display: "flex", alignItems: "flex-start", gap: spacing.unit * 2,
    padding: spacing.unit * 3, marginTop: spacing.unit * 2,
    border: `1px solid ${palette.border}`, borderRadius: 8,
    backgroundColor: palette.bgTertiary, color: palette.textHeading,
    fontSize: typography.fontSizeBase, cursor: saving ? "wait" : "pointer",
  };
  const control = { accentColor: palette.accent, width: 16, height: 16, margin: "2px 2px 0 0", flexShrink: 0 };
  const detail = { ...hint, display: "block", marginTop: spacing.unit };

  return (
    <div aria-busy={saving}>
      <fieldset disabled={saving} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
        <legend style={{
          padding: 0, color: palette.textHeading,
          fontWeight: typography.fontWeightBold, fontSize: typography.fontSizeLarge,
        }}>
          Automatically show media
        </legend>
        <p style={{ ...hint, margin: `${spacing.unit}px 0` }}>
          {roomId
            ? "This choice applies only to you in this room and syncs across your devices."
            : "This applies to all rooms unless you choose a different option in Room Settings."}
        </p>
        {options.map(({ value, label, detail: description }) => (
          <label key={value} style={{
            ...row,
            ...(selected === value && { borderColor: palette.accent, backgroundColor: palette.bgActive }),
          }}>
            <input
              type="radio" name={name} value={value} checked={selected === value}
              onChange={() => void update({ mediaPreviews: value === "inherit" ? null : value })}
              style={control}
            />
            <span>
              {label}
              <span style={detail}>{description}</span>
            </span>
          </label>
        ))}
      </fieldset>
      <p style={{ ...hint, margin: `${spacing.unit * 3}px 0` }}>
        Pax remembers individual previews you show or hide on this device.
        GIFs and RSS articles follow this setting even in encrypted rooms. Other external previews in encrypted rooms require a click.
      </p>
      {!roomId && (
        <label style={row}>
          <input
            type="checkbox" disabled={saving} checked={shouldShowInviteAvatars(config)}
            onChange={(event) => void update({ inviteAvatars: event.target.checked ? "on" : "off" })}
            style={control}
          />
          <span>
            Show room invitation avatars
            <span style={detail}>Show room icons on invitations and the sender’s avatar on direct chat invitations.</span>
          </span>
        </label>
      )}
      <div
        role={status === "error" ? "alert" : "status"}
        style={{
          ...hint, marginTop: spacing.unit * 2, minHeight: "1.5em",
          ...(status !== "idle" || saving ? {
            position: "sticky", bottom: 0, paddingBlock: spacing.unit,
            backgroundColor: palette.bgSecondary, color: palette.textHeading,
          } : {}),
        }}
      >
        {saving ? "Saving…" : status === "saved" ? "Saved" : status === "error" && (
          "Couldn’t save your media settings. Check your connection and try again."
        )}
      </div>
    </div>
  );
}
