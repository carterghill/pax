import { invoke, isTauri } from "@tauri-apps/api/core";
import { v5 as uuid } from "uuid";

export type PreviewChoices = Readonly<Record<string, boolean>>;

// Keep URLs, user IDs and message contents out of both stores.
export function previewChoiceKey(userId: string, roomId: string | undefined, item: string): string {
  return "pax_preview_v1:" + uuid(JSON.stringify([userId, roomId, item]), uuid.URL);
}

// Send rapid toggles in click order, including across a provider remount.
const pendingWrites = new Map<string, Promise<void>>();

export async function loadPreviewChoices(userId: string): Promise<PreviewChoices> {
  if (!isTauri()) return {};
  await Promise.all(pendingWrites.values());
  return invoke("get_media_preview_choices", { expectedUserId: userId });
}

export function readPreviewChoice(key: string, choices: PreviewChoices): boolean | undefined {
  try {
    // Older versions saved choices here. It also holds clicks that haven't
    // reached the app data file yet, including an exit during a write.
    const value = localStorage.getItem(key);
    if (value === null) return choices[key];
    return value === "show";
  } catch {
    return choices[key] ?? false;
  }
}

export function savePreviewChoice(userId: string, key: string, visible: boolean) {
  const value = visible ? "show" : "hide";
  try {
    localStorage.setItem(key, value);
  } catch {
    // A full or unavailable webview store must not prevent the native write.
  }
  if (!isTauri()) return;
  const previous = pendingWrites.get(key) ?? Promise.resolve();
  const write = previous.then(async () => {
    try {
      await invoke("set_media_preview_choice", { expectedUserId: userId, key, visible });
    } catch {
      console.warn("Could not save the media preview choice in Pax app data.");
      return;
    }
    // Discard any stale legacy value, but never a newer click still in flight.
    if (pendingWrites.get(key) !== write) return;
    try {
      localStorage.removeItem(key);
    } catch {
      // The app data file already contains the choice.
    }
  }).finally(() => {
    if (pendingWrites.get(key) === write) pendingWrites.delete(key);
  });
  pendingWrites.set(key, write);
}

/** A replacement attachment on an edited event needs its own decision. */
export function attachmentPreviewItem(eventId: string, request: unknown): string {
  const source = (request as { source?: { url?: string; file?: { url?: string } } })?.source;
  return JSON.stringify([eventId, "media", source?.file?.url ?? source?.url]);
}
