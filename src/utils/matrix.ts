/** Matrix room type for voice channels (MSC3417).
 *  Also defined in the Rust backend at `src-tauri/src/commands/voice_matrix.rs` — keep both in sync. */
 export const VOICE_ROOM_TYPE = "org.matrix.msc3417.call";

/** Immutable group identity shared with commands/direct_messages.rs. */
export const GROUP_DM_TYPE = "chat.pax.group_dm";

/** Matrix space rooms (`creation_content.type` / room type `m.space`). */
export const SPACE_ROOM_TYPE = "m.space";

/** Trim surrounding whitespace without altering case (Matrix IDs are case-sensitive). */
export const normalizeUserId = (id: string): string => id.trim();

const SIGNUP_LOCALPART_ALLOWED = /[^0-9a-z._=\-\/+]/g;

/**
 * Registration username as stored: first whitespace-delimited word only, lowercased,
 * characters limited to Matrix unquoted localpart set (digits, a-z, . _ = - / +).
 */
export function sanitizeSignupUsernameInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const first = trimmed.split(/\s+/)[0] ?? "";
  return first.toLowerCase().replace(SIGNUP_LOCALPART_ALLOWED, "");
}

/** Hostname from a homeserver base URL (for @user:server previews). */
export function homeserverUrlToHostname(url: string): string | null {
  const t = url.trim();
  if (!t) return null;
  try {
    const parsed = new URL(t.includes("://") ? t : `https://${t}`);
    return parsed.hostname || null;
  } catch {
    return null;
  }
}

const MAX_MATRIX_ID_BYTES = 255;
// Historical Matrix localparts may contain any printable non-whitespace ASCII except ':'.
const LOCALPART_RE = /^[\x21-\x39\x3B-\x7E]+$/;
const DNS_HOST_RE = /^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*$/;
const IPV6_CHARS_RE = /^[0-9A-Fa-f:.]+$/;

function isValidPort(port: string): boolean {
  if (!/^\d{1,5}$/.test(port)) return false;
  const n = Number(port);
  return Number.isInteger(n) && n >= 1 && n <= 65535;
}

function isValidIpv4(host: string): boolean {
  const octets = host.split(".");
  if (octets.length !== 4) return false;
  return octets.every((part) => {
    if (!/^\d{1,3}$/.test(part)) return false;
    if (part.length > 1 && part.startsWith("0")) return false;
    const n = Number(part);
    return n >= 0 && n <= 255;
  });
}

function isValidIpv6Literal(bracketed: string): boolean {
  if (!bracketed.startsWith("[") || !bracketed.endsWith("]")) return false;
  const inner = bracketed.slice(1, -1);
  if (!inner || !inner.includes(":") || !IPV6_CHARS_RE.test(inner)) return false;
  try {
    // Use the standard URL parser to validate IPv6 structure (compression, hextets, IPv4 tail).
    return new URL(`http://${bracketed}/`).hostname.startsWith("[");
  } catch {
    return false;
  }
}

/** Validate a Matrix server name: hostname, IPv4, or bracketed IPv6, with optional :port. */
export function isValidMatrixServerName(server: string): boolean {
  if (!server) return false;
  let host = server;
  let port: string | null = null;

  if (server.startsWith("[")) {
    const closeIdx = server.indexOf("]");
    if (closeIdx === -1) return false;
    host = server.slice(0, closeIdx + 1);
    const rest = server.slice(closeIdx + 1);
    if (rest.length > 0) {
      if (!rest.startsWith(":")) return false;
      port = rest.slice(1);
    }
    if (!isValidIpv6Literal(host)) return false;
  } else {
    const colonIdx = server.indexOf(":");
    if (colonIdx !== -1) {
      host = server.slice(0, colonIdx);
      port = server.slice(colonIdx + 1);
      if (port.includes(":")) return false;
    }
    if (!host) return false;
    if (!isValidIpv4(host) && !DNS_HOST_RE.test(host)) return false;
  }

  return port === null || isValidPort(port);
}

/** Validate a Matrix user ID (`@localpart:server_name`) without altering its case. */
export function isValidMatrixUserId(id: string): boolean {
  if (!id.startsWith("@")) return false;
  if (new TextEncoder().encode(id).length > MAX_MATRIX_ID_BYTES) return false;
  const colonIdx = id.indexOf(":", 1);
  if (colonIdx <= 1) return false;
  const localpart = id.slice(1, colonIdx);
  const server = id.slice(colonIdx + 1);
  return LOCALPART_RE.test(localpart) && isValidMatrixServerName(server);
}

function decodeUriSegment(segment: string): string | null {
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
}

/**
 * Parse pasted or typed invite input into a canonical Matrix user ID, or null if invalid.
 * Preserves exact case for server names and localparts.
 * Accepts `@localpart:server`, `localpart:server`, `matrix.to` links (including percent-encoded),
 * and `matrix:u/...` URIs, with optional ports and bracketed IPv6 server names.
 */
export function parseInviteUserInput(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  let candidate = trimmed;

  // matrix.to user link: https://matrix.to/#/@user:server or https://matrix.to/#/%40user%3Aserver
  const matrixToIdx = trimmed.indexOf("#/");
  if (matrixToIdx !== -1 && (trimmed.startsWith("#/") || /^https?:\/\/matrix\.to\//i.test(trimmed))) {
    const fragment = trimmed.slice(matrixToIdx + 2).split("?")[0] ?? "";
    // Reject extra path segments (e.g. room/event links).
    if (!fragment || fragment.includes("/")) return null;
    const decoded = decodeUriSegment(fragment);
    if (!decoded) return null;
    candidate = decoded;
  } else if (/^matrix:u\//i.test(trimmed)) {
    // Matrix URI scheme: matrix:u/localpart:server
    const path = trimmed.slice("matrix:u/".length).split(/[?#]/)[0] ?? "";
    if (!path || path.includes("/")) return null;
    const decoded = decodeUriSegment(path);
    if (!decoded) return null;
    candidate = decoded.startsWith("@") ? decoded : `@${decoded}`;
  } else if (!candidate.startsWith("@")) {
    // Reject arbitrary URLs (e.g. https://example.org) before treating as bare localpart:server.
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(candidate)) return null;
    const colonIdx = candidate.indexOf(":");
    if (colonIdx > 0 && !/\s/.test(candidate)) {
      candidate = `@${candidate}`;
    }
  }

  candidate = candidate.trim();
  return isValidMatrixUserId(candidate) ? candidate : null;
}

 /** Case-insensitive display order; tie-break on stable id for deterministic lists. */
 export function compareByDisplayThenKey(
   aDisplay: string,
   aKey: string,
   bDisplay: string,
   bKey: string
 ): number {
   const c = aDisplay.toLowerCase().localeCompare(bDisplay.toLowerCase());
   if (c !== 0) return c;
   return aKey.localeCompare(bKey);
 }
 
 export const localpartFromUserId = (id: string): string => {
   const trimmed = id.trim();
   if (!trimmed.startsWith("@")) return trimmed;
   const withoutAt = trimmed.slice(1);
   const idx = withoutAt.indexOf(":");
   return idx === -1 ? withoutAt : withoutAt.slice(0, idx);
 };
 
 /**
  * Extract the Matrix MXID from a LiveKit / SFU identity while preserving exact case,
  * server ports, and bracketed IPv6 server names.
  *
  * LiveKit identities may look like:
  * - `@localpart:server:deviceId`
  * - `@localpart:server:8448:deviceId`
  * - `@localpart:[2001:db8::1]:deviceId`
  * - `@localpart:[2001:db8::1]:8448:deviceId`
  * - `@localpart:server|deviceId` (older format)
  * - `@localpart:server` or bare `localpart:server`
  */
 export const extractMatrixUserId = (identity: string): string => {
   // Strip |device suffix (older format)
   const trimmed = identity.trim().split("|")[0].trim();
   if (!trimmed) return "";

   const withoutAt = trimmed.startsWith("@") ? trimmed.slice(1) : trimmed;
   const colonIdx = withoutAt.indexOf(":");
   if (colonIdx <= 0) {
     return trimmed;
   }

   const localpart = withoutAt.slice(0, colonIdx);
   const rest = withoutAt.slice(colonIdx + 1);
   if (!rest) {
     return trimmed;
   }

   // Bracketed IPv6 server name: `[addr]` optionally followed by `:port` and/or `:deviceId`.
   if (rest.startsWith("[")) {
     const closeIdx = rest.indexOf("]");
     if (closeIdx !== -1) {
       const ipv6Host = rest.slice(0, closeIdx + 1);
       const afterHost = rest.slice(closeIdx + 1);
       if (afterHost.startsWith(":")) {
         const nextColon = afterHost.indexOf(":", 1);
         const seg = nextColon === -1 ? afterHost.slice(1) : afterHost.slice(1, nextColon);
         if (isValidPort(seg)) {
           return `@${localpart}:${ipv6Host}:${seg}`;
         }
       }
       return `@${localpart}:${ipv6Host}`;
     }
   }

   // Hostname / IPv4 server name: `host` optionally followed by `:port` and/or `:deviceId`.
   const parts = rest.split(":");
   const host = parts[0];
   if (parts.length >= 2 && isValidPort(parts[1])) {
     return `@${localpart}:${host}:${parts[1]}`;
   }
   return `@${localpart}:${host}`;
 };
 
 export function isVoiceParticipantOnDevice(identity: string, userId: string, deviceId?: string): boolean {
   return identity === userId ||
     (!!deviceId && (identity === `${userId}:${deviceId}` || identity === `${userId}|${deviceId}`));
 }

/** Synthetic room id for a DM draft before the Matrix room exists (must not collide with real ids). */
export const PENDING_DM_ROOM_PREFIX = "__pax_dm_draft:";

export function pendingDmRoomId(peerUserId: string): string {
  return `${PENDING_DM_ROOM_PREFIX}${peerUserId}`;
}

export function isPendingDmRoomId(roomId: string): boolean {
  return roomId.startsWith(PENDING_DM_ROOM_PREFIX);
}

export function parsePendingDmPeerUserId(roomId: string): string | null {
  if (!isPendingDmRoomId(roomId)) return null;
  return roomId.slice(PENDING_DM_ROOM_PREFIX.length);
}
