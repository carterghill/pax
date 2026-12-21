import { useState } from "react";
import { emit } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useTheme } from "../theme/ThemeContext";
import Dialog from "./Dialog";

type Policy = { name: string; version: string; url: string };
export type Prompt = { reply: string } & (
  | { kind: "browser"; details: null }
  | { kind: "token" | "email"; details: boolean }
  | { kind: "verify" | "fallback"; details: string }
  | { kind: "terms"; details: Policy[] }
);

export default function AuthPrompt({ prompt, onDone }: { prompt: Prompt; onDone: () => void }) {
  const { palette } = useTheme();
  const [answer, setAnswer] = useState("");
  const [error, setError] = useState("");
  const [opened, setOpened] = useState(false);
  const { kind, details } = prompt;
  const title = {
    browser: "Continue in your browser",
    token: "Registration token",
    email: "Verify your email",
    verify: "Check your inbox",
    fallback: "Complete verification",
    terms: "Homeserver terms",
  }[kind];
  const button = { border: 0, padding: "10px 14px", borderRadius: 7, font: "inherit", cursor: "pointer" };
  async function reply(value: string | null) {
    try {
      await emit(prompt.reply, value);
      onDone();
    } catch { setError("Could not send your answer. Try again."); }
  }
  return (
    <Dialog aria-labelledby="auth-step" onClose={() => void reply(null)} style={{ width: 400, padding: 24 }}>
      <form style={{ display: "grid", gap: 16, lineHeight: 1.5, color: palette.textSecondary }}
        onSubmit={(e) => {
          e.preventDefault();
          if (kind !== "browser") void reply(kind === "terms" ? "accept" : answer.trim());
        }}>
        <h2 id="auth-step" style={{ margin: 0, fontSize: 20, color: palette.textPrimary }}>{title}</h2>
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
          {kind !== "browser" && <button type="submit" disabled={kind === "fallback" && !opened}
            style={{ ...button, background: palette.accent, color: "#fff", opacity: kind === "fallback" && !opened ? 0.5 : 1 }}>
            {kind === "email" ? "Send link" : kind === "verify" || kind === "fallback" ? "I’ve verified" : "Continue"}
          </button>}
        </div>
      </form>
    </Dialog>
  );
}
