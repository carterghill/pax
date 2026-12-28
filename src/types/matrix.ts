/**
 * Per-parent-space `m.space.child` ordering metadata.  Carried in
 * {@link Room.spaceChildOrders} keyed by parent space id so the sidebar can
 * sort children of a given space using the MSC1772/MSC2946 algorithm:
 * `order` lex → `originServerTs` → room id.
 */
export interface SpaceChildOrder {
  /** Optional `order` string from the `m.space.child` event's content. */
  order: string | null;
  /** Event `origin_server_ts` — used as the first tiebreaker. */
  originServerTs: number;
}

export interface RssProvider {
  botUserId: string;
}

export interface Room {
  id: string;
  name: string;
  hasExplicitName?: boolean;
  avatarUrl: string | null;
  isSpace: boolean;
  /** Room encryption from Matrix sync. Older cached rooms may omit this field. */
  isEncrypted?: boolean;
  /** Matrix `m.room.join_rules` value ("public", "invite", "knock", "restricted", "knock_restricted", "private"), if known. */
  joinRule?: string | null;
  parentSpaceIds: string[];
  /**
   * For every parent space that lists this room/sub-space as a child, the
   * `m.space.child` ordering metadata from that parent's state.  Keyed by
   * parent space id (a subset of {@link parentSpaceIds}).  Absent when the
   * room has no parent space (e.g. Home-bucket rooms).
   */
  spaceChildOrders?: Record<string, SpaceChildOrder>;
  roomType: string | null;
  /** Normal Matrix chat with Pax RSS feed metadata. */
  isRss?: boolean;
  rssProvider?: RssProvider;
  /** `m.room.topic` when the homeserver includes it (e.g. after sync). */
  topic?: string | null;
  /** "joined" or "invited" */
  membership: string;
  /** Local acknowledgement of the current invitation, stored with the room list. */
  inviteSeen?: boolean;
  replacementRoomId?: string;
  /** Joined predecessor room IDs, from newest to oldest. */
  historyRoomIds?: string[];
  upgradePending?: boolean;
  /** The Matrix direct-chat marker, including chats with more than two participants. */
  isDirect?: boolean;
  /** The account's single mapped peer, even if other people share the chat. */
  directTargetUserId?: string;
  groupAvatarUserIds?: string[];
  /** In a one-to-one chat, `name` and `avatarUrl` describe this peer. */
  dmPeerUserId?: string | null;
  dmPeerPresence?: string | null;
  dmPeerStatusMsg?: string | null;
  /** The per-user spec `m.favourite` tag; favourites sort first in the Home list. */
  isFavorite?: boolean;
  /** `origin_server_ts` (ms) of the latest locally-known event; Home-list recency key. */
  latestEventTs?: number | null;
}

/** One Matrix annotation. Distinct events from one sender can back the same chip. */
export interface MessageReactionPayload {
  roomId: string;
  reactionEventId: string;
  targetEventId: string;
  key: string;
  sender: string;
  isOwn: boolean;
}

export interface MessageReaction {
  key: string;
  count: number;
  /** Whether the logged-in user has this annotation key on the event. */
  reactedByMe: boolean;
  /** Sorted, unique Matrix user IDs who reacted with this key. */
  reactedBy: string[];
}

/** `m.in_reply_to` — parent is resolved in the timeline by `eventId` when loaded. */
export interface MessageReplyTo {
  eventId: string;
}

export interface MembershipNotice {
  action:
    | "joined"
    | "left"
    | "invited"
    | "inviteDeclined"
    | "inviteRevoked"
    | "kicked"
    | "banned"
    | "unbanned"
    | "knocked"
    | "knockAccepted"
    | "knockRetracted"
    | "knockDenied";
  targetUserId: string;
  targetName: string | null;
  reason: string | null;
}

export interface DirectCallNotice {
  callId: string;
  kind: "ring" | "answer" | "connect" | "end";
  invitee?: string;
  expiresAt?: number;
  endReason?: "declined" | "missed" | "failed" | "dropped" | "legacyHangup";
  durationMs?: number;
  partyId?: string;
  selectedPartyId?: string;
}

export interface Message {
  /** Set for a message displayed from a predecessor room. */
  historyRoomId?: string;
  /** An encrypted event whose contents are unavailable on this device. */
  decryptionFailed?: boolean;
  /** A server notice has passed the private tag check. A room candidate still needs a role check. */
  notice?: "server" | "announcementCandidate";
  membershipNotice?: MembershipNotice;
  directCallNotice?: DirectCallNotice;
  eventId: string;
  sender: string;
  senderName: string | null;
  body: string;
  timestamp: number;
  avatarUrl: string | null;
  /** When set, this message is a reply to another timeline event. */
  replyTo?: MessageReplyTo;
  threadRootId?: string;
  threadSummary?: {
    count: number;
    latestEventId: string | null;
    latestSender?: string | null;
    latestTimestamp: number | null;
    ignoreListRevision?: number;
  };
  /** Aggregated m.reaction keys for this event, projected by the session cache. */
  reactions?: MessageReaction[];
  /** Matrix custom HTML for the effective message content. */
  formattedBody?: string;
  /** MXIDs from `m.mentions.user_ids` on the effective message content. */
  mentionedUserIds?: string[];
  /** Whether the effective message content includes `m.mentions.room`. */
  mentionsRoom?: boolean;
  /** True when the latest content comes from an m.replace edit */
  edited?: boolean;
  /** The replacement has its own identity. The timeline row keeps the original event ID and time. */
  edit?: { eventId: string; timestamp: number; original: MessageDisplay };
  /** For m.sticker, body is an accessible description, not a caption. */
  sticker?: boolean;
  /** Matrix `m.image` or `m.sticker` payload: serialized `MediaRequestParameters` for authenticated download. */
  imageMediaRequest?: unknown;
  /** From Matrix `m.image` `info` when present (inline layout / loading placeholder). */
  imageWidth?: number;
  imageHeight?: number;
  /** Blurhash placeholder string from `m.image` `info` (MSC2448). */
  imageBlurhash?: string;
  /** Matrix `m.video` payload: serialized `MediaRequestParameters` for authenticated download. */
  videoMediaRequest?: unknown;
  videoThumbnailRequest?: unknown;
  videoWidth?: number;
  videoHeight?: number;
  /** Matrix `m.file`: serialized `MediaRequestParameters` for authenticated download. */
  fileMediaRequest?: unknown;
  fileMime?: string | null;
  /** Filename shown on the attachment chip. */
  fileDisplayName?: string | null;
  /**
   * Matrix `msgtype` when {@link body} is `[Unsupported message]` (e.g. `m.location`, bridge types).
   */
  unsupportedMatrixMsgtype?: string | null;
  /**
   * Client-only: in-flight file send (local echo). Cleared when the timeline event is synced.
   */
  localFileUpload?: {
    phase: "encoding" | "uploading" | "sending" | "syncing" | "failed";
    /** Combined progress 0–1 for encoding + upload + send. */
    progress: number;
    errorMessage?: string;
  };
  /** `blob:` URL for image preview before `imageMediaRequest` exists. */
  localImagePreviewObjectUrl?: string | null;
  /** Client-only: correlates Matrix upload progress events with this row. */
  localPipelineUploadId?: string;
}

export interface MessageDisplay {
  body: string;
  formattedBody?: string | null;
  mentionedUserIds?: string[] | null;
  mentionsRoom?: boolean;
  imageMediaRequest?: unknown;
  imageWidth?: number | null;
  imageHeight?: number | null;
  imageBlurhash?: string | null;
  videoMediaRequest?: unknown;
  videoThumbnailRequest?: unknown;
  videoWidth?: number | null;
  videoHeight?: number | null;
  fileMediaRequest?: unknown;
  fileMime?: string | null;
  fileDisplayName?: string | null;
  unsupportedMatrixMsgtype?: string | null;
}

export interface MessageEditPayload extends MessageDisplay {
  roomId: string;
  targetEventId: string;
  sender: string;
  editEventId: string;
  editTimestamp: number;
}

export interface MessageBatch {
  reactionEvents?: MessageReactionPayload[];
  edits?: MessageEditPayload[];
  redactedEventIds?: string[];
  messages: Message[];
  prevBatch: string | null;
  latestEventId?: string | null;
}

export interface RoomRedactionPolicy {
  canRedactOwn: boolean;
  canRedactOther: boolean;
}

export interface RoomSendPermission {
  canSend: boolean;
}

export interface RoomPinPermission {
  canPin: boolean;
}

export interface PinnedMessagePreview {
  eventId: string;
  senderUserId: string | null;
  sender: string;
  preview: string;
}

export interface RoomMember {
  userId: string;
  displayName: string | null;
  nameAmbiguous: boolean;
  invited: boolean;
  avatarUrl: string | null;
  presence: string; // "online" | "offline" | "unavailable" | "remote" (unknown on another homeserver)
  statusMsg: string | null;
}

/** A room-scoped membership or member display-name update from Matrix sync. */
export interface RoomMembersChangedPayload {
  roomId: string;
  /** False for display-name edits, which do not affect join requests. */
  membershipChanged: boolean;
}

export interface RoomManagementMember extends Omit<RoomMember, "nameAmbiguous" | "invited"> {
  role: "creator" | "administrator" | "moderator" | "user" | "banned";
  /** Present for joined members; whether the current user may kick. */
  canKick?: boolean;
  /** Present for joined members; whether the current user may ban. */
  canBan?: boolean;
}

export interface RoomManagementMembersResponse {
  joined: RoomManagementMember[];
  banned: RoomManagementMember[];
}

/** From `get_member_moderation_permissions` — whether the current user may kick/ban this member. */
export interface MemberModerationPermissions {
  canKick: boolean;
  canBan: boolean;
}

/** From `get_room_member_profile` — room-scoped member details. */
export interface RoomMemberProfile {
  userId: string;
  displayName: string | null;
  avatarUrl: string | null;
  presence: string;
  statusMsg: string | null;
  role: "creator" | "administrator" | "moderator" | "user";
  powerLevel: number | null;
  joinedAtMs: number | null;
  nameAmbiguous: boolean;
  homeserver: string;
  isIgnored: boolean;
  canInvite: boolean;
  canKick: boolean;
  canBan: boolean;
}

export interface VoiceParticipant {
  userId: string;
  displayName: string | null;
  nameAmbiguous: boolean;
  avatarUrl: string | null;
}

export type RemoteVoiceJoin = "join" | "handoff";

/** Optional homeserver voice snapshot; unknown flags remain null. */
export interface LivekitVoiceParticipantInfo {
  identity: string;
  remoteJoin: RemoteVoiceJoin | null;
  isMuted: boolean | null;
  isDeafened: boolean | null;
  isSpeaking: boolean | null;
}

export interface VoiceMembershipSnapshot {
  roomIds: string[];
  participantsByRoom: Record<string, VoiceParticipant[]>;
  expiresAtByRoom: Record<string, number>;
}

export interface LivekitVoiceSnapshot {
  available: boolean;
  participantsByRoom: Record<string, LivekitVoiceParticipantInfo[]>;
  unsupportedRoomIds?: string[];
  retryAfterMs?: number;
}

export interface VoiceJoinResult {
  jwt: string;
  livekitUrl: string;
}
