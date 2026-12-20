import { effectiveDmTitle, isDmChatUi } from "./dmDisplay.ts";
import type { Room } from "../types/matrix";
import { compareByDisplayThenKey } from "./matrix.ts";

/** A full room snapshot may arrive after a newer sync delta. */
export function withLiveActivity(room: Room, activity: ReadonlyMap<string, number>): Room {
  const ts = activity.get(room.id);
  if (room.membership === "joined" && ts !== undefined && ts > (room.latestEventTs ?? 0)) {
    return { ...room, latestEventTs: ts };
  }
  return room;
}

export function compareHomeRoomOrder(a: Room, b: Room): number {
  const favourite = Number(b.isFavorite === true) - Number(a.isFavorite === true);
  const recency = (b.latestEventTs ?? 0) - (a.latestEventTs ?? 0);
  return favourite || recency || compareByDisplayThenKey(a.name, a.id, b.name, b.id);
}

/** Keep Home's activity order and show each favorite only once. */
export function homeSections(rooms: Room[], query: string) {
  const favorites: Room[] = [];
  const messages: Room[] = [];
  const standalone: Room[] = [];
  const term = query.trim().toLowerCase();
  for (const room of rooms) {
    if (term && ![effectiveDmTitle(room), room.dmPeerUserId, room.id]
      .some(value => value?.toLowerCase().includes(term))) continue;
    if (room.isFavorite) favorites.push(room);
    else if (isDmChatUi(room)) messages.push(room);
    else standalone.push(room);
  }
  return { favorites, messages, standalone };
}
