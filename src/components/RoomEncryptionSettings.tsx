import { useEffect, useState, type CSSProperties } from "react";
import { invoke } from "@tauri-apps/api/core";
import { LockKeyhole, LockKeyholeOpen } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

type RoomEncryption = { enabled: boolean; canEnable: boolean };

export default function RoomEncryptionSettings({
  roomId, roomName, encrypted, onConfirmed, isPublic, isRss,
}: {
  roomId: string;
  roomName: string;
  encrypted: boolean;
  onConfirmed: () => void;
  isPublic: boolean;
  isRss: boolean;
}) {
  const { palette, typography, spacing } = useTheme();
  const [status, setStatus] = useState<RoomEncryption | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (encrypted) return;
    let cancelled = false;
    invoke<RoomEncryption>("get_room_encryption", { roomId })
      .then((value) => {
        if (cancelled) return;
        setStatus(value);
        if (value.enabled) onConfirmed();
      })
      .catch((reason) => { if (!cancelled) setError(String(reason)); });
    return () => { cancelled = true; };
  }, [roomId, encrypted, attempt, onConfirmed]);

  async function enable() {
    if (busy || !status?.canEnable || encrypted) return;
    setBusy(true);
    try {
      await invoke("enable_room_encryption", { roomId });
      onConfirmed();
    } catch (reason) {
      // The server may have accepted the change even if the response was lost.
      setStatus(null);
      setError(String(reason));
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  }

  const button: CSSProperties = {
    border: `1px solid ${palette.border}`, borderRadius: 6, padding: "8px 12px",
    background: palette.bgSecondary, color: palette.textPrimary, font: "inherit",
    fontWeight: typography.fontWeightMedium, cursor: busy ? "wait" : "pointer",
  };
  const Icon = encrypted ? LockKeyhole : LockKeyholeOpen;
  return (
    <section style={{
      padding: 14, background: palette.bgPrimary, border: `1px solid ${palette.border}`,
      borderRadius: 8, marginBottom: spacing.unit * 4, fontSize: typography.fontSizeSmall,
    }}>
      <h3 style={{
        display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap", margin: 0,
        color: palette.textHeading, fontSize: typography.fontSizeBase,
      }}>
        <Icon size={17} aria-hidden color={encrypted ? palette.accent : palette.textSecondary} />
        End-to-end encryption
        <span role="status" style={{ marginLeft: "auto", fontSize: typography.fontSizeSmall }}>
          {encrypted ? "On" : error ? "Unknown" : status ? "Off" : "Checking…"}
        </span>
      </h3>
      <div style={{ color: palette.textSecondary, lineHeight: 1.5, overflowWrap: "anywhere" }}>
        {encrypted ? (
          <p style={{ margin: "6px 0 0" }}>New messages and files are encrypted. Encryption can’t be turned off.</p>
        ) : error ? (
          <>
            <p role="alert">{error}</p>
            <button type="button" style={button} onClick={() => { setError(null); setAttempt(n => n + 1); }}>
              Check again
            </button>
          </>
        ) : status?.canEnable ? (
          <>
            <p style={{ margin: "6px 0 12px" }}>Protect new messages and files. Earlier messages will stay as they are.</p>
            <button type="button" style={button} onClick={() => setConfirming(true)}>Enable encryption</button>
          </>
        ) : status && (
          <p style={{ margin: "6px 0 0" }}>You need permission to enable encryption. Ask a room admin.</p>
        )}
      </div>
      {confirming && !encrypted && (
        <Dialog aria-labelledby="enable-encryption-title" onClose={() => { if (!busy) setConfirming(false); }}
          style={{ width: 420, padding: 22, lineHeight: 1.5, overflowWrap: "anywhere" }}>
          <h2 id="enable-encryption-title" style={{ margin: 0, fontSize: typography.fontSizeLarge }}>
            Enable encryption in {roomName}?
          </h2>
          <p>New messages and files will be end-to-end encrypted. Earlier messages and files will stay unencrypted.</p>
          <p>{isPublic ? "This room will still be public. Anyone can join." : "This won’t change who can join."}
            {" "}The room name and topic will remain visible to the server.</p>
          {isRss && <p>Check that your RSS bot supports encryption. Feed URLs will remain visible in room settings.</p>}
          <strong>This change can’t be undone.</strong>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 8, marginTop: 20, justifyContent: "flex-end" }}>
            <button type="button" disabled={busy} style={button} onClick={() => setConfirming(false)}>Cancel</button>
            <button type="button" disabled={busy} style={{ ...button, background: palette.accent, color: "#fff" }}
              onClick={() => void enable()}>
              {busy ? "Enabling…" : "Enable encryption"}
            </button>
          </div>
        </Dialog>
      )}
    </section>
  );
}
