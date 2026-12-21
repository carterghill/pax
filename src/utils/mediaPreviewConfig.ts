/**
 * Matrix v1.20 `m.media_preview_config` (MSC4278) resolution rules and external
 * preview fetch gating.
 *
 * Pure module with no DOM or Tauri dependencies so it can be tested directly.
 */

export type MediaPreviewPolicy = "on" | "off" | "private";
export type InviteAvatarPolicy = "on" | "off";

export interface MediaPreviewConfigSnapshot {
  global: Record<string, unknown> | null;
  rooms: Record<string, Record<string, unknown>>;
}

export const EMPTY_MEDIA_PREVIEW_CONFIG: MediaPreviewConfigSnapshot = {
  global: null,
  rooms: {},
};

// Until the store confirms which fields are absent, don't apply Matrix's "on" defaults.
export const PENDING_MEDIA_PREVIEW_CONFIG: MediaPreviewConfigSnapshot = {
  global: { media_previews: "off", invite_avatars: "off" },
  rooms: {},
};

const PRIVATE_JOIN_RULES = new Set([
  "invite",
  "knock",
  "restricted",
  "knock_restricted",
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasField(obj: unknown, key: string): obj is Record<string, unknown> {
  return isRecord(obj) && Object.prototype.hasOwnProperty.call(obj, key) && obj[key] !== undefined;
}

/**
 * Resolve the effective `media_previews` policy for a room.
 * - Room account data overrides global account data per field.
 * - Absence in both defaults to `"on"`.
 * - Unknown / non-string values resolve to `"off"`.
 */
export function resolveMediaPreviewPolicy(
  snapshot: MediaPreviewConfigSnapshot,
  roomId?: string | null,
): MediaPreviewPolicy {
  const roomConfig = roomId ? snapshot.rooms[roomId] : undefined;
  let raw: unknown;
  if (hasField(roomConfig, "media_previews")) {
    raw = roomConfig.media_previews;
  } else if (hasField(snapshot.global, "media_previews")) {
    raw = snapshot.global.media_previews;
  } else {
    return "on";
  }

  if (raw === "on" || raw === "off" || raw === "private") {
    return raw;
  }
  return "off";
}

/**
 * Determine whether Matrix media previews should render automatically in a room.
 * With `"private"`, only `invite`, `knock`, `restricted`, and `knock_restricted`
 * join rules qualify; unknown/missing join rules are treated as public.
 */
export function shouldShowMediaPreviews(
  snapshot: MediaPreviewConfigSnapshot,
  roomId?: string | null,
  joinRule?: string | null,
): boolean {
  const policy = resolveMediaPreviewPolicy(snapshot, roomId);
  if (policy === "on") return true;
  if (policy === "off") return false;
  return joinRule != null && PRIVATE_JOIN_RULES.has(joinRule);
}

/**
 * Resolve the effective `invite_avatars` policy independently of `media_previews`.
 * - Room account data overrides global account data per field (when available).
 * - Absence defaults to `"on"`.
 * - Unknown / non-string values resolve to `"off"`.
 */
export function resolveInviteAvatarPolicy(
  snapshot: MediaPreviewConfigSnapshot,
  roomId?: string | null,
): InviteAvatarPolicy {
  const roomConfig = roomId ? snapshot.rooms[roomId] : undefined;
  let raw: unknown;
  if (hasField(roomConfig, "invite_avatars")) {
    raw = roomConfig.invite_avatars;
  } else if (hasField(snapshot.global, "invite_avatars")) {
    raw = snapshot.global.invite_avatars;
  } else {
    return "on";
  }

  return raw === "on" ? "on" : "off";
}

export function shouldShowInviteAvatars(
  snapshot: MediaPreviewConfigSnapshot,
  roomId?: string | null,
): boolean {
  return resolveInviteAvatarPolicy(snapshot, roomId) === "on";
}

/**
 * Decide whether an individual Matrix media preview should be shown, taking into
 * account any per-item reveal/hide override remembered during the session.
 */
export function isMediaItemVisible(options: {
  snapshot: MediaPreviewConfigSnapshot;
  roomId?: string | null;
  joinRule?: string | null;
  override?: boolean;
}): boolean {
  if (typeof options.override === "boolean") return options.override;
  return shouldShowMediaPreviews(options.snapshot, options.roomId, options.joinRule);
}

/**
 * Decide whether an external third-party URL preview (direct web image or remote
 * metadata embed) may automatically fetch over the network.
 *
 * External fetches are gated behind explicit user action in encrypted rooms and
 * whenever `media_previews` resolves to hidden, ensuring zero outbound requests
 * while content is hidden.
 */
export function shouldAutoFetchExternalPreview(options: {
  snapshot: MediaPreviewConfigSnapshot;
  roomId?: string | null;
  joinRule?: string | null;
  isEncryptedRoom?: boolean;
  override?: boolean;
}): boolean {
  if (typeof options.override === "boolean") return options.override;
  if (options.isEncryptedRoom) return false;
  return shouldShowMediaPreviews(options.snapshot, options.roomId, options.joinRule);
}
