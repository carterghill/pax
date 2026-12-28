import { sessionCache } from "./messages/messageCache.ts";
import { invoke } from "@tauri-apps/api/core";
import { androidMessageNotifications } from "../../utils/androidMessageNotifications.ts";
import type {
  MessageBatch,
  Message,
  MessageReactionPayload,
  PinnedMessagePreview,
  RoomPinPermission,
  RoomRedactionPolicy,
  RoomSendPermission,
} from "../../types/matrix";
import type { ComposerMessageContent } from "../../utils/composerEditorDom";

type MessageFormatting = Partial<Pick<ComposerMessageContent, "formattedBody" | "mentions">>;

const pendingNotificationClears = new Map<string, Promise<void>>();

export function clearRoomNotification(roomId: string, userId: string): Promise<void> {
  const key = JSON.stringify([userId, roomId]);
  const pending = pendingNotificationClears.get(key);
  if (pending) return pending;

  const requestedAt = Date.now();
  const clear = invoke<string | null>("clear_room_notification", { roomId, expectedUserId: userId })
    .then((through) => {
      androidMessageNotifications()?.dismissReadMessages?.(roomId, JSON.stringify(through ? [through] : []), requestedAt);
    })
    .finally(() => pendingNotificationClears.delete(key));
  pendingNotificationClears.set(key, clear);
  return clear;
}

export interface GetMessagesRequest {
  roomId: string;
  from?: string | null;
  limit: number;
}

export interface SendMessageRequest extends MessageFormatting {
  expectedDmPeerUserId?: string;
  roomId: string;
  body: string;
  replyToEventId?: string | null;
}

export interface PackSticker {
  shortcode: string;
  body: string;
  url: string;
  info: Record<string, unknown>;
}

export interface StickerPack {
  name: string;
  stickers: PackSticker[];
}

export type StickerSelection =
  | ({ kind: "pack" } & PackSticker)
  | { kind: "upload"; uploadId: string; body: string; mimetype: string; width: number; height: number };

export function getStickerPacks(roomId: string | null): Promise<StickerPack[]> {
  return invoke("get_sticker_packs", { roomId });
}

export function sendSticker(request: {
  roomId: string | null;
  expectedDmPeerUserId?: string;
  sticker: StickerSelection;
  thread?: MessageThreadTarget;
  replyToEventId?: string;
}): Promise<[roomId: string, eventId: string]> {
  return invoke("send_sticker", invokeArgs(request));
}

export interface SendFirstDirectMessageRequest extends MessageFormatting {
  peerUserId: string;
  body: string;
}

export interface MessageThreadTarget {
  rootEventId: string;
  latestEventId?: string | null;
}

export interface MessageEventRequest {
  roomId: string;
  eventId: string;
}

export interface EditMessageRequest extends MessageEventRequest, MessageFormatting {
  expectedDmPeerUserId?: string;
  body: string;
  previousMentions?: ComposerMessageContent["mentions"];
}

export interface SendReactionRequest {
  roomId: string;
  targetEventId: string;
  emoji: string;
}

export interface RemoveReactionRequest {
  roomId: string;
  targetEventId: string;
  key: string;
}

export interface TypingNoticeRequest {
  roomId: string;
  typing: boolean;
}

export interface UploadRoomFileRequest {
  roomId: string;
  uploadId: string;
  fileName: string;
  mimeType: string;
}

export interface SendFileMessageRequest extends MessageFormatting {
  expectedDmPeerUserId?: string;
  roomId: string;
  contentUri: string;
  encryptedFile?: MatrixEncryptedFile | null;
  fileName: string;
  mimeType: string;
  fileSize?: number | null;
  caption?: string | null;
  blurhash?: string | null;
  imageWidth?: number | null;
  imageHeight?: number | null;
  audioDurationMs?: number | null;
  thread?: MessageThreadTarget | null;
}

export interface UploadAndSendFileRequest {
  roomId: string;
  fileName: string;
  mimeType: string;
  data: string;
  caption?: string | null;
}

export type MatrixEncryptedFile = { url: string; key: object; iv: string; hashes: object; v: string };
export type UploadRoomFileResult = [contentUri: string, byteSize: number, encryptedFile: MatrixEncryptedFile | null];

function invokeArgs<T extends object>(request: T): Record<string, unknown> {
  return { ...request } as Record<string, unknown>;
}

// Capture the session before awaiting IPC. Late results must never update a new account.
async function messageBatch<T extends { roomId: string }>(command: string, request: T) {
  const cache = sessionCache;
  const batch = await invoke<MessageBatch>(command, invokeArgs(request));
  return cache.ingest(request.roomId, batch);
}

export function getMessages(request: GetMessagesRequest): Promise<MessageBatch> {
  return sessionCache.readPage(request.roomId, request.from ?? null, request.limit,
    () => messageBatch("get_messages", request));
}

// Local rows are chronological and provisional. Only the caller still
// viewing this room should project them, never the next logged-in account.
export function getLocalMessages(roomId: string) {
  return invoke<MessageBatch | null>("get_local_messages", { roomId });
}

/** A null page requests local search because the native encryption check ruled out server search. */
export async function searchRoomMessages(roomId: string, term: string, sender: string, nextBatch: string | null) {
  const cache = sessionCache;
  const batch = await invoke<MessageBatch | null>("search_room_messages", { roomId, term, sender: sender || null, nextBatch });
  return batch && cache.ingest(roomId, batch);
}

export function getMessagesAroundEvent(request: MessageEventRequest): Promise<MessageBatch> {
  return messageBatch("get_messages_around_event", request);
}

export async function getRoomMessage(request: MessageEventRequest): Promise<Message | null> {
  const cache = sessionCache;
  const message = await invoke<Message | null>("get_room_message", invokeArgs(request));
  if (!message) return null;
  return cache.ingest(request.roomId, { messages: [message], prevBatch: null }).messages[0] ?? null;
}

export function getThreadReplies(request: MessageEventRequest & { includeArticleReplies: boolean; from?: string | null }): Promise<MessageBatch> {
  return messageBatch("get_thread_replies", { ...request, from: request.from ?? null });
}

export function sendThreadReply(request: {
  expectedDmPeerUserId?: string;
  roomId: string;
  thread: MessageThreadTarget;
  body: string;
} & MessageFormatting): Promise<string> {
  return invoke("send_thread_reply", invokeArgs(request));
}

export function sendMessage(request: SendMessageRequest): Promise<void> {
  return invoke("send_message", {
    ...request,
    replyToEventId: request.replyToEventId ?? null,
  });
}

export function findDirectMessageRoom(peerUserId: string): Promise<string | null> {
  return invoke("find_direct_message_room", { peerUserId });
}

export function sendFirstDirectMessage(
  request: SendFirstDirectMessageRequest,
): Promise<string> {
  return invoke<string>("send_first_direct_message", invokeArgs(request));
}

export function editMessage(request: EditMessageRequest): Promise<void> {
  return invoke("edit_message", invokeArgs(request));
}

export function redactMessage(request: MessageEventRequest): Promise<void> {
  return invoke("redact_message", invokeArgs(request));
}

export async function sendRoomReaction(request: SendReactionRequest): Promise<void> {
  const cache = sessionCache;
  const reaction = await invoke<MessageReactionPayload>("send_room_reaction", invokeArgs(request));
  cache.react(reaction);
}

export async function removeRoomReaction(request: RemoveReactionRequest): Promise<void> {
  const cache = sessionCache;
  const removed = await invoke<string[]>("remove_room_reaction", invokeArgs(request));
  for (const id of removed) cache.redact(request.roomId, id);
}

export function getRoomRedactionPolicy(roomId: string): Promise<RoomRedactionPolicy> {
  return invoke<RoomRedactionPolicy>("get_room_redaction_policy", { roomId });
}

export function getRoomCanSendMessages(roomId: string): Promise<RoomSendPermission> {
  return invoke<RoomSendPermission>("get_room_can_send_messages", { roomId });
}

export function getRoomCanPinMessages(roomId: string): Promise<RoomPinPermission> {
  return invoke<RoomPinPermission>("get_room_can_pin_messages", { roomId });
}

export type AnnouncementRole = "creator" | "administrator" | "moderator";
export interface RoomAnnouncements {
  role: AnnouncementRole | null;
  canPin: boolean;
  canNotify: boolean;
  serverNotices: PinnedMessagePreview[];
}

export function getRoomAnnouncements(roomId: string) {
  return invoke<RoomAnnouncements>("get_room_announcements", { roomId });
}

export function roomAnnouncementRole(roomId: string, eventId: string, sender: string) {
  return invoke<AnnouncementRole | null>("room_announcement_role", { roomId, eventId, sender });
}

export function sendRoomAnnouncement(roomId: string, body: string, notify: boolean, pin: boolean) {
  return invoke<{ eventId: string; pinFailed: boolean }>("send_room_announcement", { roomId, body, notify, pin });
}

export function getRoomPinnedEventIds(roomId: string): Promise<string[]> {
  return invoke<string[]>("get_room_pinned_event_ids", { roomId });
}

export function getPinnedMessagePreviews(
  roomId: string,
): Promise<PinnedMessagePreview[]> {
  return invoke<PinnedMessagePreview[]>("get_pinned_message_previews", { roomId });
}

export function pinRoomMessage(request: MessageEventRequest): Promise<void> {
  return invoke("pin_room_message", invokeArgs(request));
}

export function unpinRoomMessage(request: MessageEventRequest): Promise<void> {
  return invoke("unpin_room_message", invokeArgs(request));
}

export function sendTypingNotice(request: TypingNoticeRequest): Promise<void> {
  return invoke("send_typing_notice", invokeArgs(request));
}

export function getMatrixImagePath(request: unknown, leaseId: string, previewEdge?: number): Promise<string> {
  return invoke<string>("get_matrix_image_path", { request, leaseId, previewEdge });
}

export function releaseMatrixMedia(leaseId: string): Promise<boolean> {
  return invoke("release_matrix_media", { leaseId });
}

export function clearMediaCache(): Promise<number> {
  return invoke<number>("clear_media_cache");
}

export function getMatrixMaxUploadBytes(): Promise<number | null> {
  return invoke<number | null>("get_matrix_max_upload_bytes");
}

export function roomFileStagingReset(uploadId: string): Promise<void> {
  return invoke("room_file_staging_reset", { uploadId });
}

export function roomFileStagingAppendBase64(
  uploadId: string,
  chunkB64: string,
): Promise<void> {
  return invoke("room_file_staging_append_b64", { uploadId, chunkB64 });
}

export function roomFileStagingByteLen(uploadId: string): Promise<number> {
  return invoke<number>("room_file_staging_byte_len", { uploadId });
}

export function roomFileStagingRemove(uploadId: string): Promise<void> {
  return invoke("room_file_staging_remove", { uploadId });
}

export function uploadRoomFile(
  request: UploadRoomFileRequest,
): Promise<UploadRoomFileResult> {
  return invoke<UploadRoomFileResult>("upload_room_file", invokeArgs(request));
}

export function sendFileMessage(request: SendFileMessageRequest): Promise<string> {
  return invoke<string>("send_file_message", {
    roomId: request.roomId,
    expectedDmPeerUserId: request.expectedDmPeerUserId,
    contentUri: request.contentUri,
    encryptedFile: request.encryptedFile ?? null,
    fileName: request.fileName,
    mimeType: request.mimeType,
    fileSize: request.fileSize ?? null,
    caption: request.caption ?? null,
    formattedBody: request.formattedBody ?? null,
    mentions: request.mentions ?? null,
    blurhash: request.blurhash ?? null,
    imageWidth: request.imageWidth ?? null,
    imageHeight: request.imageHeight ?? null,
    audioDurationMs: request.audioDurationMs ?? null,
    thread: request.thread ?? null,
  });
}

export function uploadAndSendFile(request: UploadAndSendFileRequest): Promise<void> {
  return invoke("upload_and_send_file", {
    roomId: request.roomId,
    fileName: request.fileName,
    mimeType: request.mimeType,
    data: request.data,
    caption: request.caption ?? null,
  });
}

export const chatApi = {
  getMessages,
  getMessagesAroundEvent,
  sendMessage,
  getStickerPacks,
  sendSticker,
  findDirectMessageRoom,
  sendFirstDirectMessage,
  editMessage,
  redactMessage,
  sendRoomReaction,
  removeRoomReaction,
  getRoomRedactionPolicy,
  getRoomCanSendMessages,
  getRoomCanPinMessages,
  getRoomPinnedEventIds,
  getPinnedMessagePreviews,
  pinRoomMessage,
  unpinRoomMessage,
  sendTypingNotice,
  getMatrixImagePath,
  releaseMatrixMedia,
  clearMediaCache,
  getMatrixMaxUploadBytes,
  roomFileStagingReset,
  roomFileStagingAppendBase64,
  roomFileStagingByteLen,
  roomFileStagingRemove,
  uploadRoomFile,
  sendFileMessage,
  uploadAndSendFile,
};
