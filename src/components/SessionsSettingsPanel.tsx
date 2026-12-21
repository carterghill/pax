import { useEffect, useRef, useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { LogOut, Pencil, RefreshCw } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

interface Session {
  deviceId: string;
  displayName: string | null;
  lastSeenIp: string | null;
  lastSeenTs: number | null;
  current: boolean;
}

type PasswordChallenge = { status: "passwordRequired"; session: string | null };
type SignOutResult = { status: "signedOut" } | { status: "managementOpened" } | PasswordChallenge;
type Action = { device: Session; kind: "rename" | "signOut" };

function displayName(device: Session) {
  return device.displayName?.trim() || "Unnamed device";
}

function lastSeen(timestamp: number | null) {
  const date = timestamp == null ? null : new Date(timestamp);
  return date && Number.isFinite(date.getTime())
    ? `Last active ${date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}`
    : "Last activity unknown";
}

export default function SessionsSettingsPanel({ userId }: { userId: string }) {
  const { palette, typography, resolvedColorScheme } = useTheme();
  const [sessions, setSessions] = useState<Session[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const [action, setAction] = useState<Action | null>(null);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setNotice("");
    invoke<Session[]>("list_sessions", { expectedUserId: userId })
      .then(result => { if (!cancelled) setSessions(result); })
      .catch(cause => { if (!cancelled) setError(String(cause)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [userId, reload]);

  const button = {
    display: "inline-flex", alignItems: "center", gap: 6, padding: "7px 10px",
    background: palette.bgTertiary, color: palette.textPrimary, borderRadius: 8,
    border: `1px solid ${palette.border}`, cursor: "pointer", fontSize: typography.fontSizeSmall,
  };
  const heading = { color: palette.textHeading, fontSize: typography.fontSizeBase, margin: 0 };
  const row = {
    display: "flex", flexWrap: "wrap" as const, alignItems: "center",
    justifyContent: "space-between", gap: 12,
  };

  function sessionRow(device: Session) {
    return (
      <div key={device.deviceId} style={{ ...row, padding: "14px 0", borderTop: `1px solid ${palette.border}` }}>
        <div style={{ flex: "1 1 210px", minWidth: 0, overflowWrap: "anywhere", lineHeight: 1.6 }}>
          <strong><bdi>{displayName(device)}</bdi></strong>
          <div style={{ color: palette.textSecondary, fontSize: typography.fontSizeSmall }}>
            <div>Device ID <code><bdi>{device.deviceId}</bdi></code></div>
            <div>{lastSeen(device.lastSeenTs)}{device.lastSeenIp && <> · <bdi>{device.lastSeenIp}</bdi></>}</div>
          </div>
        </div>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
          <button type="button" style={button} disabled={loading} aria-label={`Rename ${displayName(device)} (${device.deviceId})`}
            onClick={() => setAction({ device, kind: "rename" })}>
            <Pencil size={14} /> Rename
          </button>
          {!device.current && (
            <button type="button" disabled={loading}
              style={{ ...button, color: resolvedColorScheme === "dark" ? "#ff8c93" : "#a21e2d" }}
              aria-label={`Sign out of ${displayName(device)} (${device.deviceId})`}
              onClick={() => setAction({ device, kind: "signOut" })}>
              <LogOut size={14} /> Sign out
            </button>
          )}
        </div>
      </div>
    );
  }

  const current = sessions?.find(device => device.current);
  const others = sessions?.filter(device => !device.current);
  return (
    <div style={{ color: palette.textPrimary, overflowWrap: "anywhere" }}>
      <div style={{ ...row, marginBottom: 12 }}>
        <h3 style={heading}>{current ? "This device" : "Signed-in devices"}</h3>
        <button style={button} type="button" disabled={loading} onClick={() => setReload(value => value + 1)}>
          <RefreshCw size={14} /> {loading ? "Loading…" : error ? "Retry" : "Refresh"}
        </button>
      </div>
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status" style={{ marginBottom: 12 }}>{notice}</p>}
      {current && sessionRow(current)}
      {others && (
        <>
          <h3 style={{ ...heading, margin: "16px 0 12px" }}>Other sessions ({others.length})</h3>
          {others.length === 0 && <p style={{ color: palette.textSecondary }}>No other sessions are signed in.</p>}
          {others.map(sessionRow)}
        </>
      )}
      {action && (
        <SessionDialog action={action} userId={userId} onClose={() => setAction(null)}
          onManagementOpened={() => {
            setNotice(`Finish signing out of device ${action.device.deviceId} in your browser, then refresh this list.`);
            setAction(null);
          }}
          onComplete={name => {
            const id = action.device.deviceId;
            setSessions(previous => previous && (name === null
              ? previous.filter(item => item.deviceId !== id)
              : previous.map(item => item.deviceId === id ? { ...item, displayName: name } : item)));
            setNotice(name === null ? `Signed out of device ${id}.` : "Session renamed.");
            setAction(null);
          }}
        />
      )}
    </div>
  );
}

function SessionDialog({ action, userId, onClose, onManagementOpened, onComplete }: {
  action: Action;
  userId: string;
  onClose: () => void;
  onManagementOpened: () => void;
  onComplete: (name: string | null) => void;
}) {
  const { palette } = useTheme();
  const { device, kind } = action;
  const renaming = kind === "rename";
  const [name, setName] = useState(device.displayName ?? "");
  const [challenge, setChallenge] = useState<PasswordChallenge | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!busy) input.current?.focus();
  }, [busy]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    setError(null);
    setBusy(true);
    const target = { expectedUserId: userId, deviceId: device.deviceId };
    try {
      if (renaming) {
        await invoke("rename_session", { ...target, name: name.trim() });
        onComplete(name.trim());
        return;
      }
      const verification = challenge ? { session: challenge.session, password: input.current!.value } : null;
      if (input.current) input.current.value = "";
      const result = await invoke<SignOutResult>("sign_out_session", { ...target, verification });
      if (result.status === "passwordRequired") {
        if (challenge) setError("Could not verify your password. Please try again.");
        setChallenge(result);
      } else if (result.status === "managementOpened") {
        onManagementOpened();
      } else if (result.status === "signedOut") {
        onComplete(null);
      }
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  }

  const control = {
    padding: "9px 12px", background: palette.bgTertiary, color: palette.textPrimary,
    border: `1px solid ${palette.border}`, borderRadius: 8, font: "inherit",
  };
  const inputStyle = { ...control, width: "100%", marginTop: 6 };
  const disabled = busy || (renaming && (!name.trim() || name.trim() === device.displayName));
  return (
    <Dialog aria-labelledby="session-title" onClose={() => { if (!busy) onClose(); }} style={{ width: 420, padding: 24 }}>
      <form onSubmit={submit} style={{ display: "grid", gap: 16, lineHeight: 1.5, overflowWrap: "anywhere" }}>
        <h3 id="session-title">{renaming ? "Rename session" : "Sign out of this session?"}</h3>
        <p><bdi>{displayName(device)}</bdi> · <code><bdi>{device.deviceId}</bdi></code></p>
        {renaming ? (
          <label>Session name
            <input ref={input} style={inputStyle} required disabled={busy} value={name}
              onChange={event => setName(event.target.value)} />
          </label>
        ) : (
          <>
            <p style={{ color: palette.textSecondary }}>
              The other device will need to sign in again. Messages already saved on it may still be readable.
            </p>
            {challenge && <label>Enter your account password to continue
              <input ref={input} style={inputStyle} required disabled={busy} type="password" autoComplete="current-password" />
            </label>}
          </>
        )}
        {error && <p role="alert">{error}</p>}
        <div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
          <button style={{ ...control, cursor: "pointer" }} type="button" disabled={busy} onClick={onClose}>Cancel</button>
          <button type="submit" disabled={disabled} style={{
            ...control, cursor: disabled ? "default" : "pointer", opacity: disabled ? 0.6 : 1,
            background: renaming ? palette.accent : "#b62636", color: "#fff",
          }}>
            {renaming ? (busy ? "Saving…" : "Save") : (busy ? "Signing out…" : "Sign out")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
