import { useEffect, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

interface Preview {
  desktop: string;
  current: string | null;
  proposed: string;
  image: string;
  copy: boolean;
  installed: boolean;
  ask: boolean;
}

const readLauncher = () => invoke<Preview | null>("appimage_launcher");

export default function AppImageLauncher({ startup = false }: { startup?: boolean }) {
  const { palette, typography } = useTheme();
  const [preview, setPreview] = useState<Preview | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    if (!isTauri() || !/Linux/.test(navigator.userAgent) || /Android/.test(navigator.userAgent)) return;
    let active = true;
    readLauncher().then(result => {
      if (active && (!startup || result?.ask)) setPreview(result);
    }).catch(reason => {
      if (active && !startup) setError(String(reason));
    });
    return () => { active = false; };
  }, [startup]);

  if (!preview) return error ? <p role="alert">Cannot read the Pax launcher. {error}</p> : null;

  async function save(create: boolean) {
    if (busy) return;
    setBusy(true);
    setSaved(false);
    setError("");
    try {
      await invoke("save_appimage_launcher", { expected: create ? preview : null });
      if (startup) setPreview(null);
      else {
        setPreview(await readLauncher());
        setSaved(true);
      }
    } catch (reason) {
      if (!create) {
        setPreview(null);
        console.warn("Failed to remember launcher choice", reason);
      } else {
        setError(String(reason));
        setPreview(await readLauncher().catch(() => null));
      }
    } finally {
      setBusy(false);
    }
  }

  const existing = preview.current !== null;
  const button = {
    border: `1px solid ${palette.border}`, borderRadius: 7, padding: "9px 14px",
    color: palette.textPrimary, background: palette.bgTertiary, cursor: busy ? "wait" : "pointer",
  };
  const code = {
    padding: 10, background: palette.bgPrimary, borderRadius: 6, maxHeight: 155,
    overflow: "auto", whiteSpace: "pre-wrap", userSelect: "text", fontSize: 12,
  } as const;
  const content = (
    <div style={{ overflowWrap: "anywhere", fontSize: typography.fontSizeSmall, lineHeight: 1.5 }}>
      <h3 id="pax-launcher-title" style={{ margin: 0, color: palette.textHeading, fontSize: startup ? 19 : 16 }}>
        {startup ? "Add Pax to your applications menu?" : "Applications menu"}
      </h3>
      <p>Find Pax by name in your Linux app launcher and open it with the Pax icon.</p>
      {preview.copy && (
        <p>
          Pax will {preview.installed ? "replace the installed copy" : "save a separate copy"} at{" "}
          <code>{preview.image}</code>. You can move or delete the download. Open Pax from the menu
          to keep the installed copy up to date.
        </p>
      )}
      <strong>{existing ? "Current desktop entry" : "New desktop entry"}</strong>
      <div style={{ color: palette.textSecondary }}>{preview.desktop}</div>
      {existing && (
        <>
          <pre style={code}>{preview.current || "(Empty file)"}</pre>
          <details>
            <summary style={{ cursor: "pointer" }}>Preview replacement</summary>
            <pre style={code}>{preview.proposed}</pre>
          </details>
        </>
      )}
      {!existing && <pre style={code}>{preview.proposed}</pre>}
      {error && <p role="alert">{error}</p>}
      {saved && <p role="status">Desktop entry saved. Search for Pax in your applications menu.</p>}
      <div style={{ display: "flex", flexWrap: "wrap", gap: 10, marginTop: 16, justifyContent: "flex-end" }}>
        {startup && <button type="button" disabled={busy} style={button} onClick={() => save(false)}>Not now</button>}
        <button type="button" disabled={busy} onClick={() => save(true)}
          style={{ ...button, background: palette.accent, color: "#fff" }}>
          {busy ? "Saving…" : existing ? "Replace desktop entry" : "Create desktop entry"}
        </button>
      </div>
    </div>
  );

  return startup ? (
    <Dialog aria-labelledby="pax-launcher-title" onClose={() => save(false)} style={{ width: 470, padding: 22 }}>
      {content}
    </Dialog>
  ) : (
    <section style={{ background: palette.bgTertiary, border: `1px solid ${palette.border}`, borderRadius: 8, padding: 16 }}>
      {content}
    </section>
  );
}
