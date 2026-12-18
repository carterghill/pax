import type { Room } from "../types/matrix";
import { isPendingDmRoomId, VOICE_ROOM_TYPE } from "./matrix.ts";

/** Matches Rust `get_rooms` fallback when the room has no canonical name yet. */
export const DM_ROOM_UNNAMED = "Unnamed";

type DmTitled = { name: string; dmPeerUserId?: string | null };

/** The Matrix direct-chat marker, including local drafts before a room exists. */
export function isDmChatUi(room: Room): boolean {
  if (isPendingDmRoomId(room.id)) return true;
  return room.isDirect === true;
}

/** Whether the header has a single peer to show instead of room metadata. */
export function isOneToOneChatUi(room: Room): boolean {
  return isPendingDmRoomId(room.id) || (room.isDirect === true && !!room.dmPeerUserId);
}

/** Recheck the room list after the homeserver lookup. A single direct target
 * can survive a group invite, so it cannot stand in for a one-to-one peer. */
export function canOpenDirectRoom(room: Room | null, peerUserId: string): room is Room {
  return !!room && room.membership === "joined" && room.isDirect === true &&
    !room.isSpace && room.roomType !== VOICE_ROOM_TYPE && !room.upgradePending &&
    !room.replacementRoomId && room.dmPeerUserId === peerUserId &&
    (room.directTargetUserId == null || room.directTargetUserId === peerUserId);
}

/** Title for DM header and lists — never show a bare "Unnamed" when we know the peer. */
export function effectiveDmTitle(room: DmTitled): string {
  const raw = room.name?.trim() ?? "";
  if (raw && raw !== DM_ROOM_UNNAMED) return room.name;
  if (room.dmPeerUserId) return room.dmPeerUserId;
  return room.name || "";
}

export function dmInitialsFromLabel(label: string): string {
  const t = label.trim();
  if (!t) return "?";
  const parts = t.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0] ?? ""}${parts[1][0] ?? ""}`.slice(0, 2).toUpperCase();
  }
  return t.slice(0, 2).toUpperCase();
}
