import { useEffect, useId, useRef, useState, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { ChevronRight, Megaphone, Server } from "lucide-react";
import { getRoomAnnouncements, sendRoomAnnouncement, type RoomAnnouncements } from "../features/chat/api";
import { sessionCache } from "../features/chat/messages/messageCache";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

export function useRoomAnnouncements(roomId: string | null, ignoreListRevision: number | null) {
  const [result, setResult] = useState<{ id: string; value: RoomAnnouncements }>();
  useEffect(() => {
    if (!roomId) return;
    const id = roomId;
    let active = true;
    let revision = 0;
    const cache = sessionCache;
    function visible(value: RoomAnnouncements) {
      return { ...value, serverNotices: value.serverNotices.filter(n => !cache.isRedacted(id, n.eventId)) };
    }
    async function refresh() {
      const request = ++revision;
      const value = await getRoomAnnouncements(id).catch(() => undefined);
      if (active && revision === request) setResult(value && { id, value: visible(value) });
    }
    const stopRedactions = cache.subscribe((room, eventId) => {
      if (room !== id) return;
      setResult(current => current?.id === id && current.value.serverNotices.some(n => n.eventId === eventId)
        ? { id, value: visible(current.value) } : current);
    });
    const subscriptions = [
      listen<string>("room-announcements-changed", ({ payload }) => {
        if (payload === id) void refresh();
      }),
      listen<{ roomId: string; tagged: boolean }>("room-notice-tag", ({ payload }) => {
        if (payload.roomId !== id || !active) return;
        // Clear the old banner or composer immediately on a change of room
        // purpose. Changes to unrelated tags should preserve an open draft.
        setResult(current => current?.id === id && (payload.tagged || current.value.serverNotices.length)
          ? undefined : current);
        void refresh();
      }),
      listen("sync-ready", refresh),
    ];
    void Promise.allSettled(subscriptions).then(() => { if (active) void refresh(); });
    return () => {
      active = false;
      stopRedactions();
      for (const subscription of subscriptions) void subscription.then(stop => stop()).catch(() => {});
    };
  }, [roomId, ignoreListRevision]);
  return result?.id === roomId ? result.value : undefined;
}

export function ActiveServerNotices({ items, onSelect }: {
  items: RoomAnnouncements["serverNotices"]; onSelect: (id: string) => void;
}) {
  const { palette, typography } = useTheme();
  if (!items.length) return null;
  return <div role="region" aria-label="Active server notices" style={{
    maxHeight: "26%", overflowY: "auto", flexShrink: 0, background: palette.bgSecondary,
  }}>
    {items.map(item => <button key={item.eventId} type="button" onClick={() => onSelect(item.eventId)}
      style={{ display: "flex", alignItems: "center", cursor: "pointer", width: "100%", textAlign: "left",
        gap: 12, padding: "10px 16px", color: palette.textPrimary, background: "transparent", border: 0,
        borderBottom: `1px solid ${palette.border}`, font: "inherit", fontSize: typography.fontSizeSmall }}>
      <Server size={18} aria-hidden style={{ flexShrink: 0 }} />
      <span style={{ flex: 1, overflowWrap: "anywhere", minWidth: 0, lineHeight: 1.5 }}>
        <strong>Server notice</strong><br /><bdi>{item.preview}</bdi>
      </span>
      <ChevronRight size={16} aria-hidden style={{ flexShrink: 0 }} />
    </button>)}
  </div>;
}

interface ComposerProps {
  roomId: string;
  roomName: string;
  access: RoomAnnouncements;
  onPosted: () => void;
}

export function AnnouncementButton(props: ComposerProps) {
  const { palette, spacing } = useTheme();
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" aria-label="Post a room announcement" title="Post a room announcement"
      aria-haspopup="dialog" onClick={() => setOpen(true)}
      style={{ display: "flex", cursor: "pointer", padding: spacing.unit, color: palette.textSecondary,
        background: "none", border: 0, borderRadius: spacing.unit }}>
      <Megaphone size={20} aria-hidden />
    </button>
    {open && <AnnouncementDialog {...props} onClose={() => setOpen(false)} />}
  </>;
}

function AnnouncementDialog({ roomId, roomName, access, onPosted, onClose }: ComposerProps & { onClose: () => void }) {
  const { palette, typography } = useTheme();
  const title = useId();
  const [body, setBody] = useState("");
  const [notify, setNotify] = useState(false);
  const [pin, setPin] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [pinFailed, setPinFailed] = useState(false);
  const submitting = useRef(false);
  const count = Array.from(body.trim()).length;
  const valid = count > 0 && count <= 4000;
  const submit = async () => {
    if (!valid || submitting.current || pinFailed) return;
    submitting.current = true;
    setBusy(true);
    setError("");
    try {
      const sent = await sendRoomAnnouncement(roomId, body.trim(), notify && access.canNotify, pin && access.canPin);
      onPosted();
      if (sent.pinFailed) setPinFailed(true);
      else onClose();
    } catch (e) {
      setError(String(e));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  };
  const button: CSSProperties = { background: palette.bgTertiary, color: palette.textPrimary,
    border: `1px solid ${palette.border}`, padding: "9px 14px", borderRadius: 8, font: "inherit", cursor: "pointer" };
  return <Dialog aria-labelledby={title} onClose={() => { if (!busy) onClose(); }}
    style={{ width: 440, padding: 22, display: "flex", flexDirection: "column", gap: 14,
      maxHeight: "90dvh", overflowY: "auto", fontSize: typography.fontSizeBase }}>
    <h2 id={title} style={{ display: "flex", gap: 10, alignItems: "center", margin: 0, fontSize: typography.fontSizeLarge }}>
      <Megaphone size={21} aria-hidden />Room announcement
    </h2>
    {pinFailed ? <div role="status">Announcement posted. Pinning failed. Use the message menu to try pinning it again.</div> : <>
      <div style={{ lineHeight: 1.5, overflowWrap: "anywhere" }}>
        Post to <strong><bdi>{roomName}</bdi></strong> as {access.role === "administrator" ? "an" : "a"} {access.role}. Other Matrix clients show a regular message.
      </div>
      <div>
        <textarea aria-label="Announcement" placeholder="What should everyone know?" rows={5}
          value={body} onChange={e => setBody(e.target.value)} disabled={busy} aria-invalid={count > 4000}
          style={{ width: "100%", padding: 12, resize: "vertical", minHeight: 90, boxSizing: "border-box",
            background: palette.bgPrimary, color: palette.textPrimary, borderRadius: 8,
            border: `1px solid ${palette.border}`, font: "inherit", lineHeight: 1.5 }} />
        <div style={{ textAlign: "right", color: palette.textSecondary, fontSize: typography.fontSizeSmall }}>
          {count > 4000 && "Shorten your announcement. "}{count} / 4000
        </div>
      </div>
      {access.canPin && <label><input type="checkbox" checked={pin} disabled={busy}
        onChange={e => setPin(e.target.checked)} /> Pin this announcement</label>}
      {access.canNotify && <label><input type="checkbox" checked={notify} disabled={busy}
        onChange={e => setNotify(e.target.checked)} /> Notify everyone with @room</label>}
      {error && <div role="alert">{error}</div>}
    </>}
    <div style={{ display: "flex", justifyContent: "flex-end", gap: 10 }}>
      <button type="button" disabled={busy} onClick={onClose} style={button}>{pinFailed ? "Close" : "Cancel"}</button>
      {!pinFailed && <button type="button" disabled={!valid || busy} onClick={() => void submit()}
        style={{ ...button, background: palette.accent, color: "white", opacity: valid && !busy ? 1 : 0.6 }}>
        {busy ? "Posting…" : "Post announcement"}
      </button>}
    </div>
  </Dialog>;
}
