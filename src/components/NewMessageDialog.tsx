import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Check, LockKeyhole, X } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import { parseInviteUserInput } from "../utils/matrix";
import type { Room } from "../types/matrix";
import Dialog from "./Dialog";
import UserAvatar from "./UserAvatar";

export interface Recipient {
  userId: string;
  displayName: string | null;
  avatarUrl: string | null;
}

interface Props {
  userId: string;
  rooms: Room[];
  initialQuery?: string;
  peer?: Recipient;
  onClose: () => void;
  onStart: (people: Recipient[], name: string) => Promise<void>;
}

export default function NewMessageDialog({ userId, rooms, initialQuery = "", peer, onClose, onStart }: Props) {
  const { palette, typography } = useTheme();
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState(initialQuery);
  const [people, setPeople] = useState<Recipient[]>(peer ? [peer] : []);
  const [name, setName] = useState("");
  const [results, setResults] = useState<{ term: string; rows: Recipient[] } | null>(null);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const term = query.trim();
  const group = !!peer || people.length > 1;
  const field = { background: palette.bgTertiary, color: palette.textPrimary, borderColor: palette.border };

  useEffect(() => { input.current?.focus(); }, []);
  useEffect(() => {
    setResults(null);
    setSearchError(false);
    setSearching(!!term);
    if (!term) return;
    let live = true;
    const timer = setTimeout(() => {
      invoke<Recipient[]>("search_user_directory", { roomId: null, searchTerm: term, limit: 24 })
        .then(rows => { if (live) setResults({ term, rows }); })
        .catch(() => { if (live) setSearchError(true); })
        .finally(() => { if (live) setSearching(false); });
    }, 300);
    return () => { live = false; clearTimeout(timer); };
  }, [term]);

  const candidates = new Map<string, Recipient>();
  const exact = parseInviteUserInput(term);
  if (exact) candidates.set(exact, { userId: exact, displayName: null, avatarUrl: null });
  for (const r of rooms) {
    if (!r.dmPeerUserId || r.membership !== "joined") continue;
    if ((r.name + " " + r.dmPeerUserId).toLowerCase().includes(term.toLowerCase())) {
      candidates.set(r.dmPeerUserId, { userId: r.dmPeerUserId, displayName: r.name, avatarUrl: r.avatarUrl });
    }
  }
  if (results?.term === term) {
    for (const person of results.rows) candidates.set(person.userId, person);
  }
  candidates.delete(userId);
  const rows = [...candidates.values()].slice(0, term ? 54 : 24);

  function toggle(person: Recipient) {
    if (person.userId === peer?.userId || busy) return;
    setError("");
    if (people.some(p => p.userId === person.userId)) {
      setPeople(people.filter(p => p.userId !== person.userId));
    } else {
      setPeople([...people, person]);
      setQuery("");
    }
    input.current?.focus();
  }

  async function start() {
    if (busy || people.length < (group ? 2 : 1)) return;
    setBusy(true);
    setError("");
    try {
      await onStart(people, name.trim());
      onClose();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  }

  return (
    <Dialog aria-label={peer ? "Create group chat" : "New message"} className="message-picker"
      onClose={() => { if (!busy) onClose(); }}
      style={{ width: 440, display: "flex", flexDirection: "column", padding: 20, gap: 12,
        boxSizing: "border-box", fontSize: typography.fontSizeBase }}>
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
        <h2 style={{ margin: 0, fontSize: typography.fontSizeLarge }}>{peer ? "Create group chat" : "New message"}</h2>
        <button aria-label="Close" disabled={busy} onClick={onClose}><X size={18} /></button>
      </div>
      {people.length > 0 && (
        <div style={{ display: "flex", flexWrap: "wrap", gap: 5, maxHeight: 100, overflowY: "auto", flexShrink: 0 }}>
          {people.map(p => (
            <button key={p.userId} disabled={busy || peer?.userId === p.userId} title={p.userId}
              aria-label={peer?.userId === p.userId ? p.userId : "Remove " + p.userId}
              style={{ background: palette.bgActive, maxWidth: "100%", overflowWrap: "anywhere" }} onClick={() => toggle(p)}>
              {p.displayName || p.userId}{peer?.userId !== p.userId && <X size={13} />}
            </button>
          ))}
        </div>
      )}
      <input ref={input} aria-label="Search by name or Matrix ID" placeholder="Search by name or Matrix ID"
        style={field} value={query} disabled={busy} onChange={e => setQuery(e.target.value)}
        onKeyDown={e => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing && term && rows[0]
            && (exact === rows[0].userId || (!searching && rows.length === 1))) toggle(rows[0]);
        }} />
      <div style={{ overflowY: "auto", minHeight: 80, height: "min(30vh, 250px)" }}>
        <small role="status" style={{ color: palette.textSecondary }}>
          {searching ? "Searching..." : searchError ? "Directory unavailable. Enter a full Matrix ID." :
            term ? rows.length ? "People" : "No matches. Try a full Matrix ID." :
              rows.length ? "Recent conversations" : "Enter a name or @user:server to find someone."}
        </small>
        {rows.map(p => {
          const selected = people.some(other => other.userId === p.userId);
          return (
            <button key={p.userId} className="candidate" aria-pressed={selected}
              disabled={busy || peer?.userId === p.userId} onClick={() => toggle(p)}>
              <UserAvatar userId={p.userId} avatarUrlHint={p.avatarUrl} displayName={p.displayName} size={32} />
              <span><strong>{p.displayName || p.userId}</strong>
                {p.displayName && <small style={{ color: palette.textSecondary }}>{p.userId}</small>}
              </span>
              {selected && <Check size={17} color={palette.accent} />}
            </button>
          );
        })}
      </div>
      {group && <>
        <input style={field} aria-label="Group name" placeholder="Group name (optional)" value={name}
          disabled={busy} onChange={e => setName(e.target.value)} />
        <small style={{ color: palette.textSecondary }}><LockKeyhole size={12} /> A new encrypted chat. Only selected people will be invited.</small>
      </>}
      {error && <div role="alert" style={{ overflowWrap: "anywhere" }}>{error}</div>}
      <button className="primary" style={{ background: palette.accent }}
        disabled={busy || people.length < (group ? 2 : 1)} onClick={start}>
        {busy ? "Opening..." : group ? "Start group chat" : "Start chat"}
      </button>
    </Dialog>
  );
}
