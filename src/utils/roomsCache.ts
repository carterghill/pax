import type { Room } from "../types/matrix";
import { GROUP_DM_TYPE } from "./matrix.ts";

const STORAGE_KEY = "pax_rooms_list_v2";
const LEGACY_STORAGE_KEY_V1 = "pax_rooms_list_v1";

type PersistedPayload = {
  userId: string;
  rooms: Room[];
};

// This flag belongs to the space whose children Rust read. It is valid only
// for that refresh and is discarded before the room rows are cached.
export type FetchedRoom = Room & { spaceChildrenIncomplete?: boolean };

function isPlaceholderName(name: string): boolean {
  return !name.trim() || name === "Unnamed";
}

export function withStableRoomName(previous: Room | undefined, room: Room): Room {
  if (previous && !room.hasExplicitName && isPlaceholderName(room.name) && !isPlaceholderName(previous.name)) {
    return { ...room, name: previous.name };
  }
  return room;
}

/** Only an incomplete read of a still-joined parent can carry an old child link forward. */
export function mergeRoomSnapshot(previous: Room[], incoming: FetchedRoom[], optimistic: Room[]): Room[] {
  const previousById = new Map(previous.map((room) => [room.id, room]));
  const optimisticById = new Map(optimistic.map((room) => [room.id, room]));
  const incomplete = new Set(incoming
    .filter((room) => room.isSpace && room.membership === "joined" && room.spaceChildrenIncomplete)
    .map((space) => space.id));

  return incoming.map(({ spaceChildrenIncomplete: _incomplete, ...row }) => {
    const cached = previousById.get(row.id);
    const pending = optimisticById.get(row.id);
    const room = withStableRoomName(cached, withStableRoomName(pending, row));
    // create_room returns before the SDK has synced the immutable m.room.create type.
    const known = pending ?? cached;
    if (known?.roomType === GROUP_DM_TYPE && !room.roomType) {
      room.roomType = known.roomType;
      room.isDirect = true;
      room.dmPeerUserId = null;
      room.groupAvatarUserIds = known.groupAvatarUserIds;
    }
    if (room.membership === "invited" && cached?.membership === "invited" && cached.inviteSeen) {
      room.inviteSeen = true;
    }
    if (incomplete.size) {
      const parents = new Set(room.parentSpaceIds);
      for (const source of [pending, cached]) {
        for (const parent of source?.parentSpaceIds ?? []) {
          if (incomplete.has(parent) && !parents.has(parent)) {
            parents.add(parent);
            const order = source?.spaceChildOrders?.[parent];
            if (order) room.spaceChildOrders = { ...room.spaceChildOrders, [parent]: order };
          }
        }
      }
      if (parents.size !== room.parentSpaceIds.length) room.parentSpaceIds = [...parents].sort();
    }
    return room;
  });
}

function isRoom(x: unknown): x is Room {
  if (!x || typeof x !== "object") return false;
  const r = x as Record<string, unknown>;
  return (
    typeof r.id === "string" &&
    typeof r.name === "string" &&
    typeof r.isSpace === "boolean" &&
    Array.isArray(r.parentSpaceIds) &&
    typeof r.membership === "string"
  );
}

/** Only warm local files for the two visible sidebars. The account's avatar
 * store supplies paths on restart, and fresh room rows can fill in misses. */
export function sidebarAvatarPaths(
  rooms: Room[],
  lookup: (id: string) => string | null | undefined,
  viewportHeight: number,
) {
  const paths = new Set<string>();
  let spaces = Math.ceil(viewportHeight / 48) + 1;
  let peers = Math.ceil(viewportHeight / 32) + 2;
  for (const room of rooms) {
    if (!spaces && !peers) break;
    if (room.membership !== "joined") continue;
    const space = room.isSpace && !room.parentSpaceIds.length;
    const id = space ? room.id : room.isDirect ? room.dmPeerUserId : null;
    if (!id || !(space ? spaces : peers)) continue;
    const cached = lookup(id);
    const path = cached === undefined ? room.avatarUrl : cached;
    if (!path || paths.has(path) || !/^(?:[a-z]:[\\/]|\/(?!\/))/i.test(path)) continue;
    paths.add(path);
    if (space) spaces--;
    else peers--;
  }
  return [...paths];
}

/** AvatarStore persists paths separately by account. DM presence belongs
 * to the current session. */
function stripForPersistence(rooms: Room[]): Room[] {
  return rooms.map((r) => ({ ...r, avatarUrl: null, dmPeerPresence: undefined, dmPeerStatusMsg: undefined }));
}

/** Last successful `get_rooms` for this Matrix user — instant sidebar after restart. */
export function loadPersistedRooms(userId: string): Room[] | null {
  // Discard v1 entries — they persisted now-deleted temp-file paths.
  try {
    localStorage.removeItem(LEGACY_STORAGE_KEY_V1);
  } catch {
    /* ignore */
  }
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as PersistedPayload;
    if (!parsed || parsed.userId !== userId || !Array.isArray(parsed.rooms)) {
      return null;
    }
    if (!parsed.rooms.every(isRoom)) return null;
    // Older v2 snapshots could keep the ID of a space the user had left.
    // Repair those links even if the first refresh after reopening is offline.
    const joinedSpaces = new Set(parsed.rooms
      .filter((room) => room.isSpace && room.membership === "joined")
      .map((room) => room.id));
    return stripForPersistence(parsed.rooms).map((room) => {
      // Wait for current Matrix state before a cached private join rule or
      // unencrypted flag can authorize automatic previews on startup.
      room.joinRule = undefined;
      if (room.isEncrypted !== true) room.isEncrypted = undefined;
      const parents = room.parentSpaceIds.filter((id) => joinedSpaces.has(id));
      if (parents.length === room.parentSpaceIds.length) return room;
      const orders = { ...room.spaceChildOrders };
      for (const id of room.parentSpaceIds) {
        if (!joinedSpaces.has(id)) delete orders[id];
      }
      return { ...room, parentSpaceIds: parents, spaceChildOrders: orders };
    });
  } catch {
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      /* ignore */
    }
    return null;
  }
}

export function savePersistedRooms(userId: string, rooms: Room[]) {
  try {
    const payload: PersistedPayload = {
      userId,
      rooms: stripForPersistence(rooms),
    };
    localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch (e) {
    console.warn("Failed to persist rooms list:", e);
  }
}

export function clearPersistedRoomsList() {
  try {
    localStorage.removeItem(STORAGE_KEY);
    localStorage.removeItem(LEGACY_STORAGE_KEY_V1);
  } catch {
    /* ignore */
  }
}
