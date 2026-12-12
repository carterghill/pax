import type { RoomMember } from "../types/matrix";

/** Keep identity comparisons exact. Only the user-controlled display text is cleaned. */
export function memberLabel(userId: string, displayName?: string | null, ambiguous = false): string {
  const name = displayName?.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "").trim();
  if (!name || name === userId || !name.replace(/[\s\u200b-\u200d\u2060\ufeff]/g, "")) return userId;
  return ambiguous ? name + " (" + userId + ")" : name;
}

/** A space or colon must never silently pick the first of several possible recipients. */
export function uniqueMentionMatch(members: RoomMember[], self: string, query: string): RoomMember | null {
  const q = query.toLowerCase();
  let match: RoomMember | null = null;
  for (const member of members) {
    const localpart = member.userId.slice(1, member.userId.indexOf(":"));
    const byName = member.displayName?.trim().toLowerCase() === q;
    if (!byName && localpart.toLowerCase() !== q) continue;
    if (match || member.userId === self || (byName && member.nameAmbiguous)) return null;
    match = member;
  }
  return match;
}
