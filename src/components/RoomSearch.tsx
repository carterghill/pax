import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { Search, X } from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { getMessages, searchRoomMessages } from "../features/chat/api";
import { emptySearchFilters, matchesRoomSearch, resultSnippet, type SearchFilters } from "../features/chat/messages/roomSearch";
import { applyMessageEdit, type MessageEditPayload, type MessageRedactedPayload } from "../hooks/useMessages";
import { useRoomMembers } from "../hooks/useRoomMembers";
import { useResolveMemberLabel } from "../hooks/useResolveMemberLabel";
import MemberName from "./MemberName";
import { useIgnoredUsers } from "../context/IgnoredUsersContext";
import { useTheme } from "../theme/ThemeContext";
import type { Message, Room } from "../types/matrix";
import AppUpdateButton from "./AppUpdateButton";
import "./RoomSearch.css";

interface Props {
  room: Room;
  userId: string;
  loaded: Message[];
  historyCursor: string | null | undefined;
  onSelect: (eventId: string) => void;
  onClose: () => void;
}

/** Remounted for each server query, so a late response cannot replace a newer search. */
function Results({ room, userId, term, filters, localRows, localComplete, historyBusy, historyError,
  loadHistory, edits, redactions, onSelect }: {
  room: Room; userId: string; term: string; filters: SearchFilters; localRows: Message[];
  localComplete: boolean; historyBusy: boolean; historyError: string; loadHistory: () => void;
  edits: Map<string, MessageEditPayload>; redactions: Set<string>; onSelect: Props["onSelect"];
}) {
  const { userIds: ignored } = useIgnoredUsers();
  const { resolveMemberLabel } = useResolveMemberLabel(room.id);
  const [remote, setRemote] = useState<Message[]>([]);
  const [next, setNext] = useState<string | null>(null);
  const [localOnly, setLocalOnly] = useState(room.isEncrypted === true || !term);
  const [busy, setBusy] = useState(!localOnly);
  const [error, setError] = useState("");
  const [request, setRequest] = useState<{ token: string | null }>({ token: null });
  const { sender } = filters;
  useEffect(() => {
    if (localOnly) return;
    let cancelled = false;
    setBusy(true);
    setError("");
    const timer = window.setTimeout(async () => {
      try {
        const page = await searchRoomMessages(room.id, term, sender, request.token);
        if (cancelled) return;
        if (!page) {
          setRemote([]);
          setLocalOnly(true);
          return;
        }
        setRemote(previous => request.token ? [...previous, ...page.messages] : page.messages);
        setNext(page.prevBatch !== request.token ? page.prevBatch : null);
      } catch {
        if (!cancelled) setError("Couldn’t search the homeserver.");
      } finally {
        if (!cancelled) setBusy(false);
      }
    }, request.token ? 0 : 300);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [room.id, term, sender, request, localOnly]);

  const results = useMemo(() => {
    const byId = new Map(remote.map(message => [message.eventId, message]));
    const serverHits = new Set(byId.keys());
    for (const message of localRows) {
      const previous = byId.get(message.eventId);
      if (!previous || !message.decryptionFailed || previous.decryptionFailed) byId.set(message.eventId, message);
    }
    const matches: Message[] = [];
    for (const [id, original] of byId) {
      if (ignored.has(original.sender) || redactions.has(id)) continue;
      const edit = edits.get(id);
      const message = edit ? applyMessageEdit([original], edit)[0] : original;
      // The homeserver can use stemming. Recheck text locally for edited results.
      const localTerm = !message.edited && serverHits.has(id) ? "" : term;
      if (matchesRoomSearch(message, filters, userId, localTerm)) matches.push(message);
    }
    return matches.sort((a, b) => b.timestamp - a.timestamp || a.eventId.localeCompare(b.eventId));
  }, [remote, localRows, ignored, redactions, edits, term, filters, userId]);

  return <>
    <div className="room-search-status" role="status">
      {busy || historyBusy ? "Searching…" : results.length
        ? `${results.length} ${results.length === 1 ? "match" : "matches"}${localOnly && !localComplete ? " in loaded history" : ""}`
        : localOnly && !localComplete ? "No matches in loaded history."
        : next ? "No matches on this page." : error ? "" : "No matches."}
      {localOnly && room.isEncrypted && <span> · Search stays on this device</span>}
    </div>
    {localOnly && localRows.some(m => m.decryptionFailed) && <div className="room-search-status">Messages this device couldn’t decrypt are excluded.</div>}
    <ul className="room-search-results">
      {results.map(message => <li key={message.eventId}>
        <button type="button" onClick={() => onSelect(message.eventId)}>
          <span className="room-search-byline"><strong>
            <MemberName userId={message.sender} label={resolveMemberLabel(message.sender, message.senderName)} />
          </strong>
            <time dateTime={new Date(message.timestamp).toISOString()}>{new Date(message.timestamp).toLocaleString()}</time>
          </span>
          <span>{resultSnippet(message, term)}</span>
        </button>
      </li>)}
    </ul>
    {error && <div role="status">{error} <button onClick={() => setRequest({ ...request })}>Retry</button>{" "}
      <button onClick={() => { setLocalOnly(true); setError(""); setRemote([]); }}>Search on this device</button></div>}
    {historyError && localOnly && <div role="status">{historyError}</div>}
    {!error && !localOnly && next && <button disabled={busy} onClick={() => setRequest({ token: next })}>More results</button>}
    {localOnly && !localComplete && <button disabled={historyBusy} onClick={loadHistory}>Search older messages</button>}
  </>;
}

export default function RoomSearch({ room, userId, loaded, historyCursor, onSelect, onClose }: Props) {
  const { palette, spacing } = useTheme();
  const { members } = useRoomMembers(room.id);
  const { userIds: ignored } = useIgnoredUsers();
  const memberPicker = useRef<HTMLDetailsElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [text, setText] = useState("");
  const [from, setFrom] = useState("");
  const [filters, setFilters] = useState(emptySearchFilters);
  // Capture the visible window with its cursor. Live updates can trim the timeline during search.
  const [pages, setPages] = useState<Message[]>(loaded);
  const [reachedStart, setReachedStart] = useState(historyCursor === null);
  const cursor = useRef<string | null>(historyCursor ?? null);
  const inFlight = useRef(false);
  const [historyBusy, setHistoryBusy] = useState(false);
  const [historyError, setHistoryError] = useState("");
  const [redactions, setRedactions] = useState(() => new Set<string>());
  const [edits, setEdits] = useState(() => new Map<string, MessageEditPayload>());
  const localRows = useMemo(() => pages.concat(loaded), [pages, loaded]);
  const term = text.trim();
  const active = Boolean(term || filters.sender || filters.after || filters.before || filters.has || filters.mentionsMe);
  const memberMatches = useMemo(() => {
    const needle = from.trim().toLowerCase();
    return members.filter(m => !ignored.has(m.userId)
      && `${m.displayName ?? ""} ${m.userId}`.toLowerCase().includes(needle)).slice(0, 60);
  }, [members, ignored, from]);
  function selectSender(sender: string) {
    setFilters(previous => ({ ...previous, sender }));
    setFrom("");
    if (memberPicker.current) {
      memberPicker.current.open = false;
      memberPicker.current.querySelector("summary")?.focus();
    }
  }

  useEffect(() => {
    input.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      const find = (e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "f";
      if (e.key !== "Escape" && !find) return;
      if (e.isComposing || e.defaultPrevented || document.querySelector('[aria-modal="true"]')) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        onClose();
      } else {
        input.current?.focus();
        input.current?.select();
      }
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  useEffect(() => {
    const subscriptions = [
      listen<MessageRedactedPayload>("room-message-redacted", ({ payload }) => {
        if (payload.roomId === room.id) setRedactions(prev => new Set(prev).add(payload.redactedEventId));
      }),
      listen<MessageEditPayload>("room-message-edit", ({ payload }) => {
        if (payload.roomId === room.id) setEdits(prev => new Map(prev).set(payload.targetEventId, payload));
      }),
    ];
    return () => { for (const sub of subscriptions) void sub.then(stop => stop(), () => {}); };
  }, [room.id]);

  async function loadHistory() {
    if (inFlight.current || reachedStart) return;
    inFlight.current = true;
    setHistoryBusy(true);
    setHistoryError("");
    try {
      // Search has its own pagination cursor. Looking further back never moves the chat.
      const page = await getMessages({ roomId: room.id, from: cursor.current, limit: 100 });
      setPages(previous => [...previous, ...page.messages]);
      setReachedStart(!page.prevBatch || page.prevBatch === cursor.current);
      cursor.current = page.prevBatch;
    } catch {
      setHistoryError("Couldn’t load older messages. Try again.");
    } finally {
      inFlight.current = false;
      setHistoryBusy(false);
    }
  }

  const theme = {
    "--search-bg": palette.bgSecondary, "--search-field": palette.bgPrimary,
    "--search-text": palette.textPrimary, "--search-muted": palette.textSecondary,
    "--search-border": palette.border, "--search-hover": palette.bgHover, "--search-accent": palette.accent,
    height: spacing.headerHeight,
  } as CSSProperties;
  return <section role="search" aria-label="Room messages" className="room-search" style={theme}>
    <div className="room-search-bar">
      <Search size={19} aria-hidden="true" />
      <input ref={input} type="text" role="searchbox" enterKeyHint="search" aria-label="Search this room" placeholder="Search this room"
        value={text} onChange={e => setText(e.target.value)} />
      <button type="button" aria-label="Close search" title="Close search (Esc)" onClick={onClose}><X size={18} /></button>
      <AppUpdateButton />
    </div>
    <div className="room-search-panel">
      <div className="room-search-filters">
        <div className="room-search-sender">From
          <details ref={memberPicker}>
            <summary aria-label={`From: ${filters.sender || "Anyone"}`} title={filters.sender || "Anyone"}>{filters.sender || "Anyone"}</summary>
            <div className="room-search-members">
              <input aria-label="Find a sender" placeholder="Name or Matrix ID" value={from} onChange={e => setFrom(e.target.value)} />
              <button onClick={() => selectSender("")}>Anyone</button>
              {memberMatches.map(m => <button key={m.userId} onClick={() => selectSender(m.userId)}>
                {m.displayName && <strong>{m.displayName} </strong>}{m.userId}
              </button>)}
              {/^@[^:\s]+:[^\s]+$/.test(from.trim()) && !ignored.has(from.trim()) && !memberMatches.some(m => m.userId === from.trim())
                && <button onClick={() => selectSender(from.trim())}>{from.trim()}</button>}
            </div>
          </details>
        </div>
        <label>Has<select value={filters.has} onChange={e => setFilters({ ...filters, has: e.target.value as SearchFilters["has"] })}>
          <option value="">Anything</option><option value="file">File</option><option value="image">Image</option><option value="link">Link</option>
        </select></label>
        <label>On or after<input type="date" value={filters.after} onChange={e => setFilters({ ...filters, after: e.target.value })} /></label>
        <label>Before<input type="date" value={filters.before} onChange={e => setFilters({ ...filters, before: e.target.value })} /></label>
      </div>
      <label className="room-search-mentions"><input type="checkbox" checked={filters.mentionsMe}
        onChange={e => setFilters({ ...filters, mentionsMe: e.target.checked })} /> Mentions me</label>
      {filters.after && filters.before && filters.after >= filters.before
        ? <p role="status">Choose a Before date later than the start date.</p>
        : active && <Results key={JSON.stringify([term, filters.sender, room.isEncrypted])}
          room={room} userId={userId} term={term} filters={filters} localRows={localRows}
          localComplete={reachedStart} historyBusy={historyBusy} historyError={historyError}
          loadHistory={loadHistory} edits={edits} redactions={redactions} onSelect={onSelect} />}
    </div>
  </section>;
}
