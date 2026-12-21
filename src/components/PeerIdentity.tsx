import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Shield, ShieldAlert, ShieldCheck } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import { useEncryption } from "../context/EncryptionContext";
import Dialog from "./Dialog";

type Trust = "unverified" | "verified" | "changed" | "verificationLost";
interface Identity { fingerprint: string; trust: Trust }
interface Peer { accountId: string; roomId: string; userId: string }
interface Warning { userId: string; trust: "changed" | "verificationLost" }

const labels: Record<Trust, string> = {
  unverified: "Unverified identity",
  verified: "Verified identity",
  changed: "Encryption identity changed",
  verificationLost: "Identity no longer verified",
};

export function Fingerprint({ value }: { value: string }) {
  const { palette } = useTheme();
  return <code dir="ltr" style={{ display: "block", borderRadius: 6, background: palette.bgPrimary,
    padding: "10px 12px", fontSize: 15, lineHeight: 1.7, letterSpacing: "0.04em", userSelect: "text",
    fontVariantLigatures: "none", overflowWrap: "anywhere" }}>
    {value.match(/.{1,4}/g)?.join(" ")}
  </code>;
}

function TrustIcon({ trust }: { trust?: Trust }) {
  const { palette, resolvedColorScheme } = useTheme();
  const dark = resolvedColorScheme === "dark";
  if (trust === "verified") return <ShieldCheck size={19} color={dark ? "#57d6a2" : "#11704d"} />;
  if (trust === "changed" || trust === "verificationLost") {
    return <ShieldAlert size={19} color={dark ? "#ffc163" : "#914408"} />;
  }
  return <Shield size={19} color={palette.textSecondary} />;
}

// Event refreshes only read the store. A network query here could itself
// produce another identity event.
function usePeerIdentity({ accountId, roomId, userId }: Peer) {
  const [identity, setIdentity] = useState<Identity | null>();
  const [error, setError] = useState("");
  const revision = useRef(0);
  const load = useCallback(async (refreshKeys: boolean) => {
    const request = ++revision.current;
    try {
      const next = await invoke<Identity | null>("get_peer_identity", { accountId, roomId, userId, refreshKeys });
      if (request === revision.current) {
        setIdentity(next);
        setError("");
      }
    } catch (e) {
      if (request === revision.current) {
        setIdentity(undefined);
        setError(String(e));
      }
    }
  }, [accountId, roomId, userId]);

  useEffect(() => {
    let active = true;
    const subscriptions = [
      listen<string[]>("peer-identities-changed", ({ payload }) => {
        if (active && payload.includes(userId)) void load(false);
      }),
      // Cross-signatures are trusted only while our own identity is verified.
      listen("encryption-identity-changed", () => { if (active) void load(false); }),
    ];
    void Promise.allSettled(subscriptions).then(() => { if (active) void load(true); });
    return () => {
      active = false;
      revision.current++;
      for (const subscription of subscriptions) void subscription.then(stop => stop()).catch(() => {});
    };
  }, [load, userId]);
  return { identity, error, load };
}

export function PeerIdentityButton({ compact, ...peer }: Peer & { compact?: boolean }) {
  const { palette, typography } = useTheme();
  const [open, setOpen] = useState(false);
  const { identity, error } = usePeerIdentity(peer);
  const label = identity ? labels[identity.trust] : error || identity === null ? "Identity unavailable" : "Checking identity…";
  const title = `${label} · Review ${peer.userId}`;
  return <>
    <button type="button" title={title} aria-label={title} onClick={() => setOpen(true)}
      style={{ display: "flex", alignItems: "center", gap: 8, cursor: "pointer", borderRadius: 6,
        color: palette.textPrimary, fontSize: typography.fontSizeSmall, flexShrink: 0,
        ...compact ? { border: 0, background: "transparent", padding: 4 }
          : { width: "100%", marginTop: 12, padding: 10, border: `1px solid ${palette.border}`, background: palette.bgTertiary } }}>
      <TrustIcon trust={identity?.trust} />
      {!compact && <>{label}<strong style={{ marginLeft: "auto" }}>{identity?.trust === "unverified" ? "Verify" : "Review"}</strong></>}
    </button>
    {open && <VerificationDialog {...peer} onClose={() => setOpen(false)} />}
  </>;
}

function VerificationDialog({ onClose, ...peer }: Peer & { onClose: () => void }) {
  const { palette, typography } = useTheme();
  const { status } = useEncryption();
  const { identity, error, load } = usePeerIdentity(peer);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");
  const [compared, setCompared] = useState<string>();
  const fingerprint = identity?.fingerprint;
  const verified = identity?.trust === "verified";
  const changed = identity?.trust === "changed" || identity?.trust === "verificationLost";
  useEffect(() => { setCompared(undefined); }, [fingerprint]);
  const verify = async () => {
    if (busy || !fingerprint || compared !== fingerprint) return;
    setBusy(true);
    setFailure("");
    try {
      await invoke("verify_peer_identity", { accountId: peer.accountId, userId: peer.userId, fingerprint });
    } catch (e) {
      setFailure(String(e));
    } finally {
      setCompared(undefined);
      await load(false);
      setBusy(false);
    }
  };
  const button: CSSProperties = { cursor: "pointer", padding: "9px 14px", borderRadius: 7, font: "inherit",
    color: palette.textPrimary, background: palette.bgTertiary, border: `1px solid ${palette.border}` };
  const enabled = !busy && !!fingerprint && compared === fingerprint;
  return <Dialog aria-label="Verify encryption identity" onClose={() => { if (!busy) onClose(); }}
    style={{ width: 430, boxSizing: "border-box", padding: 22, fontSize: typography.fontSizeBase, lineHeight: 1.5 }}>
    <h2 style={{ margin: 0, fontSize: typography.fontSizeLarge, display: "flex", alignItems: "center", gap: 8 }}>
      <TrustIcon trust={identity?.trust} />
      <span role="status">{identity ? labels[identity.trust] : "Encryption identity"}</span>
    </h2>
    <bdi dir="ltr" style={{ display: "block", overflowWrap: "anywhere", marginTop: 6 }}>{peer.userId}</bdi>
    {error ? <p role="alert">{error}</p> : identity === undefined ? <p role="status">Checking identity…</p>
      : !identity ? <p>No encryption identity is available for this account yet. Pax can only send them new room keys after they set up encryption and verify a device.</p> : <>
        {changed && <p role="alert">{identity.trust === "verificationLost"
          ? "You previously verified this person. To resume sending encrypted messages, verify their new identity."
          : "This person’s encryption key has changed."} They may have reset encryption. Check with them before sharing sensitive information.</p>}
        {!verified && <p>Compare this fingerprint in person or over a trusted call. Ask them to read <strong>Your fingerprint</strong> from Settings → Encryption. If any character differs, close this window.</p>}
        <p style={{ marginBottom: 4, color: palette.textSecondary }}>Their fingerprint</p>
        <Fingerprint value={identity.fingerprint} />
        {status?.fingerprint && <details style={{ marginTop: 12 }}>
          <summary style={{ cursor: "pointer" }}>Your fingerprint</summary>
          <Fingerprint value={status.fingerprint} />
        </details>}
        {!verified && <label style={{ display: "flex", alignItems: "flex-start", gap: 8, marginTop: 18 }}>
          <input type="checkbox" disabled={busy} checked={compared === identity.fingerprint}
            onChange={e => setCompared(e.target.checked ? identity.fingerprint : undefined)} />
          I checked with this person and every character matches.
        </label>}
      </>}
    {failure && <p role="alert">{failure}</p>}
    <div style={{ display: "flex", flexWrap: "wrap", justifyContent: "flex-end", gap: 10, marginTop: 20 }}>
      <button type="button" style={button} disabled={busy} onClick={onClose}>Close</button>
      {error || identity === null ? <button type="button" style={button} onClick={() => void load(true)}>Try again</button>
        : identity && !verified && <button type="button" disabled={!enabled} onClick={() => void verify()}
          style={{ ...button, background: palette.accent, color: "white", opacity: enabled ? 1 : 0.55, cursor: enabled ? "pointer" : "default" }}>
          {busy ? "Verifying…" : "Verify identity"}
        </button>}
    </div>
  </Dialog>;
}

export function RoomIdentityWarnings({ roomId, accountId }: Pick<Peer, "roomId" | "accountId">) {
  const { palette, typography } = useTheme();
  const { status } = useEncryption();
  // The backend exposes our fingerprint only when the SDK trusts our own identity.
  const needsSetup = status && !status.fingerprint;
  const [warnings, setWarnings] = useState<Warning[]>([]);
  const [review, setReview] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let active = true;
    let pending = false;
    let running = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function refresh() {
      if (!active) return;
      if (running) { pending = true; return; }
      running = true;
      try {
        const next = await invoke<Warning[]>("get_room_identity_warnings", { roomId });
        if (active) { setWarnings(next); setFailed(false); }
      } catch {
        if (active) setFailed(true);
      } finally {
        running = false;
        if (pending && active) { pending = false; schedule(); }
      }
    }
    function schedule() {
      // Coalesce bursts without postponing warnings during a busy sync.
      if (!active || timer !== undefined) return;
      timer = setTimeout(() => { timer = undefined; void refresh(); }, 100);
    }
    const subscriptions = [
      listen("peer-identities-changed", schedule),
      listen("encryption-identity-changed", schedule),
      listen("sync-ready", schedule),
      listen<{ roomId: string; membershipChanged: boolean }>("room-members-changed", ({ payload }) => {
        if (payload.roomId === roomId && payload.membershipChanged) schedule();
      }),
    ];
    void Promise.allSettled(subscriptions).then(refresh);
    return () => {
      active = false;
      clearTimeout(timer);
      for (const subscription of subscriptions) void subscription.then(stop => stop()).catch(() => {});
    };
  }, [roomId, retry]);

  if (!needsSetup && !warnings.length && !review && !failed) return null;
  const button: CSSProperties = { color: palette.textPrimary, font: "inherit", fontWeight: 600, cursor: "pointer",
    borderRadius: 6, padding: "5px 10px", background: palette.bgSecondary, border: `1px solid ${palette.border}` };
  return <>
    {(needsSetup || failed || warnings.length > 0) && <div role="alert" style={{ maxHeight: "25%", overflowY: "auto", flexShrink: 0,
      borderBottom: `1px solid ${palette.border}`, background: "rgba(235, 157, 38, .13)", color: palette.textPrimary,
      fontSize: typography.fontSizeSmall, padding: "8px 14px", lineHeight: 1.5 }}>
      {needsSetup && <div>Before sending encrypted messages, {status.hasIdentity
        ? "verify this device or restore your keys" : "set up encryption"} in Settings → Encryption.</div>}
      {warnings.map(({ userId, trust }) => <div key={userId} style={{ display: "flex", alignItems: "center", gap: 10, padding: "3px 0" }}>
        <TrustIcon trust={trust} />
        <div style={{ flex: 1, minWidth: 0, overflowWrap: "anywhere" }}>
          <strong>{labels[trust]}</strong> · <bdi dir="ltr">{userId}</bdi>
          <div>{trust === "verificationLost"
            ? "Verify their new fingerprint to resume sending encrypted messages."
            : "Check with this person before sharing sensitive information."}</div>
        </div>
        <button type="button" style={button} aria-label={`Review identity for ${userId}`} onClick={() => setReview(userId)}>Review</button>
      </div>)}
      {failed && <>Couldn’t check member identities. <button type="button" style={button} onClick={() => setRetry(v => v + 1)}>Retry</button></>}
    </div>}
    {review && <VerificationDialog key={review} roomId={roomId} accountId={accountId} userId={review} onClose={() => setReview(undefined)} />}
  </>;
}
