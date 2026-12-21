import { v5 as uuid } from "uuid";

// Keep URLs, user IDs and message contents out of the local storage keys.
// Synchronous lookup avoids briefly mounting a hidden image before hydration.
export function previewChoiceKey(userId: string, roomId: string | undefined, item: string): string {
  return "pax_preview_v1:" + uuid(JSON.stringify([userId, roomId, item]), uuid.URL);
}

export function readPreviewChoice(key: string): boolean | undefined {
  try {
    const value = localStorage.getItem(key);
    if (value === null) return undefined;
    return value === "show";
  } catch {
    // An unavailable preference store cannot confirm that an item isn't hidden.
    return false;
  }
}

export function savePreviewChoice(key: string, visible: boolean) {
  try {
    localStorage.setItem(key, visible ? "show" : "hide");
  } catch {
    // The in-memory choice still applies for this session.
  }
}

/** A replacement attachment on an edited event needs its own decision. */
export function attachmentPreviewItem(eventId: string, request: unknown): string {
  const source = (request as { source?: { url?: string; file?: { url?: string } } })?.source;
  return JSON.stringify([eventId, "media", source?.file?.url ?? source?.url]);
}
