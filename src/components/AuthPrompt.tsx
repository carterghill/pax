import { useState } from "react";
import { emit } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

type Policy = { name: string; version: string; url: string };
export type Prompt = { reply: string } & (
  | { kind: "browser"; details: null }
  | { kind: "passwordMode"; details: { userId: string; homeserver: string; signOutDeviceId?: string } }
  | { kind: "token" | "email"; details: boolean }
  | { kind: "verify" | "fallback"; details: string }
  | { kind: "terms"; details: Policy[] }
);

export default function AuthPrompt({ prompt, onDone }: { prompt: Prompt; onDone: () => void }) {
  const { palette } = useTheme();
  const [answer, setAnswer] = useState("");
  const [error, setError] = useState("");
  const [opened, setOpened] = useState(false);
  const [matrixConfirmed, setMatrixConfirmed] = useState(false);
  const { kind, details } = prompt;
  const signingOut = kind === "passwordMode" && details.signOutDeviceId !== undefined;
  const title = {
    browser: "Continue in your browser",
    passwordMode: signingOut ? "Verify your password to sign out" : "Choose how to sign in",
    token: "Registration token",
    email: "Verify your email",
    verify: "Check your inbox",
    fallback: "Complete verification",
    terms: "Homeserver terms",
  }[kind];
  const canSubmit = kind === "passwordMode"
    ? answer === "pax-password" || (answer === "matrix-password" && matrixConfirmed)
    : kind !== "browser" && (kind !== "fallback" || opened);
  const button = { border: 0, padding: "10px 14px", borderRadius: 7, font: "inherit", cursor: "pointer" };
  async function reply(value: string | null) {
    try {
      await emit(prompt.reply, value);
      onDone();
    } catch { setError("Could not send your answer. Try again."); }
  }
  return (
    <Dialog aria-labelledby="auth-step" onClose={() => void reply(null)}
      style={kind === "passwordMode" ? { width: 480, padding: 20 } : { width: 400, padding: 24 }}>
      <form style={{ display: "grid", gap: kind === "passwordMode" ? 12 : 16, lineHeight: 1.5, color: palette.textSecondary }}
        onSubmit={(e) => {
          e.preventDefault();
          if (!canSubmit) return;
          if (kind === "passwordMode" && answer === "matrix-password") void reply("send-matrix-password");
          else void reply(kind === "terms" ? "accept" : answer.trim());
        }}>
        <h2 id="auth-step" style={{ margin: 0, fontSize: 20, color: palette.textPrimary }}>{title}</h2>
        {kind === "passwordMode" && <>
          <span style={{ overflowWrap: "anywhere" }}>
            {signingOut && <>You’re signing out device <code><bdi>{details.signOutDeviceId}</bdi></code>. </>}
            Pax couldn’t find a sign-in method in the public profile for <strong>{details.userId}</strong>.
            Your password hasn’t been sent.
          </span>
          <div role="radiogroup" aria-labelledby="auth-step" style={{ display: "grid", gap: 8 }}>
            {[
              { mode: "pax-password", label: "Pax sign-in", hint: "Your password stays on this device and also unlocks your encrypted history." },
              { mode: "matrix-password", label: "Standard Matrix", hint: "This password works in other Matrix apps. Your homeserver receives it directly." },
            ].map(({ mode, label, hint }) => (
              <label key={mode} style={{ display: "flex", alignItems: "start", gap: 10, padding: "8px 12px", cursor: "pointer",
                borderRadius: 8, border: `1px solid ${answer === mode ? palette.accent : palette.border}` }}>
                <input type="radio" name="passwordMode" value={mode} checked={answer === mode}
                  onChange={() => { setAnswer(mode); setMatrixConfirmed(false); }} style={{ marginTop: 5 }} />
                <span><strong style={{ color: palette.textPrimary }}>{label}</strong><br />{hint}</span>
              </label>
            ))}
          </div>
          {answer === "matrix-password" ? <>
            <span role="alert" style={{ color: palette.textPrimary }}>
              If you entered a Pax password, the server could unlock your encrypted history even if {signingOut ? "verification" : "sign-in"} fails.
            </span>
            <label style={{ display: "flex", alignItems: "start", gap: 10, cursor: "pointer", overflowWrap: "anywhere" }}>
              <input type="checkbox" required checked={matrixConfirmed} onChange={e => setMatrixConfirmed(e.target.checked)} style={{ marginTop: 5 }} />
              <span>I agree to send my password to <strong>{details.homeserver}</strong> for this {signingOut ? "device sign-out" : "sign-in"}.</span>
            </label>
            <details>
              <summary style={{ cursor: "pointer" }}>What if I shared the wrong password?</summary>
              <p style={{ marginTop: 8 }}>For Standard Matrix, change an exposed password with your homeserver. If you also shared your recovery key, replace it in Settings → Encryption on a verified device.</p>
              <p style={{ marginTop: 8 }}>For Pax sign-in, stay signed in on a trusted device, back up your history and contact your server administrator. A server password reset can break Pax sign-in.</p>
            </details>
          </> : <span>Unsure? Check Settings → Account on a signed-in device or try Pax first. Pax won’t switch methods if {signingOut ? "verification" : "sign-in"} fails.</span>}
        </>}
        {kind === "browser" && <span>Finish signing in on the homeserver’s website. Pax will continue automatically.</span>}
        {(kind === "email" || kind === "token") && <>
          {details && <span role="alert">{kind === "email" ? "Verification is incomplete. Request another link." : "That token wasn’t accepted. Try another."}</span>}
          <input placeholder={kind === "email" ? "Email address" : "Enter your registration token"}
            aria-label={title} required type={kind === "email" ? "email" : "password"}
            autoComplete={kind === "email" ? "email" : "off"} value={answer} onChange={e => setAnswer(e.target.value)}
            style={{ font: "inherit", padding: 10, borderRadius: 6, background: palette.bgTertiary, color: palette.textPrimary, border: `1px solid ${palette.border}` }} />
        </>}
        {kind === "verify" && <span>Follow the verification link sent to <strong>{details}</strong>, then return here.</span>}
        {kind === "terms" && details.map((policy, index) => (
          <label key={index}><input type="checkbox" required /> I accept the <a href={policy.url} style={{ color: palette.accent }}>{policy.name}</a> (version {policy.version})</label>
        ))}
        {kind === "fallback" && <button type="button" style={{ ...button, background: palette.bgTertiary, color: palette.textPrimary }}
          onClick={() => void openUrl(details).then(() => setOpened(true)).catch(() => setError("Could not open your browser."))}>
          Open the server’s verification page
        </button>}
        {error && <span role="alert">{error}</span>}
        <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
          <button type="button" onClick={() => void reply(null)} style={{ ...button, background: "transparent", color: palette.textSecondary }}>Cancel</button>
          {kind !== "browser" && <button type="submit" disabled={!canSubmit}
            style={{ ...button, background: palette.accent, color: "#fff", opacity: canSubmit ? 1 : 0.5 }}>
            {signingOut ? "Sign out device" : kind === "passwordMode" ? "Sign in" : kind === "email" ? "Send link" : kind === "verify" || kind === "fallback" ? "I’ve verified" : "Continue"}
          </button>}
        </div>
      </form>
    </Dialog>
  );
}
