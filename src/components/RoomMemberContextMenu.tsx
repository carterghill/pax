import { moderateMember } from "../utils/spaceModeration";
import { useRoomCallPermissions } from "../hooks/useRoomCallPermissions";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { MemberModerationPermissions } from "../types/matrix";
import MemberContextMenu from "./MemberContextMenu";
import ModerationScopeDialog from "./ModerationScopeDialog";

export interface MemberMenuTarget {
  x: number;
  y: number;
  userId: string;
  displayName: string;
}

interface RoomMemberContextMenuProps {
  target: MemberMenuTarget | null;
  onCallMember?: (userId: string) => void;
  roomId: string;
  roomName: string;
  currentUserId: string;
  moderationSpaceRootId: string | null;
  moderationSpaceName: string | null;
  onClose: () => void;
  onOpenProfile: (userId: string) => void;
  onStartDirectMessage: (userId: string, displayName: string) => void;
}

export default function RoomMemberContextMenu({
  target,
  roomId,
  roomName,
  currentUserId,
  moderationSpaceRootId,
  moderationSpaceName,
  onClose,
  onOpenProfile,
  onStartDirectMessage,
  onCallMember,
}: RoomMemberContextMenuProps) {
  const [allowed, setAllowed] = useState<{
    target: MemberMenuTarget;
    permissions: MemberModerationPermissions;
  } | null>(null);
  const [moderation, setModeration] = useState<{
    kind: "kick" | "ban";
    target: MemberMenuTarget;
  } | null>(null);
  const [moderationBusy, setModerationBusy] = useState(false);
  const [moderationError, setModerationError] = useState<string | null>(null);
  const permissions = useRoomCallPermissions(target && onCallMember ? roomId : undefined, target?.userId);
  const isSelf = target?.userId === currentUserId;

  useEffect(() => {
    if (!target || isSelf) return;
    let cancelled = false;
    void invoke<MemberModerationPermissions>("get_member_moderation_permissions", {
      roomId,
      memberUserId: target.userId,
    }).then((permissions) => {
      if (!cancelled) setAllowed({ target, permissions });
    }, () => {});
    return () => { cancelled = true; };
  }, [isSelf, roomId, target]);

  const chooseModeration = (kind: "kick" | "ban") => {
    if (!target) return;
    setModerationError(null);
    setModeration({ kind, target });
    onClose();
  };

  const runModeration = async (spaceId?: string | null) => {
    if (!moderation || moderationBusy) return;
    setModerationBusy(true);
    try {
      await moderateMember(moderation.kind, moderation.target.userId, roomId, spaceId);
      setModeration(null);
    } catch (error) {
      setModerationError(String(error));
    } finally {
      setModerationBusy(false);
    }
  };

  return (
    <>
      {target && (
        <MemberContextMenu
          key={target.userId}
          {...target}
          currentUserId={currentUserId}
          onClose={onClose}
          onProfile={() => {
            onClose();
            onOpenProfile(target.userId);
          }}
          onSendMessage={isSelf ? undefined : () => {
            onClose();
            onStartDirectMessage(target.userId, target.displayName);
          }}
          onCall={!isSelf && permissions?.member && onCallMember ? () => {
            onClose();
            onCallMember(target.userId);
          } : undefined}
          moderation={allowed?.target === target ? allowed.permissions : undefined}
          onKick={() => chooseModeration("kick")}
          onBan={() => chooseModeration("ban")}
        />
      )}
      {moderation && (
        <ModerationScopeDialog
          kind={moderation.kind}
          targetDisplayName={moderation.target.displayName}
          currentRoomName={roomName}
          showSpaceScope={!!moderationSpaceRootId}
          spaceName={moderationSpaceName}
          busy={moderationBusy}
          error={moderationError}
          onSpaceScope={() => void runModeration(moderationSpaceRootId)}
          onRoomOnly={() => void runModeration()}
          onCancel={() => { if (!moderationBusy) setModeration(null); }}
        />
      )}
    </>
  );
}
