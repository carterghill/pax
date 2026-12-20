import { invoke } from "@tauri-apps/api/core";
import type { Room } from "../types/matrix";

export type CreatedRoom = {
  room: Room;
  pendingLink: { parentSpaceId: string; error: string } | null;
};

type CreatedSpaceChild = { roomId: string; linkError: string | null };

/** Retain the created Matrix ID through link failures and local UI failures. */
export async function submitRoomCreation(
  previous: CreatedRoom | null,
  parentSpaceId: string | null,
  draft: Omit<Room, "id" | "parentSpaceIds">,
  options: Record<string, unknown>,
): Promise<CreatedRoom> {
  if (previous) {
    const link = previous.pendingLink;
    if (!link) return previous;
    try {
      await invoke("retry_created_space_child_link", {
        parentSpaceId: link.parentSpaceId,
        childRoomId: previous.room.id,
      });
    } catch (error) {
      return { room: previous.room, pendingLink: { ...link, error: String(error) } };
    }
    return { room: { ...previous.room, parentSpaceIds: [link.parentSpaceId] }, pendingLink: null };
  }

  const args = {
    ...options, name: draft.name, topic: draft.topic ?? null,
    ...(!draft.isSpace && { encrypted: draft.isEncrypted === true }),
  };
  if (!parentSpaceId) {
    const id = await invoke<string>(draft.isSpace ? "create_space" : "create_standalone_room", args);
    return { room: { ...draft, id, parentSpaceIds: [] }, pendingLink: null };
  }
  const result = draft.isSpace
    ? await invoke<CreatedSpaceChild>("create_sub_space", { ...args, parentSpaceId })
    : await invoke<CreatedSpaceChild>("create_room_in_space", { ...args, spaceId: parentSpaceId });
  const pendingLink = result.linkError === null ? null : { parentSpaceId, error: result.linkError };
  return {
    room: { ...draft, id: result.roomId, parentSpaceIds: pendingLink ? [] : [parentSpaceId] },
    pendingLink,
  };
}
