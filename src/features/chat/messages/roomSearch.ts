import type { Message } from "../../../types/matrix";

export interface SearchFilters {
  sender: string;
  mentionsMe: boolean;
  after: string;
  before: string;
  has: "" | "file" | "image" | "link";
}

export const emptySearchFilters: SearchFilters = {
  sender: "", mentionsMe: false, after: "", before: "", has: "",
};

function hasLink(message: Message) {
  return /\b(?:https?:\/\/|www\.)[^\s<>]+/i.test(message.body)
    || /<a\b[^>]*\shref\s*=\s*["'](?:https?:\/\/|matrix:|mailto:)/i.test(message.formattedBody ?? "");
}

export function searchText(message: Message) {
  const name = message.fileDisplayName?.trim();
  return name && !message.body.includes(name) ? [message.body, name].filter(Boolean).join(" · ") : message.body;
}

export function matchesRoomSearch(message: Message, filters: SearchFilters, userId: string, localTerm: string) {
  if (!message.eventId.startsWith("$") || message.decryptionFailed || message.membershipNotice || message.directCallNotice) return false;
  if (filters.sender && message.sender !== filters.sender) return false;
  if (filters.mentionsMe && !message.mentionedUserIds?.includes(userId)) return false;
  // Date inputs represent calendar days in the user's time zone.
  if (filters.after && message.timestamp < new Date(filters.after + "T00:00:00").getTime()) return false;
  if (filters.before && message.timestamp >= new Date(filters.before + "T00:00:00").getTime()) return false;
  if (filters.has === "file" && !message.fileMediaRequest) return false;
  if (filters.has === "image" && !message.imageMediaRequest) return false;
  if (filters.has === "link" && !hasLink(message)) return false;
  return !localTerm || searchText(message).toLowerCase().includes(localTerm.toLowerCase());
}

export function resultSnippet(message: Message, term: string) {
  const text = searchText(message).replace(/\s+/g, " ").trim();
  if (!text) return message.imageMediaRequest ? "Image" : message.fileMediaRequest ? "File" : "Message";
  const match = term ? text.toLowerCase().indexOf(term.toLowerCase()) : 0;
  const start = Math.max(0, match - 45);
  return (start ? "…" : "") + text.slice(start, start + 170) + (text.length > start + 170 ? "…" : "");
}
