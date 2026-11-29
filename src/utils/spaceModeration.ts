import { invoke } from "@tauri-apps/api/core";

export function moderateMember(
  action: "kick" | "ban" | "unban", userId: string, roomId: string, spaceId?: string | null,
) {
  if (spaceId) return invoke<void>("moderate_space_tree", { action, userId, spaceId });
  return invoke<void>(`${action}_user`, { roomId, userId, reason: null });
}
