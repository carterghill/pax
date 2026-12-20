import { useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, Compass, LogIn, Plus, Search, SquarePen, Users } from "lucide-react";
import type { Room } from "../types/matrix";
import { useTheme } from "../theme/ThemeContext";
import { avatarSrc } from "../utils/avatarSrc";
import { homeSections } from "../utils/homeRoomOrdering";
import UserAvatar from "./UserAvatar";
import "./HomeInbox.css";

export function GroupAvatar({ room, hideImage, size = 28 }: { room: Room; hideImage?: boolean; size?: number }) {
  const ids = room.groupAvatarUserIds ?? [];
  if (!hideImage && room.avatarUrl) {
    return <img alt="" src={avatarSrc(room.avatarUrl)} width={size} height={size} style={{ borderRadius: "50%", objectFit: "cover" }} />;
  }
  if (hideImage || ids.length < 2) return <Users size={size * 0.72} />;
  return (
    <span style={{ position: "relative", width: size, height: size, flexShrink: 0 }}>
      {ids.slice(0, 2).map((id, index) => (
        <UserAvatar key={id} userId={id} size={Math.round(size * 0.7)}
          style={{ position: "absolute", ...(index ? { bottom: 0, right: 0 } : { top: 0, left: 0 }) }} />
      ))}
    </span>
  );
}

export interface HomeActions {
  onMessage: (query?: string) => void;
  onRoom: (tab: "create" | "join") => void;
  onBrowse: () => void;
}

interface InboxProps extends HomeActions {
  rooms: Room[];
  renderRoom: (room: Room) => ReactNode;
  isUnread: (id: string) => boolean;
  roomBadgeCount: (room: Room) => number;
}

export default function HomeInbox({ rooms, renderRoom, isUnread, roomBadgeCount, onMessage, onRoom, onBrowse }: InboxProps) {
  const { palette, typography } = useTheme();
  const [query, setQuery] = useState("");
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [showActions, setShowActions] = useState(false);
  const term = query.trim().toLowerCase();
  const { favorites, messages, standalone } = homeSections(rooms, term);
  const hasMatches = favorites.length + messages.length + standalone.length > 0;
  const sections = [
    { title: "Favorites", list: favorites },
    { title: "Direct Messages", list: messages, action: "New message" },
    { title: "Rooms", list: standalone, action: "Room actions" },
  ];
  const compose = () => {
    onMessage(query.trim());
    setQuery("");
  };

  return (
    <div className="home-inbox" style={{ color: palette.textSecondary, fontSize: typography.fontSizeSmall }}>
      <label className="inbox-search" style={{ background: palette.bgTertiary }}>
        <Search size={15} />
        <input type="search" value={query} placeholder="Find a conversation" aria-label="Find a conversation"
          style={{ color: palette.textPrimary }}
          onChange={event => setQuery(event.target.value)}
          onKeyDown={event => {
            if (event.key === "Enter" && term && !hasMatches && !event.nativeEvent.isComposing) compose();
          }} />
      </label>
      {term && <button className="inbox-find" onClick={compose}><SquarePen size={15} /> Find people to message</button>}
      {term && !hasMatches && <p role="status">No matching conversations</p>}
      {sections.map(({ title, list, action }) => {
        if (!action && !list.length) return null;
        const open = !!term || !collapsed[title];
        const count = open ? 0 : list.reduce((n, r) => n + Math.max(roomBadgeCount(r), Number(isUnread(r.id))), 0);
        const roomActions = title === "Rooms";
        return (
          <section key={title} onBlur={event => {
            if (roomActions && !event.currentTarget.contains(event.relatedTarget)) setShowActions(false);
          }}>
            <div className="inbox-section">
              <button aria-expanded={open} disabled={!!term}
                onClick={() => setCollapsed(prev => ({ ...prev, [title]: !prev[title] }))}>
                {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                {title}
                {count > 0 && <span aria-label={count + " unread"} style={{ background: palette.accent }}>{count}</span>}
              </button>
              {action && <button aria-label={action} title={action} aria-expanded={roomActions ? showActions : undefined}
                onClick={roomActions ? () => setShowActions(v => !v) : compose}>
                <Plus size={17} />
              </button>}
            </div>
            {roomActions && showActions && (
              <div className="inbox-actions" style={{ background: palette.bgTertiary, color: palette.textPrimary }}
                onKeyDown={e => { if (e.key === "Escape") setShowActions(false); }}
                onClick={() => { setQuery(""); setShowActions(false); }}>
                <button onClick={() => onRoom("create")}><Plus size={15} /> Create a room</button>
                <button onClick={() => onRoom("join")}><LogIn size={15} /> Join a room</button>
                <button onClick={onBrowse}><Compass size={15} /> Browse public rooms</button>
              </div>
            )}
            {open && list.map(renderRoom)}
          </section>
        );
      })}
    </div>
  );
}
