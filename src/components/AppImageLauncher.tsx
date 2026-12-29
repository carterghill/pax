import { useEffect, useState, type ReactNode } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { Check, FolderOpen, TriangleAlert } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import WindowTitleBar from "./WindowTitleBar";

type Mode = "install" | "installed" | "external" | "migrate" | "update" | "downgrade" | "same" | "conflict";
type PackageChoice = "keep" | "remove";
type Action = "install" | "open" | "openonly" | "portable" | "keep" | "retain" | "remove" | "uninstall" | "show";

interface Preview {
  source: string;
  image: string;
  desktop: string;
  current: string | null;
  proposed: string;
  version: string;
  installedVersion: string | null;
  legacy: string | null;
  external: string | null;
  startup: string | null;
  ownedEntry: boolean;
  mode: Mode;
  ask: boolean;
  system: { manager: "Debian" | "RPM" | "Pacman"; version: string; desktop: string } | null;
  offerRemoval: boolean;
  systemStartup: boolean;
}

const linux = typeof window !== "undefined" && isTauri() && /Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent);
const readLauncher = (startup: boolean) => invoke<Preview | null>("appimage_launcher", { startup });

export default function AppImageLauncher({ children }: { children?: ReactNode }) {
  // Only mount the updater and sign-in flow after the installation decision.
  const startup = children !== undefined;
  const [loading, setLoading] = useState(linux);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!linux) return;
    let active = true;
    readLauncher(startup).then(result => {
      if (active && (!startup || result?.ask)) setPreview(result);
    }).catch(reason => {
      if (active) setError(String(reason));
    }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [startup]);

  if (loading) return startup ? <WindowTitleBar /> : null;
  if (!preview) return startup ? children : error ? <p role="alert">Installation unavailable. {error}</p> : null;
  return (
    <>
      {startup && <WindowTitleBar title={preview.offerRemoval ? "Pax installation" : "Install Pax"} />}
      <InstallationPanel preview={preview} startup={startup} onChange={setPreview} />
    </>
  );
}

export function InstallationPanel({ preview: p, startup, onChange }: {
  preview: Preview; startup: boolean; onChange: (preview: Preview | null) => void;
}) {
  const { palette, typography } = useTheme();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState<Action | null>(null);
  const [confirm, setConfirm] = useState<Action | null>(null);
  const [saved, setSaved] = useState(false);
  const installed = p.mode === "installed";
  const switching = !!p.system && (p.mode === "install" || p.mode === "migrate");
  const followUp = installed && startup && p.offerRemoval;
  const canRemove = installed && p.ownedEntry && !p.systemStartup && !!p.system;
  const duplicate = ["update", "downgrade", "same"].includes(p.mode);
  const fallback = startup && !followUp && (p.mode === "conflict" || !!error);
  const canInstall = !followUp && !duplicate && !["conflict", "external"].includes(p.mode);
  const moving = !installed && p.source !== p.image;
  const removesOld = !!p.legacy && p.legacy !== p.source;
  const existing = p.current !== null;
  const remainingPackage = p.system
    ? `The ${p.system.manager} package (Pax ${p.system.version}) will stay installed. ${p.ownedEntry
      ? "The applications menu and any pinned Pax shortcut will open that version."
      : "You can still open that version from /usr/bin/pax."}`
    : null;

  async function act(action: Action, packageChoice?: PackageChoice) {
    if (busy) return;
    setSaved(false);
    setError("");
    if (action !== confirm && (action === "uninstall" || (action === "remove" && !followUp) ||
        (action === "install" && (switching || duplicate || removesOld || (existing && !p.ownedEntry))))) {
      setConfirm(action);
      return;
    }
    setConfirm(null);
    setBusy(action);
    try {
      await invoke("save_appimage_launcher", { action, expected: p, packageChoice });
      if (action === "portable" || action === "retain") onChange(null);
      if (action === "remove") onChange(startup ? null : await readLauncher(false));
      if (action === "install" && !moving) {
        const next = await readLauncher(startup);
        onChange(startup && !next?.ask ? null : next);
        if (!startup && next?.offerRemoval) setConfirm("remove");
        setSaved(!startup);
      }
    } catch (reason) {
      if (action === "portable" || action === "retain") onChange(null);
      else {
        setError(String(reason));
        const fresh = await readLauncher(false).catch(() => null);
        if (fresh) onChange(fresh);
      }
    } finally {
      setBusy(null);
    }
  }

  const packageName = p.system?.manager === "Debian" ? ".deb" : p.system?.manager;
  const choosingPackage = switching && confirm === "install";
  const titles: Record<Mode, string> = {
    install: "Welcome to Pax", installed: "Pax is installed", migrate: "Move your Pax installation?",
    same: "Manage your Pax installation", update: "A newer installer is available", downgrade: "A newer Pax is installed",
    conflict: "Installation location in use", external: "Pax already has a launcher",
  };
  const title = choosingPackage ? `Uninstall the ${packageName} version?` :
    switching ? "Switch to the Pax AppImage?" : followUp ? "Your AppImage is ready" : titles[p.mode];
  const label = switching ? "Switch to AppImage" : installed ? "Repair installation" :
    p.mode === "migrate" ? "Move installation" : "Install Pax";
  const code = {
    display: "block", padding: 10, background: palette.bgPrimary, borderRadius: 7, maxHeight: 150,
    overflow: "auto", whiteSpace: "pre-wrap", userSelect: "text", fontSize: 12,
  } as const;
  function button(text: ReactNode, onClick: () => void, kind: "primary" | "danger" | "normal" = "normal", autoFocus = false) {
    return <button type="button" autoFocus={autoFocus} disabled={!!busy} onClick={onClick} style={{
      border: `1px solid ${kind === "normal" ? palette.border : "transparent"}`, borderRadius: 8,
      background: kind === "primary" ? palette.accent : kind === "danger" ? "#b53242" : palette.bgSecondary,
      color: kind === "normal" ? palette.textPrimary : "white", padding: "10px 14px",
      font: "inherit", fontWeight: 600, display: "inline-flex", alignItems: "center", justifyContent: "center", gap: 6,
      cursor: busy ? "wait" : "pointer", opacity: busy ? 0.65 : 1,
    }}>{text}</button>;
  }
  const row = { display: "flex", flexWrap: "wrap", gap: 9, justifyContent: "flex-end" } as const;
  return (
    <section aria-label="Pax installation" style={{
      ...(startup ? { height: "100%", overflowY: "auto", display: "flex", padding: 24 } :
        { borderRadius: 10, border: `1px solid ${palette.border}`, padding: 16 }),
      background: startup ? palette.bgSecondary : palette.bgTertiary, color: palette.textPrimary,
      fontFamily: typography.fontFamily, fontSize: startup ? 14 : typography.fontSizeSmall, lineHeight: 1.5,
    }}>
      <div style={{ margin: "auto", display: "grid", gap: 14, width: "100%", maxWidth: startup ? 460 : undefined,
        minWidth: 0, gridTemplateColumns: "minmax(0,1fr)", overflowWrap: "anywhere" }}>
        {startup ? <header style={{ textAlign: "center" }}>
          <img src="/logoIris.png" width={72} height={72} alt="" />
          <h1 style={{ fontSize: 24, marginTop: 7, color: palette.textHeading }}>{title}</h1>
          <span style={{ color: palette.textSecondary }}>Pax {duplicate ? "installer " : ""}{p.version}</span>
        </header> : <h3>Installation</h3>}
        {!startup && choosingPackage && <strong>{title}</strong>}
        {!startup && !choosingPackage && <div>{p.mode === "install" ? "Running without installation" : titles[p.mode]} · Pax {p.version}
          <code style={code}>{p.source}</code></div>}
        {p.system && (switching || installed) && <>
          <p>We found Pax {p.system.version} installed through {p.system.manager} at <code>/usr/bin/pax</code>.</p>
          {switching && !choosingPackage && <p>Switch to get automatic updates in Pax. Your accounts and settings stay in place.
            Next, choose whether to uninstall the {packageName} version.</p>}
          {choosingPackage && <p>We recommend removing the {packageName} version so your dock and terminal don’t open an older copy.
            Pax will install the AppImage first, then ask you to authorize removal for all users. Keep both if someone else on this computer uses the package.</p>}
          {followUp && <p>Authorize removal of the {packageName} version for all users? This removes /usr/bin/pax and its system launcher. Your AppImage and account data will stay. Administrator authorization is required.</p>}
          {installed && !followUp && <p>Keeping both lets other users continue using the system package.
            {canRemove ? " Your applications menu opens the AppImage. The pax terminal command still opens the system version." :
              " Repair the installation to update your menu and login entries before removing the package."}</p>}
          {!choosingPackage && <div>
            <strong>System desktop entry</strong>
            <div>/usr/share/applications/pax.desktop</div>
            <pre style={code}>{p.system.desktop}</pre>
          </div>}
          {switching && p.startup && <p>Pax will update your login startup entry to open the AppImage.</p>}
        </>}
        {p.mode === "install" && !switching && <>
          <p>Would you like to install Pax for your Linux account?</p>
          <div style={{ display: "grid", gap: 6 }}>
            {["Find Pax in your applications menu", "Pin Pax to your dock", "Keep updates in one location"].map(text =>
              <div key={text} style={{ display: "flex", gap: 9, alignItems: "center" }}>
                <Check size={17} color={palette.accent} />{text}
              </div>)}
          </div>
        </>}
        {duplicate && <>
          <div><strong>Installed Pax {p.installedVersion}</strong><code style={code}>{p.image}</code></div>
          <div><strong>Installer {p.version}</strong><code style={code}>{p.source}</code></div>
          {!confirm && <p>Open the installed version. Once it starts, Pax will delete only the installer shown above.</p>}
          {p.mode === "update" && !confirm && <p>To use the newer version in this installer, choose Reinstall Pax.</p>}
          {p.mode === "downgrade" && confirm === "install" && <p role="alert">Downgrading can make newer app data incompatible with this version.</p>}
        </>}
        {p.mode === "conflict" && <p>Pax cannot verify the file at <code>{p.image}</code>. Move it elsewhere before installing. It won’t be overwritten.</p>}
        {p.external && <p>Manage this AppImage through its existing launcher at <code>{p.external}</code>. Pax won’t create a duplicate.</p>}
        {canInstall && !installed && !choosingPackage && <>
          <div>{moving ? "Pax will move this AppImage to" : "Pax will use the AppImage already at"}
            <code style={code}>{p.image}</code>
            <small>{moving ? "The original file will be removed once the new copy starts. " : ""}No administrator privileges needed.</small>
          </div>
          {removesOld && <p>The previous copy at <code>{p.legacy}</code> will also be removed. Its version is unknown.</p>}
          {moving && !startup && <p>Pax will restart. Finish any active calls first.</p>}
        </>}
        {(canInstall || (duplicate && (confirm === "install" || confirm === "uninstall"))) && <div>
          {existing && <>
            <strong>Current desktop entry</strong>
            <div style={{ color: palette.textSecondary }}>{p.desktop}</div>
            <pre style={code}>{p.current || "(Empty file)"}</pre>
          </>}
          {confirm !== "uninstall" && <details style={{ marginTop: 6 }}>
            <summary style={{ cursor: "pointer" }}>{existing ? "Preview replacement" : "Installation details"}</summary>
            {moving && <div>From <code>{p.source}</code></div>}
            <div>{p.desktop}</div>
            <pre style={code}>{p.proposed}</pre>
          </details>}
          {p.startup && <details open={p.systemStartup}><summary>Login startup entry</summary><pre style={code}>{p.startup}</pre></details>}
        </div>}
        {remainingPackage && (confirm === "uninstall" || (duplicate && !confirm)) && (
          <p><strong>Uninstall removes only the AppImage.</strong> {remainingPackage}</p>
        )}
        {error && <p role="alert">{error}</p>}
        {saved && <p role="status">Installation saved. Search for Pax in your applications menu.</p>}
        {busy && <p role="status">{busy === "install" ? "Preparing and verifying Pax…" : busy === "remove" ? "Waiting for the system package manager…" : "Please wait…"}</p>}
        {choosingPackage ? <>
          {(removesOld || (existing && !p.ownedEntry)) && <p>Either choice replaces the launcher shown above{removesOld ? ` and removes the previous AppImage at ${p.legacy}` : ""}.</p>}
          <div style={{ display: "grid", gap: 9 }}>
            {button(`Yes, uninstall the ${packageName} version (recommended)`, () => act("install", "remove"), "primary", true)}
            {button("No, keep both versions", () => act("install", "keep"))}
            {button("Back", () => setConfirm(null))}
          </div>
        </> : confirm ? <>
          <div role="alert"><TriangleAlert size={16} /> {confirm === "remove" ?
            `Remove the ${p.system?.manager} package for all users? This removes /usr/bin/pax and its system launcher. The installed AppImage and your account data will stay. Administrator authorization is required.` :
            confirm === "uninstall" ?
            `Remove the Pax ${p.installedVersion} AppImage from this Linux account${p.ownedEntry ? " and remove its launcher" : ""}? Your account data and any custom launcher will be kept.${duplicate ? " The installer will stay where it is." : ""}` :
            duplicate ? `Replace installed Pax ${p.installedVersion} with version ${p.version} and recreate the launcher? Pax will restart and remove the installer after a successful start.` :
              "Replace the desktop entry shown above and finish installing Pax?"}</div>
          <div style={row}>
            {button("Cancel", () => setConfirm(null))}
            {button(confirm === "remove" ? "Authorize removal" : confirm === "uninstall" ? "Uninstall AppImage" : duplicate ? "Confirm reinstall" : "Confirm replacement", () => act(confirm), "danger")}
          </div>
        </> : duplicate ? <div style={{ display: "grid", gap: 9 }}>
          {button("Open installed Pax and delete installer", () => act("open"), "primary")}
          {button("Reinstall Pax…", () => act("install"))}
          {button(p.system ? "Uninstall AppImage only…" : "Uninstall Pax for this user…", () => act("uninstall"))}
          {error && button("Open installed Pax and keep installer", () => act("openonly"))}
          {fallback && button("Run once without installing", () => act("portable"))}
        </div> : <div style={row}>
          {!startup && button(<><FolderOpen size={15} />Show in Files</>, () => act("show"))}
          {installed && !startup && button("Uninstall AppImage…", () => act("uninstall"))}
          {followUp && button("Keep both", () => act("retain"))}
          {canRemove && button(followUp ? `Authorize ${packageName} removal` : "Remove system package…", () => act("remove"), followUp ? "primary" : "normal")}
          {startup && switching && button("Keep existing and quit", () => act("keep"))}
          {fallback && button("Run once without installing", () => act("portable"))}
          {canInstall && button(label, () => act("install"), "primary")}
        </div>}
      </div>
    </section>
  );
}
