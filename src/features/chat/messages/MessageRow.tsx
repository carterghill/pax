import { memo, useCallback } from "react";
import {
  MoreVertical,
  MessageSquare,
  Smile,
  Reply,
} from "lucide-react";
import type { Message, MessageReaction } from "../../../types/matrix";
import type { ResolvedColorScheme } from "../../../theme/types";
import type { useTheme } from "../../../theme/ThemeContext";
import type { MediaViewerOpenPayload } from "../../../components/MediaViewerModal";
import UserAvatar from "../../../components/UserAvatar";
import MemberName from "../../../components/MemberName";
import type { MemberLabelResolver } from "../../../data/RoomMemberStore";
import MessageContent from "./MessageContent";
import ReadReceiptAvatars from "./ReadReceiptAvatars";
import { RssArticleCard, useRssArticlePreview } from "./RssArticleCard";
import type { RssArticleCandidate } from "./rssArticle";

/* ------------------------------------------------------------------ */
/*  Helpers                                                            */
/* ------------------------------------------------------------------ */

export function formatMessageTime(timestamp: number): string {
  const date = new Date(timestamp);
  const now = new Date();
  const isToday = date.toDateString() === now.toDateString();
  const time = date.toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
  if (isToday) return `Today at ${time}`;
  const yesterday = new Date(now);
  yesterday.setDate(yesterday.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString())
    return `Yesterday at ${time}`;
  return `${date.toLocaleDateString()} ${time}`;
}

/* ------------------------------------------------------------------ */
/*  MessageRow                                                         */
/* ------------------------------------------------------------------ */

export const MESSAGE_HEADER_MARGIN_UNITS = 3;

export function messageRowVerticalPadding(showHeader: boolean, spacingUnit: number): number {
  return showHeader ? spacingUnit : spacingUnit / 2;
}

export interface MessageRowProps {
  msg: Message;
  readers?: string[];
  selfUserId: string;
  rssArticle: RssArticleCandidate | null;
  replyCount: number;
  threadOpen: boolean;
  threadUnread: boolean;
  onOpenThread?: (root: Message, article?: RssArticleCandidate) => void;
  showHeader: boolean;
  /** Reply control in the hover bar (not the ⋮ menu). */
  showReplyButton: boolean;
  /** Edit / delete / pin in the ⋮ menu. */
  showOverflowMenu: boolean;
  showHoverActions: boolean;
  canReact: boolean;
  isMenuOpen: boolean;
  isReactionPickerOpen: boolean;
  onRequestReply: (message: Message) => void;
  onOpenMenu: (eventId: string) => void;
  onToggleReactionPicker: (eventId: string) => void;
  onOpenMediaViewer: (message: Message, payload: MediaViewerOpenPayload) => void;
  onOpenDirectImage: (url: string, title: string, senderId: string) => void;
  menuAnchorRef: React.RefObject<HTMLButtonElement | null>;
  reactionPickerAnchorRef: React.RefObject<HTMLButtonElement | null>;
  onReactionChipClick: (eventId: string, key: string, reactedByMe: boolean) => void;
  onReactionChipHover: (
    e: React.MouseEvent<HTMLButtonElement>,
    r: MessageReaction,
  ) => void;
  onReactionChipHoverEnd: () => void;
  rowHighlight: string;
  spacingUnit: number;
  palette: ReturnType<typeof useTheme>["palette"];
  typography: ReturnType<typeof useTheme>["typography"];
  resolvedColorScheme: ResolvedColorScheme;
  replyThread: {
    targetEventId: string;
    senderId?: string;
    senderLabel: string;
    text: string;
  } | null;
  onReplyThreadClick: (eventId: string, sourceRoomId?: string) => void;
  onOpenSenderProfile?: (senderUserId: string) => void;
  onSenderContextMenu?: (event: React.MouseEvent, message: Message) => void;
  resolveMemberLabel: MemberLabelResolver;
}

const MessageRow = memo(function MessageRow({
  msg,
  readers,
  selfUserId,
  rssArticle,
  replyCount,
  threadOpen,
  threadUnread,
  onOpenThread,
  showHeader,
  showReplyButton,
  showOverflowMenu,
  showHoverActions,
  canReact,
  isMenuOpen,
  isReactionPickerOpen,
  onRequestReply,
  onOpenMenu,
  onToggleReactionPicker,
  onOpenMediaViewer,
  onOpenDirectImage,
  menuAnchorRef,
  reactionPickerAnchorRef,
  onReactionChipClick,
  onReactionChipHover,
  onReactionChipHoverEnd,
  rowHighlight,
  spacingUnit,
  palette,
  typography,
  resolvedColorScheme,
  replyThread,
  onReplyThreadClick,
  onOpenSenderProfile,
  onSenderContextMenu,
  resolveMemberLabel,
}: MessageRowProps) {
  const senderLabel = resolveMemberLabel(msg.sender, msg.senderName);
  const openDirectImage = useCallback(
    (url: string, title: string) => onOpenDirectImage(url, title, msg.sender),
    [onOpenDirectImage, msg.sender],
  );
  const { rowRef, preview, reveal, hide } = useRssArticlePreview(rssArticle, msg.eventId);
  const article = rssArticle;
  const openArticleThread = article && onOpenThread
    ? () => onOpenThread(msg, { ...article, headline: preview?.article.title || article.headline })
    : undefined;
  const menuBtn = spacingUnit * 7;
  const verticalPadding = messageRowVerticalPadding(showHeader, spacingUnit);
  const rowActive = isMenuOpen || isReactionPickerOpen;
  const groupShadow =
    resolvedColorScheme === "light"
      ? "0 1px 3px rgba(0,0,0,0.08)"
      : "0 2px 8px rgba(0,0,0,0.35)";
  type HoverActionKind = "reply" | "react" | "menu";
  const hoverActionKinds: HoverActionKind[] = [];
  if (showReplyButton) hoverActionKinds.push("reply");
  if (canReact) hoverActionKinds.push("react");
  if (showOverflowMenu) hoverActionKinds.push("menu");

  return (
    <div
      ref={rowRef}
      data-message-event-id={msg.eventId}
      className="pax-message-row"
      style={{
        position: "relative",
        padding: `${verticalPadding}px ${spacingUnit * 2}px ${verticalPadding}px ${spacingUnit * 4}px`,
        display: "flex",
        gap: spacingUnit * 3,
        marginTop: showHeader ? spacingUnit * MESSAGE_HEADER_MARGIN_UNITS : 0,
        borderTopLeftRadius: 0,
        borderBottomLeftRadius: 0,
        borderTopRightRadius: spacingUnit * 1.5,
        borderBottomRightRadius: spacingUnit * 1.5,
        backgroundColor: rowActive ? rowHighlight : "transparent",
        transition: "background-color 0.12s ease",
      }}
    >
      {/* Avatar column */}
      {!article && (
        <div
          style={{ width: 40, flexShrink: 0 }}
          onContextMenu={showHeader && onSenderContextMenu ? (event) => onSenderContextMenu(event, msg) : undefined}
        >
          {showHeader &&
            (onOpenSenderProfile ? (
              <button
                type="button"
                title="View profile"
                onClick={() => onOpenSenderProfile(msg.sender)}
                style={{
                  display: "block",
                  margin: 0,
                  padding: 0,
                  border: "none",
                  background: "none",
                  cursor: "pointer",
                  borderRadius: "50%",
                  lineHeight: 0,
                }}
              >
                <UserAvatar
                  userId={msg.sender}
                  displayName={senderLabel}
                  avatarUrlHint={msg.avatarUrl}
                  size={40}
                />
              </button>
            ) : (
              <UserAvatar
                userId={msg.sender}
                displayName={senderLabel}
                avatarUrlHint={msg.avatarUrl}
                size={40}
              />
            ))}
        </div>
      )}

      {/* Content column */}
      <div style={{ flex: 1, minWidth: 0 }}>
        {!article && showHeader && (
          <div
            style={{
              display: "flex",
              alignItems: "baseline",
              gap: spacingUnit * 2,
            }}
          >
            {onOpenSenderProfile ? (
              <button
                type="button"
                title="View profile"
                onClick={() => onOpenSenderProfile(msg.sender)}
                onContextMenu={onSenderContextMenu ? (event) => onSenderContextMenu(event, msg) : undefined}
                style={{
                  margin: 0,
                  padding: 0,
                  border: "none",
                  background: "none",
                  cursor: "pointer",
                  font: "inherit",
                  fontWeight: typography.fontWeightMedium,
                  color: palette.textHeading,
                  fontSize: typography.fontSizeBase,
                  textAlign: "left",
                }}
              >
                <MemberName userId={msg.sender} label={senderLabel} />
              </button>
            ) : (
              <span
                onContextMenu={onSenderContextMenu ? (event) => onSenderContextMenu(event, msg) : undefined}
                style={{
                  fontWeight: typography.fontWeightMedium,
                  color: palette.textHeading,
                  fontSize: typography.fontSizeBase,
                }}
              >
                <MemberName userId={msg.sender} label={senderLabel} />
              </span>
            )}
            <span
              style={{
                fontSize: typography.fontSizeSmall,
                color: palette.textSecondary,
              }}
            >
              {formatMessageTime(msg.timestamp)}
            </span>
          </div>
        )}

        {replyThread ? (
          <button
            type="button"
            onClick={() => onReplyThreadClick(replyThread.targetEventId, msg.historyRoomId)}
            title="Jump to original message"
            style={{
              display: "block",
              width: "100%",
              marginTop: showHeader ? spacingUnit : spacingUnit * 0.5,
              marginBottom: spacingUnit * 0.5,
              padding: `${spacingUnit * 0.9}px ${spacingUnit * 1.25}px`,
              textAlign: "left",
              border: "none",
              borderLeft: `3px solid ${palette.textSecondary}`,
              borderRadius: spacingUnit * 0.75,
              backgroundColor: palette.bgTertiary,
              cursor: "pointer",
              fontFamily: typography.fontFamily,
            }}
          >
            <div
              style={{
                fontSize: typography.fontSizeSmall,
                fontWeight: typography.fontWeightMedium,
                color: palette.textHeading,
                marginBottom: 2,
              }}
            >
              {replyThread.senderId
                ? <MemberName userId={replyThread.senderId} label={replyThread.senderLabel} />
                : replyThread.senderLabel}
            </div>
            <div
              style={{
                fontSize: typography.fontSizeSmall,
                color: palette.textSecondary,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {replyThread.text}
            </div>
          </button>
        ) : null}

        {article ? (
          <RssArticleCard
            candidate={article}
            preview={preview}
            onReveal={reveal}
            onHide={hide}
            sender={msg.sender}
            postedAt={formatMessageTime(msg.timestamp)}
          />
        ) : (
          <MessageContent
            msg={msg}
            selfUserId={selfUserId}
            spacingUnit={spacingUnit}
            palette={palette}
            typography={typography}
            onOpenMediaViewer={(payload) => onOpenMediaViewer(msg, payload)}
            onOpenDirectImage={openDirectImage}
            onOpenSenderProfile={onOpenSenderProfile}
            resolveMemberLabel={resolveMemberLabel}
          />
        )}
        {onOpenThread && (threadUnread || replyCount > 0 || (article && showReplyButton)) && (
          <button
            type="button"
            aria-expanded={threadOpen}
            onClick={openArticleThread ?? (() => onOpenThread(msg))}
            style={{
              display: "inline-flex",
              alignItems: "center",
              gap: spacingUnit * 1.5,
              marginTop: spacingUnit,
              padding: `${spacingUnit * 1.5}px ${spacingUnit * 2}px`,
              border: 0,
              borderRadius: spacingUnit * 1.5,
              backgroundColor: threadOpen ? palette.bgActive : "transparent",
              color: palette.textSecondary,
              font: "inherit",
              fontSize: typography.fontSizeSmall,
              fontWeight: typography.fontWeightMedium,
              cursor: "pointer",
            }}
          >
            <MessageSquare size={15} aria-hidden="true" />
            {replyCount === 0 ? (threadUnread ? "Replies" : "Reply in thread") : replyCount === 1 ? "1 reply" : `${replyCount} replies`}
            {threadUnread && <strong style={{ color: palette.accent }}>Unread</strong>}
          </button>
        )}
        {msg.reactions && msg.reactions.length > 0 ? (
          <div
            style={{
              display: "flex",
              flexWrap: "wrap",
              alignItems: "center",
              gap: spacingUnit * 1.4,
              marginTop: spacingUnit * 1.5,
            }}
            role="group"
            aria-label="Reactions"
          >
            {msg.reactions.map((r) => (
              <button
                key={r.key}
                type="button"
                aria-label={
                  r.reactedByMe
                    ? `Remove your ${r.key} reaction`
                    : `React with ${r.key}`
                }
                onClick={() => { if (!msg.historyRoomId) onReactionChipClick(msg.eventId, r.key, r.reactedByMe); }}
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  justifyContent: "center",
                  gap: spacingUnit * 0.85,
                  minHeight: spacingUnit * 6.5,
                  padding: `${spacingUnit * 1.1}px ${spacingUnit * 2.1}px`,
                  borderRadius: 9999,
                  border: `1px solid ${r.reactedByMe ? palette.border : palette.border}`,
                  backgroundColor: r.reactedByMe
                    ? `${palette.bgActive}`
                    : palette.bgTertiary,
                  color: palette.textPrimary,
                  fontSize: Math.round(typography.fontSizeBase * 1.2),
                  lineHeight: 1.1,
                  fontFamily: `${typography.fontFamily}, var(--pax-twemoji-font-stack)`,
                  cursor: "pointer",
                }}
                onMouseEnter={(e) => {
                  e.currentTarget.style.filter = "brightness(1.06)";
                  onReactionChipHover(e, r);
                }}
                onMouseLeave={(e) => {
                  e.currentTarget.style.filter = "none";
                  onReactionChipHoverEnd();
                }}
              >
                <span aria-hidden>{r.key}</span>
                <span
                  style={{
                    color: palette.textSecondary,
                    fontSize: Math.round(typography.fontSizeBase * 1.05),
                    fontWeight: typography.fontWeightMedium,
                    minWidth: "1.1em",
                    textAlign: "center",
                    fontFeatureSettings: '"tnum"',
                    fontFamily: typography.fontFamily,
                  }}
                >
                  {r.count}
                </span>
              </button>
            ))}
          </div>
        ) : null}
        {readers?.length ? (
          <ReadReceiptAvatars readers={readers} resolveMemberLabel={resolveMemberLabel} />
        ) : null}
      </div>

      {/* Reply + react + overflow (hover), single control group */}
      {showHoverActions && (
        <div
          data-message-actions-root
          className="pax-message-actions"
          style={{
            position: "absolute",
            top: 0,
            right: spacingUnit * 2,
            transform: "translateY(-50%)",
            zIndex: 2,
            display: "flex",
            flexDirection: "row",
            alignItems: "center",
            ...(rowActive
              ? { opacity: 1, pointerEvents: "auto" as const }
              : {}),
          }}
        >
          <div
            style={{
              display: "flex",
              flexDirection: "row",
              alignItems: "stretch",
              border: `1px solid ${palette.border}`,
              borderRadius: spacingUnit * 1.25,
              overflow: "hidden",
              backgroundColor: palette.bgTertiary,
              boxShadow: groupShadow,
            }}
          >
            {hoverActionKinds.map((kind, i) => {
              const isFirst = i === 0;
              const segBtn = {
                display: "flex" as const,
                alignItems: "center" as const,
                justifyContent: "center" as const,
                width: menuBtn,
                minHeight: menuBtn,
                padding: 0,
                border: "none" as const,
                borderLeft: isFirst
                  ? "none"
                  : (`1px solid ${palette.border}` as const),
                borderRadius: 0,
                color: palette.textSecondary,
                cursor: "pointer" as const,
              };
              if (kind === "reply") {
                return (
                  <button
                    key="reply"
                    type="button"
                    title={openArticleThread ? "Reply in thread" : "Reply"}
                    aria-label={openArticleThread ? "Reply in thread" : "Reply"}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={openArticleThread ?? (() => onRequestReply(msg))}
                    style={{
                      ...segBtn,
                      backgroundColor: palette.bgTertiary,
                    }}
                    onMouseEnter={(e) => {
                      e.currentTarget.style.backgroundColor = palette.bgHover;
                    }}
                    onMouseLeave={(e) => {
                      e.currentTarget.style.backgroundColor = palette.bgTertiary;
                    }}
                  >
                    <Reply size={18} strokeWidth={2} />
                  </button>
                );
              }
              if (kind === "react") {
                return (
                  <button
                    key="react"
                    ref={
                      isReactionPickerOpen ? reactionPickerAnchorRef : undefined
                    }
                    type="button"
                    aria-label="Add reaction"
                    aria-expanded={isReactionPickerOpen}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => onToggleReactionPicker(msg.eventId)}
                    style={{
                      ...segBtn,
                      backgroundColor: isReactionPickerOpen
                        ? palette.bgHover
                        : palette.bgTertiary,
                    }}
                    onMouseEnter={(e) => {
                      if (!isReactionPickerOpen) {
                        e.currentTarget.style.backgroundColor = palette.bgHover;
                      }
                    }}
                    onMouseLeave={(e) => {
                      e.currentTarget.style.backgroundColor = isReactionPickerOpen
                        ? palette.bgHover
                        : palette.bgTertiary;
                    }}
                  >
                    <Smile size={18} strokeWidth={2} />
                  </button>
                );
              }
              return (
                <button
                  key="menu"
                  ref={isMenuOpen ? menuAnchorRef : undefined}
                  type="button"
                  title="Message actions"
                  aria-expanded={isMenuOpen}
                  aria-haspopup="menu"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => onOpenMenu(msg.eventId)}
                  style={{
                    ...segBtn,
                    backgroundColor: isMenuOpen
                      ? palette.bgHover
                      : palette.bgTertiary,
                  }}
                  onMouseEnter={(e) => {
                    if (!isMenuOpen) {
                      e.currentTarget.style.backgroundColor = palette.bgHover;
                    }
                  }}
                  onMouseLeave={(e) => {
                    e.currentTarget.style.backgroundColor = isMenuOpen
                      ? palette.bgHover
                      : palette.bgTertiary;
                  }}
                >
                  <MoreVertical size={18} strokeWidth={2} />
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
});

export default MessageRow;
