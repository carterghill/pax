import { useState, useEffect, useRef, useCallback, useMemo, useId, useSyncExternalStore, type CSSProperties, type ReactNode } from "react";
import { useRoomRedactionPolicy } from "../hooks/useRoomRedactionPolicy";
import { useRoomCanSendMessages } from "../hooks/useRoomCanSendMessages";
import { useRoomCanPinMessages } from "../hooks/useRoomCanPinMessages";
import { useRoomPinnedEventIds } from "../hooks/useRoomPinnedEventIds";
import { useResolveMemberLabel } from "../hooks/useResolveMemberLabel";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { ArrowLeft, Hash, MessageSquare, Rss, Search, UserPlus, Users } from "lucide-react";
import DmCallButtons from "../components/DmCallButtons";
import { RssFeedStatusPanel, RssFeedStatusToggle, useRssFeedStatus } from "../components/RssFeedStatus";
import NavBackButton from "../components/NavBackButton";
import UserAvatar from "../components/UserAvatar";
import MessageList, { type MessageListHandle } from "../components/MessageList";
import PinnedMessagesMenu from "../components/PinnedMessagesMenu";
import { ActiveServerNotices, AnnouncementButton, useRoomAnnouncements } from "../components/RoomAnnouncements";
import RoomSearch from "../components/RoomSearch";
import MessageInput, { type EditingMessageRef, type MessageFileSendBridge } from "../components/MessageInput";
import UserMenu from "../components/UserMenu";
import RoomMemberContextMenu, { type MemberMenuTarget } from "../components/RoomMemberContextMenu";
import UserProfileDialog from "../components/UserProfileDialog";
import { PeerIdentityButton, RoomIdentityWarnings } from "../components/PeerIdentity";
import RoomDownloadsButton from "../components/RoomDownloadsButton";
import AppUpdateButton from "../components/AppUpdateButton";
import RoomHeaderTitle, { RoomHeaderIcon } from "../components/RoomHeaderTitle";
import SideDrawer from "../components/SideDrawer";
import { useMessageProjection, useMessages } from "../hooks/useMessages";
import { useRoomUpgradeHistory } from "../hooks/useRoomUpgradeHistory";
import type { RoomsForLayout } from "../hooks/useRooms";
import { useMatrixUserProfile } from "../hooks/useMatrixUserProfile";
import { useTheme } from "../theme/ThemeContext";
import { RoomMediaScope } from "../context/MediaPreviewContext";
import { Message, Room } from "../types/matrix";
import { useResizeHandle } from "../hooks/useResizeHandle";
import { GroupAvatar } from "../components/HomeInbox";
import { effectiveDmTitle, isDmChatUi, isOneToOneChatUi } from "../utils/dmDisplay";
import { useUnavailableMessages } from "../hooks/useUnavailableMessages";
import UnavailableMessagesNotice from "../components/UnavailableMessagesNotice";
import EncryptionSettingsPanel from "../components/EncryptionSettingsPanel";
import Dialog from "../components/Dialog";
import { useEncryption } from "../context/EncryptionContext";
import { useIgnoredUsers } from "../context/IgnoredUsersContext";
import ThreadDrawer from "../features/chat/messages/ThreadDrawer";
import { rssArticleCandidate, type RssArticleCandidate } from "../features/chat/messages/rssArticle";
import { getRoomMessage } from "../features/chat/api";
import { threadReplyCount, type RoomThread } from "../features/chat/messages/roomThreads";
import { useRoomThreads } from "../features/chat/messages/useRoomThreads";
import { useObserveThreads, useUnreadThreads } from "../context/ThreadReadsContext";
import { recentRssList, subscribeToRssLists } from "../features/rss/api";

const MIN_USER_MENU_WIDTH = 180;
const MAX_USER_MENU_WIDTH = 400;
const USER_MENU_RESIZE_HANDLE = 6;
/** Leave the right edge clear for the receipt and scrollbar. */
const TYPING_STRIP_INSET_PX = 112;
const NO_THREAD_REPLIES: Message[] = [];

/** `#rrggbb` → RGB. Used so fade uses same-color alpha (plain `transparent` gradients tint gray). */
function hexRgb(hex: string): [number, number, number] | null {
  const m = /^#([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return null;
  const n = parseInt(m[1], 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

interface ChatViewProps {
  userId: string;
  userMenuWidth: number;
  onUserMenuWidthChange: (width: number) => void;
  onStartDirectMessage: (peerUserId: string, displayNameHint: string) => void;
  onComposerAutoFocus?: () => void;
  onCreateGroup?: () => void;
  onStartCall?: (video: boolean) => void;
  onCallMember?: (userId: string) => void;
  callUnavailable?: string;
  callContent?: ReactNode;
  /** Opened from a system notification: scroll this timeline event after the room is active. */
  notificationJump?: { roomId: string; eventId: string; fromNotification: boolean } | null;
  roomVisible?: boolean;
  onNotificationJumpConsumed?: () => void;
  /** Root of the active space when the selected room belongs to its hierarchy. */
  moderationSpaceRootId?: string | null;
  moderationSpaceName?: string | null;
  room?: Room;
  getRoom?: RoomsForLayout["getRoom"];
  expectedDmPeerUserId?: string;
  draftDm?: { peerUserId: string; displayNameHint: string } | null;
  onDraftDmResolved?: (roomId: string) => void | Promise<void>;
  onCancelDraftDm?: () => void;
  isMobile?: boolean;
  /** Mobile: open the navigation drawer. */
  onOpenNavigation?: () => void;
}

interface TypingPayload {
  roomId: string;
  userIds: string[];
}

function TypingIndicator({
  names,
  localTyping,
}: {
  names: string[];
  localTyping?: boolean;
}) {
  const { palette, typography, spacing } = useTheme();
  if (!localTyping && names.length === 0) return null;

  const ordered = localTyping ? ["You", ...names] : [...names];
  let text: string;
  if (ordered.length === 1) {
    text = localTyping ? "You are typing" : `${ordered[0]} is typing`;
  } else if (ordered.length === 2) {
    text = `${ordered[0]} and ${ordered[1]} are typing`;
  } else {
    text = `${ordered[0]} and ${ordered.length - 1} others are typing`;
  }

  const bg = palette.bgPrimary;
  const rowPadY = spacing.unit * 0.5;
  const rowPadX = spacing.unit * 3;
  /** Pull the strip up so the top can composite over the thread. */
  const overThreadPx = spacing.unit * 3;
  const rgb = hexRgb(bg);
  /**
   * Balance: a clear top over the thread, then a visible scrim (not ghosted), and the text row
   * sits in the lower third where alpha is already near-opaque. Stops are % of total strip height.
   */
  const fadeBackground =
    rgb != null
      ? `linear-gradient(to bottom, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 0) 0%, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 0) 8%, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 0.38) 32%, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 0.78) 55%, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 0.95) 72%, rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, 1) 100%)`
      : `linear-gradient(to bottom, transparent 0%, transparent 8%, ${bg} 100%)`;

  return (
    <div
      style={{
        position: "absolute",
        left: 0,
        right: TYPING_STRIP_INSET_PX,
        bottom: "100%",
        zIndex: 2,
        pointerEvents: "none",
        paddingTop: overThreadPx,
        paddingLeft: rowPadX,
        paddingRight: rowPadX,
        paddingBottom: rowPadY,
        boxSizing: "border-box",
        backgroundColor: "transparent",
        backgroundImage: fadeBackground,
        backgroundRepeat: "no-repeat",
        backgroundSize: "100% 100%",
        fontSize: typography.fontSizeSmall,
        color: palette.textSecondary,
        lineHeight: `${spacing.unit * 5 - 2 * rowPadY}px`,
      }}
    >
      <div style={{ display: "flex", alignItems: "center", gap: spacing.unit }}>
        <span style={{ display: "inline-flex", gap: 2 }}>
          {[0, 1, 2].map((i) => (
            <span
              key={i}
              style={{
                width: 4,
                height: 4,
                borderRadius: "50%",
                backgroundColor: palette.textSecondary,
                animation: `typingDot 1.4s infinite`,
                animationDelay: `${i * 0.2}s`,
              }}
            />
          ))}
        </span>
        <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{text}</span>
      </div>
      <style>{`
        @keyframes typingDot {
          0%, 60%, 100% { opacity: 0.3; transform: translateY(0); }
          30% { opacity: 1; transform: translateY(-2px); }
        }
      `}</style>
    </div>
  );
}

export default function ChatView({
  room,
  getRoom,
  draftDm,
  expectedDmPeerUserId,
  userId,
  userMenuWidth,
  onUserMenuWidthChange,
  onStartDirectMessage,
  onComposerAutoFocus,
  onCreateGroup,
  onStartCall,
  onCallMember,
  callUnavailable,
  callContent,
  notificationJump = null,
  roomVisible = true,
  onNotificationJumpConsumed,
  moderationSpaceRootId = null,
  moderationSpaceName = null,
  onDraftDmResolved,
  onCancelDraftDm,
  isMobile = false,
  onOpenNavigation,
}: ChatViewProps) {
  const isDraft = draftDm != null;
  const activeRoom = room ?? null;
  const { userIds: ignoredUsers, revision: ignoreListRevision } = useIgnoredUsers();
  const announcements = useRoomAnnouncements(isDraft ? null : activeRoom?.id ?? null, ignoreListRevision);
  const draftPeerProfile = useMatrixUserProfile(isDraft && draftDm ? draftDm.peerUserId : null);

  const {
    messages,
    latestEventId,
    latestPageRequestedAt,
    loadOlder,
    loadNewer,
    hasOlder,
    isAtLatest: roomAtLatest,
    loadingOlder,
    initialLoading,
    initialFetchFinished,
    hasConfirmedTimeline,
    searchHistoryCursor,
    pendingRecentCount,
    showJumpToRecent,
    jumpToRecent: jumpToRoomTail,
    refresh,
    removeMessageById,
    addOptimisticMessage,
    patchMessage,
    patchMessageByUploadId,
    replaceMessageEventId,
    loadMessagesAroundEvent: loadRoomContext,
  } = useMessages(isDraft ? null : activeRoom!.id, isDraft ? null : userId);
  const history = useRoomUpgradeHistory(activeRoom?.id ?? null, activeRoom?.historyRoomIds);
  const { loadAround: loadHistoryAround, reset: resetHistory, hasNewer: inHistory } = history;
  const isAtLatest = roomAtLatest && !inHistory;
  const jumpToRecent = useCallback(() => {
    resetHistory();
    return jumpToRoomTail();
  }, [resetHistory, jumpToRoomTail]);
  const loadMessagesAroundEvent = useCallback((eventId: string, signal?: AbortSignal) => {
    resetHistory();
    return loadRoomContext(eventId, signal);
  }, [resetHistory, loadRoomContext]);
  const [retryingUpgrade, setRetryingUpgrade] = useState(false);
  const [upgradeResult, setUpgradeResult] = useState<{ roomId: string; message: string } | null>(null);
  const retryUpgrade = async () => {
    if (!activeRoom) return;
    const id = activeRoom.id;
    setRetryingUpgrade(true);
    setUpgradeResult(null);
    try {
      const latest = await invoke<string>("join_room", { roomId: id });
      if (latest === id) {
        setUpgradeResult({ roomId: id, message: "The replacement may require an invitation." });
      }
    } catch (error) {
      setUpgradeResult({ roomId: id, message: String(error) });
    } finally {
      setRetryingUpgrade(false);
    }
  };

  const rssRoomId = !isDraft && activeRoom?.isRss ? activeRoom.id : null;
  const rssFeed = useRssFeedStatus(rssRoomId);
  // The synced room state is available before the provider's live status check.
  const rssSettings = rssFeed?.status ?? activeRoom?.rssProvider;
  const rssBot = rssRoomId ? rssSettings?.botUserId : undefined;
  const rssProvider = useMemo(
    () => rssBot ? { botUserId: rssBot } : undefined,
    [rssBot],
  );
  const getRssSubscriptions = useCallback(() => recentRssList(rssRoomId, rssBot), [rssRoomId, rssBot]);
  const rssSubscriptions = useSyncExternalStore(subscribeToRssLists, getRssSubscriptions);
  const threadRoomId = isDraft ? null : activeRoom?.id ?? null;
  const roomThreads = useRoomThreads(threadRoomId, rssProvider, messages, rssSubscriptions);
  useObserveThreads(threadRoomId, roomThreads.threads, roomThreads.replies, userId, ignoredUsers);
  const unreadThreads = useUnreadThreads(threadRoomId);
  const unreadLabel = `${unreadThreads.size} unread thread${unreadThreads.size === 1 ? "" : "s"}`;
  const timeline = useMemo(
    () => {
      if (inHistory) return history.messages;
      return history.messages.length ? history.messages.concat(roomThreads.visibleMessages) : roomThreads.visibleMessages;
    },
    [inHistory, history.messages, roomThreads.visibleMessages],
  );
  const rssPanelId = useId();
  const rssButtonRef = useRef<HTMLButtonElement>(null);
  const selfProfile = useMatrixUserProfile(isDraft ? null : userId);

  const fileSendBridge: MessageFileSendBridge | null = useMemo(
    () =>
      isDraft
        ? null
        : {
            addOptimistic: addOptimisticMessage,
            patchMessage,
            patchMessageByUploadId,
            replaceMessageEventId,
            removeMessage: removeMessageById,
          },
    [
      isDraft,
      addOptimisticMessage,
      patchMessage,
      patchMessageByUploadId,
      replaceMessageEventId,
      removeMessageById,
    ],
  );
  const redactionPolicy = useRoomRedactionPolicy(isDraft ? null : activeRoom!.id);
  const canSendMessages = useRoomCanSendMessages(isDraft ? null : activeRoom!.id);
  const canPinMessages = useRoomCanPinMessages(isDraft ? null : activeRoom!.id);
  const { pinnedEventIds, refreshPinned } = useRoomPinnedEventIds(
    isDraft ? null : activeRoom!.id,
  );
  const { palette, typography, spacing } = useTheme();
  const [typing, setTyping] = useState<TypingPayload | null>(null);
  const { resolveMemberLabel } = useResolveMemberLabel(activeRoom?.id ?? "");
  const typingNames = typing && typing.roomId === activeRoom?.id
    ? typing.userIds.filter(id => id !== userId && !ignoredUsers.has(id)).map(id => resolveMemberLabel(id))
    : [];
  const [localTyping, setLocalTyping] = useState(false);
  const [showUsers, setShowUsers] = useState(!isMobile);
  const [editingMessage, setEditingMessage] = useState<EditingMessageRef | null>(null);
  const [replyDraft, setReplyDraft] = useState<Message | null>(null);
  const [memberMenu, setMemberMenu] = useState<(MemberMenuTarget & { roomId: string }) | null>(null);
  const openMemberMenu = useCallback((event: React.MouseEvent, targetId: string, displayName: string) => {
    if (!activeRoom) return;
    event.preventDefault();
    event.stopPropagation();
    const rect = event.currentTarget.getBoundingClientRect();
    setMemberMenu({
      roomId: activeRoom.id,
      x: event.clientX || rect.left,
      y: event.clientY || rect.bottom,
      userId: targetId,
      displayName,
    });
  }, [activeRoom?.id]);
  const openSenderMenu = useCallback((event: React.MouseEvent, message: Message) => {
    openMemberMenu(event, message.sender, resolveMemberLabel(message.sender, message.senderName));
  }, [openMemberMenu, resolveMemberLabel]);
  const closeMemberMenu = useCallback(() => {
    setMemberMenu((current) => current === memberMenu ? null : current);
  }, [memberMenu]);
  const [selectedThread, setSelectedThread] = useState<{
    roomId: string;
    thread: RoomThread;
    jumpEventId?: string;
    fromNotification?: boolean;
  } | null>(null);
  const [threadCounts, setThreadCounts] = useState<{
    roomId: string;
    ignoredUsers: ReadonlySet<string>;
    counts: Map<string, number>;
  } | null>(null);
  const project = useMessageProjection(threadRoomId);
  const activeThread = useMemo(() => {
    if (!selectedThread || selectedThread.roomId !== threadRoomId) return null;
    const { root, article } = selectedThread.thread;
    if ((article && root.sender !== rssProvider?.botUserId) || ignoredUsers.has(root.sender)) return null;
    const current = roomThreads.threads.get(root.eventId)?.root
      ?? messages.find(m => m.eventId === root.eventId) ?? project([root])[0];
    if (!current) return null;
    return {
      root: current,
      article: article ? rssArticleCandidate(current, rssProvider, rssSubscriptions) ?? undefined : undefined,
    };
  }, [selectedThread, threadRoomId, roomThreads, messages, project, rssProvider, rssSubscriptions, ignoredUsers]);
  const closeThread = useCallback(() => setSelectedThread(null), []);
  const openThread = useCallback((root: Message, article?: RssArticleCandidate, jumpEventId?: string, fromNotification = false) => {
    if (threadRoomId) setSelectedThread({ roomId: threadRoomId, thread: { root, article }, jumpEventId, fromNotification });
  }, [threadRoomId]);
  const [failedRoot, setFailedRoot] = useState<string | null>(null);
  const [openingRoot, setOpeningRoot] = useState<string | null>(null);
  const openUnreadThread = async () => {
    const id = [...unreadThreads].find(id => id !== failedRoot) ?? failedRoot;
    if (!threadRoomId || !id || openingRoot) return;
    const thread = roomThreads.threads.get(id);
    if (thread) {
      setFailedRoot(null);
      openThread(thread.root, thread.article);
      return;
    }
    // A busy room can push the original message and all its replies out of the window.
    setOpeningRoot(id);
    const root = await getRoomMessage({ roomId: threadRoomId, eventId: id }).catch(() => null);
    const article = root && rssArticleCandidate(root, rssProvider, rssSubscriptions);
    setOpeningRoot(null);
    if (root && !root.threadRootId && !ignoredUsers.has(root.sender)) {
      setFailedRoot(null);
      openThread(root, article ?? undefined);
    } else {
      setFailedRoot(id);
    }
  };
  const updateThreadCount = useCallback((eventId: string, count: number) => {
    if (!threadRoomId) return;
    setThreadCounts((previous) => {
      const counts = previous?.roomId === threadRoomId && previous.ignoredUsers === ignoredUsers
        ? previous.counts : undefined;
      if (counts?.get(eventId) === count) return previous;
      return { roomId: threadRoomId, ignoredUsers, counts: new Map(counts).set(eventId, count) };
    });
  }, [threadRoomId, ignoredUsers]);
  const replyCounts = useMemo(() => {
    if (threadCounts?.roomId !== threadRoomId || threadCounts.ignoredUsers !== ignoredUsers) return undefined;
    const counts = new Map<string, number>();
    for (const [id, count] of threadCounts.counts) {
      const thread = roomThreads.threads.get(id);
      const loadedCount = thread ? threadReplyCount(thread.root, roomThreads.replies.get(id) ?? []) : 0;
      counts.set(id, activeThread?.root.eventId === id ? count : Math.max(count, loadedCount));
    }
    return counts;
  }, [activeThread?.root.eventId, threadRoomId, roomThreads, threadCounts, ignoredUsers]);
  const [pinnedMenuOpen, setPinnedMenuOpen] = useState(false);
  const [searchRoom, setSearchRoom] = useState<string | null>(null);
  const searchButton = useRef<HTMLButtonElement>(null);
  const searching = !!activeRoom && searchRoom === activeRoom.id && roomVisible;
  const closeSearch = useCallback(() => {
    setSearchRoom(null);
    requestAnimationFrame(() => searchButton.current?.focus());
  }, []);
  useEffect(() => { setSearchRoom(null); }, [activeRoom?.id, roomVisible]);
  useEffect(() => {
    if (!activeRoom || !roomVisible || searching || isDraft) return;
    const open = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "f" || event.altKey
        || document.querySelector('[aria-modal="true"]')) return;
      event.preventDefault();
      setPinnedMenuOpen(false);
      setSearchRoom(activeRoom.id);
    };
    document.addEventListener("keydown", open);
    return () => document.removeEventListener("keydown", open);
  }, [activeRoom, roomVisible, searching, isDraft]);
  const [messageSenderProfileUserId, setMessageSenderProfileUserId] = useState<string | null>(null);
  const [recoveryOpen, setRecoveryOpen] = useState(false);
  const encryption = useEncryption();
  const unavailable = useUnavailableMessages(isDraft ? null : activeRoom?.id ?? null, userId, messages, isAtLatest, latestEventId);

  const containerRef = useRef<HTMLDivElement>(null);
  const messageListRef = useRef<MessageListHandle>(null);
  const threadSnapshotRef = useRef(roomThreads);
  threadSnapshotRef.current = roomThreads;
  const messagesSnapshotRef = useRef<Message[]>([]);
  messagesSnapshotRef.current = useMemo(
    () => {
      if (inHistory) return history.messages;
      return history.messages.length ? history.messages.concat(messages) : messages;
    },
    [inHistory, history.messages, messages],
  );
  const userMenuResize = useResizeHandle({
    width: userMenuWidth,
    onWidthChange: onUserMenuWidthChange,
    min: MIN_USER_MENU_WIDTH,
    max: () => Math.min(MAX_USER_MENU_WIDTH, (containerRef.current?.offsetWidth ?? 600) - 200),
    direction: -1,
  });

  useEffect(() => {
    if (isMobile) setShowUsers(false);
    else setShowUsers(true);
  }, [isMobile]);

  useEffect(() => {
    if (isMobile) setShowUsers(false);
  }, [activeRoom?.id, isMobile]);

  useEffect(() => {
    if (isDraft || !activeRoom) return;
    const unlisten = listen<TypingPayload>("typing", (event) => {
      if (event.payload.roomId === activeRoom.id) setTyping(event.payload);
    });

    setTyping(null);
    setLocalTyping(false);

    return () => {
      unlisten.then((fn) => fn());
    };
  }, [isDraft, activeRoom?.id, userId]);

  useEffect(() => {
    setEditingMessage(null);
    setReplyDraft(null);
    setRecoveryOpen(false);
    closeThread();
    setThreadCounts(null);
  }, [activeRoom?.id, closeThread, isDraft]);

  useEffect(() => {
    setMessageSenderProfileUserId(null);
    setMemberMenu(null);
  }, [activeRoom?.id, isDraft]);

  useEffect(() => {
    setReplyDraft((current) => current && ignoredUsers.has(current.sender) ? null : current);
  }, [ignoredUsers]);

  const handleRequestEdit = useCallback((msg: Message) => {
    setReplyDraft(null);
    setEditingMessage(msg);
  }, []);

  const handleRequestReply = useCallback((msg: Message) => {
    setEditingMessage(null);
    setReplyDraft(msg);
  }, []);

  // A search or pin can load a reply before its original message arrives.
  const [pendingThreadJump, setPendingThreadJump] = useState<{
    roomId: string; eventId: string; highlight: boolean; fromNotification: boolean;
  } | null>(null);
  const scrollToMessage = useCallback((eventId: string, highlight = false, fromNotification = false) => {
    const { threads, rootByReply, resolving } = threadSnapshotRef.current;
    const rootId = rootByReply.get(eventId);
    const thread = rootId ? threads.get(rootId) : undefined;
    if (!thread && resolving && threadRoomId && messagesSnapshotRef.current.some(
      m => m.eventId === eventId && m.threadRootId && !m.historyRoomId,
    )) {
      setPendingThreadJump({ roomId: threadRoomId, eventId, highlight, fromNotification });
      return;
    }
    setPendingThreadJump(null);
    if (thread) {
      messageListRef.current?.scrollToEventId(thread.root.eventId);
      openThread(thread.root, thread.article, eventId, fromNotification);
    } else {
      if (fromNotification) closeThread();
      messageListRef.current?.scrollToEventId(eventId, highlight, fromNotification);
    }
  }, [openThread, closeThread, threadRoomId]);

  useEffect(() => {
    if (!pendingThreadJump) return;
    if (pendingThreadJump.roomId !== threadRoomId) {
      setPendingThreadJump(null);
    } else if (!roomThreads.resolving || roomThreads.rootByReply.has(pendingThreadJump.eventId)) {
      scrollToMessage(pendingThreadJump.eventId, pendingThreadJump.highlight, pendingThreadJump.fromNotification);
    }
  }, [pendingThreadJump, threadRoomId, roomThreads, scrollToMessage]);

  const handleReplyPreviewClick = useCallback(
    (eventId: string, sourceRoomId?: string) => {
      if (isDraft || !activeRoom?.id) return;
      const inWindow = messagesSnapshotRef.current.some((m) => m.eventId === eventId);
      if (inWindow) {
        scrollToMessage(eventId, true);
        return;
      }
      void (async () => {
        try {
          if (sourceRoomId) await loadHistoryAround(sourceRoomId, eventId);
          else await loadMessagesAroundEvent(eventId);
        } finally {
          requestAnimationFrame(() => {
            requestAnimationFrame(() => {
              scrollToMessage(eventId, true);
            });
          });
        }
      })();
    },
    [isDraft, activeRoom?.id, loadMessagesAroundEvent, loadHistoryAround, scrollToMessage],
  );

  const handleCancelEdit = useCallback(() => {
    setEditingMessage(null);
  }, []);

  const clearReplyDraft = useCallback(() => setReplyDraft(null), []);

  const handleSelectPinnedMessage = useCallback(
    async (eventId: string) => {
      if (isDraft || !activeRoom) return;
      const inWindow = !inHistory && messages.some((m) => m.eventId === eventId);
      if (inWindow) {
        scrollToMessage(eventId);
        return;
      }
      await loadMessagesAroundEvent(eventId);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          scrollToMessage(eventId);
        });
      });
    },
    [isDraft, activeRoom, messages, inHistory, loadMessagesAroundEvent, scrollToMessage],
  );

  // Android / desktop notification tap: jump to the exact Matrix event when provided.
  const [loadedJumpContext, setLoadedJumpContext] = useState<typeof notificationJump>(null);
  const jumpInWindow = notificationJump && messagesSnapshotRef.current.some((m) => m.eventId === notificationJump.eventId);
  useEffect(() => {
    if (isDraft || !activeRoom || !notificationJump || !initialFetchFinished) return;
    if (notificationJump.roomId !== activeRoom.id && !activeRoom.historyRoomIds?.includes(notificationJump.roomId)) return;
    const { eventId } = notificationJump;
    if (jumpInWindow || loadedJumpContext === notificationJump) {
      scrollToMessage(eventId, true, notificationJump.fromNotification);
      onNotificationJumpConsumed?.();
      return;
    }
    const controller = new AbortController();
    const loading = notificationJump.roomId === activeRoom.id
      ? loadMessagesAroundEvent(eventId, controller.signal)
      : loadHistoryAround(notificationJump.roomId, eventId, controller.signal);
    void loading.then(() => {
      if (!controller.signal.aborted) setLoadedJumpContext(notificationJump);
    });
    return () => controller.abort();
  }, [isDraft, activeRoom?.id, activeRoom?.historyRoomIds, initialFetchFinished, notificationJump, jumpInWindow, loadedJumpContext, loadMessagesAroundEvent, loadHistoryAround, onNotificationJumpConsumed, scrollToMessage]);

  const handlePinnedStateChanged = useCallback(() => {
    void refreshPinned();
    void refresh();
  }, [refreshPinned, refresh]);

  const handleDraftDmFirstMessage = useCallback(
    async (newRoomId: string) => {
      await onDraftDmResolved?.(newRoomId);
    },
    [onDraftDmResolved],
  );

  const dmBannerStyle: CSSProperties = {
    padding: `${spacing.unit * 2}px ${spacing.unit * 4}px`,
    minHeight: spacing.headerHeight,
    borderBottom: `1px solid ${palette.border}`,
    display: "flex",
    alignItems: "center",
    gap: spacing.unit * 2,
    boxSizing: "border-box",
    minWidth: 0,
  };

  if (isDraft && draftDm) {
    const hint = draftDm.displayNameHint.trim() || draftDm.peerUserId;
    const title = draftPeerProfile.displayName?.trim() || hint;

    return (
      <div ref={containerRef} style={{
        flex: 1,
        minHeight: 0,
        display: "flex",
        flexDirection: "column",
        minWidth: 0,
        overflow: "hidden",
        height: isMobile ? "100%" : "100vh",
      }}>
        <div style={dmBannerStyle}>
          <button
            type="button"
            onClick={() => onCancelDraftDm?.()}
            title="Close"
            style={{
              background: "none",
              border: "none",
              cursor: "pointer",
              padding: spacing.unit,
              borderRadius: spacing.unit,
              display: "flex",
              alignItems: "center",
              flexShrink: 0,
              color: palette.textSecondary,
            }}
          >
            <ArrowLeft size={20} />
          </button>
          <UserAvatar
            userId={draftDm.peerUserId}
            displayName={title}
            avatarUrlHint={draftPeerProfile.avatarUrl}
            size={32}
          />
          <div style={{ flex: 1, minWidth: 0 }}>
            <div style={{
              fontWeight: typography.fontWeightBold,
              color: palette.textHeading,
              fontSize: typography.fontSizeBase,
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            }}>
              {title}
            </div>
            <div style={{
              fontSize: typography.fontSizeSmall,
              color: palette.textSecondary,
            }}>
              Direct message
            </div>
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: spacing.unit * 0.5, flexShrink: 0 }}>
            <RoomDownloadsButton roomId={`draft:${draftDm.peerUserId}`} />
            <DmCallButtons unavailable="Open a joined direct message to call" />
            <AppUpdateButton />
          </div>
        </div>

        <div style={{
          flex: 1,
          display: "flex",
          flexDirection: "column",
          minWidth: 0,
          minHeight: 0,
          backgroundColor: palette.bgPrimary,
        }}>
          <div style={{
            flex: 1,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            color: palette.textSecondary,
            fontSize: typography.fontSizeSmall,
            padding: spacing.unit * 4,
            textAlign: "center",
          }}>
            Your first message will start a conversation with {draftDm.peerUserId}.
          </div>

          <div style={{ position: "relative", flexShrink: 0, zIndex: 1 }}>
            <MessageInput
              key={`draft-${draftDm.peerUserId}`}
              onAutoFocus={onComposerAutoFocus}
              roomId=""
              roomName={title}
              draftDmPeerUserId={draftDm.peerUserId}
              onDraftDmFirstMessage={handleDraftDmFirstMessage}
              onMessageSent={() => {}}
              editingMessage={null}
              onCancelEdit={undefined}
              onLocalTypingActive={setLocalTyping}
            />
          </div>
        </div>
      </div>
    );
  }

  if (!activeRoom) return null;

  const isOneToOne = isOneToOneChatUi(activeRoom);
  const dmPeerUserId = isOneToOne ? activeRoom.dmPeerUserId : null;
  const isGroupChat = isDmChatUi(activeRoom) && !isOneToOne;
  const topic = activeRoom.topic?.trim();
  const encryptionLabel = activeRoom.isEncrypted === true
    ? (isOneToOne ? "Encrypted chat" : isGroupChat ? "Encrypted group chat" : "Encrypted room")
    : undefined;
  const caption = topic || encryptionLabel || (isOneToOne ? "Direct message" : isGroupChat ? "Group chat" : undefined);
  const RoomIcon = activeRoom.isRss ? Rss : Hash;
  const searchToggle = <button ref={searchButton} type="button" title="Search this room (Ctrl/Cmd+F)"
    aria-label="Search this room" onClick={() => { setPinnedMenuOpen(false); setSearchRoom(activeRoom.id); }}
    style={{ display: "flex", padding: spacing.unit, border: 0, background: "none", cursor: "pointer", color: palette.textSecondary }}>
    <Search size={20} />
  </button>;
  const roomHeading = (
    <div style={{ flex: 1, minWidth: 0, display: "flex", alignItems: "center", gap: spacing.unit * 2 }}>
      <RoomHeaderTitle
        name={isOneToOne ? effectiveDmTitle(activeRoom) : activeRoom.name}
        caption={caption}
        style={rssFeed ? { flex: "0 1 auto", maxWidth: "55%" } : undefined}
      />
      {unreadThreads.size > 0 && (
        <button type="button" className="inbox-icon" onClick={openUnreadThread}
          disabled={!!openingRoot || (!!rssRoomId && !rssProvider)}
          title={failedRoot && unreadThreads.has(failedRoot) ? "Couldn’t load that thread. Try again." : unreadLabel}
          aria-label={`Open next unread thread (${unreadLabel})`}
          style={{ display: "flex", alignItems: "center", gap: 4, flexShrink: 0, color: palette.accent,
            padding: spacing.unit, fontSize: typography.fontSizeSmall, fontWeight: 600 }}>
          <MessageSquare size={16} aria-hidden />
          {openingRoot ? "…" : isMobile ? unreadThreads.size : unreadLabel}
        </button>
      )}
      {rssFeed && (
        <>
          <span aria-hidden="true" style={{
            width: 4, height: 4, flexShrink: 0, borderRadius: "50%", background: palette.textSecondary,
          }} />
          <RssFeedStatusToggle feed={rssFeed} botUserId={rssBot} panelId={rssPanelId} buttonRef={rssButtonRef} />
        </>
      )}
    </div>
  );
  const userMenuPanelWidth = Math.min(
    userMenuWidth,
    Math.max(MIN_USER_MENU_WIDTH, Math.floor(window.innerWidth * 0.92))
  );

  return (
    <div ref={containerRef} style={{
      flex: 1,
      minHeight: 0,
      display: "flex",
      flexDirection: "column",
      height: isMobile ? "100%" : "100vh",
      minWidth: 0,
      overflow: "hidden",
    }}>
      {/* Channel header — 1:1 DM matches draft banner (no member list toggle) */}
      {searching ? (
        <RoomSearch key={`search-${activeRoom.id}`} room={activeRoom} userId={userId}
          loaded={initialFetchFinished ? messages : []} historyCursor={initialFetchFinished ? searchHistoryCursor : undefined}
          onClose={closeSearch} onSelect={id => {
            setSearchRoom(null);
            closeThread();
            handleReplyPreviewClick(id);
          }} />
      ) : isOneToOne ? (
        <div style={dmBannerStyle}>
          {isMobile && onOpenNavigation && (
            <NavBackButton onClick={onOpenNavigation} palette={palette} />
          )}
          <RoomHeaderIcon encryptionLabel={encryptionLabel} announceEncryption={Boolean(topic)} avatar>
            <UserAvatar
              userId={activeRoom.dmPeerUserId ?? activeRoom.id}
              displayName={effectiveDmTitle(activeRoom)}
              avatarUrlHint={activeRoom.isDirect ? activeRoom.avatarUrl : undefined}
              size={32}
            />
          </RoomHeaderIcon>
          {roomHeading}
          <div style={{ display: "flex", alignItems: "center", gap: spacing.unit * 0.5, flexShrink: 0 }}>
            {activeRoom.isEncrypted && activeRoom.dmPeerUserId && activeRoom.dmPeerUserId !== userId && (
              <PeerIdentityButton compact key={activeRoom.dmPeerUserId} roomId={activeRoom.id}
                accountId={userId} userId={activeRoom.dmPeerUserId} />
            )}
            {onCreateGroup && (
              <button className="inbox-icon" title="Create group chat" aria-label="Create group chat"
                style={{ color: palette.textSecondary, padding: spacing.unit }} onClick={onCreateGroup}>
                <UserPlus size={20} />
              </button>
            )}
            {searchToggle}
            <PinnedMessagesMenu
              roomId={activeRoom.id}
              open={pinnedMenuOpen}
              onOpenChange={setPinnedMenuOpen}
              onSelectEventId={handleSelectPinnedMessage}
            />
            <RoomDownloadsButton roomId={activeRoom.id} />
            {!callContent && <DmCallButtons onStartCall={onStartCall} unavailable={callUnavailable} />}
            <AppUpdateButton />
          </div>
        </div>
      ) : (
        <div style={{
          padding: `0 ${spacing.unit * 4}px`,
          height: spacing.headerHeight,
          borderBottom: `1px solid ${palette.border}`,
          display: "flex",
          alignItems: "center",
          gap: spacing.unit * 3,
          boxSizing: "border-box",
          minWidth: 0,
        }}>
          {isMobile && onOpenNavigation && (
            <NavBackButton onClick={onOpenNavigation} palette={palette} />
          )}
          <RoomHeaderIcon avatar={isGroupChat} encryptionLabel={encryptionLabel} announceEncryption={Boolean(topic)}>
            {isGroupChat ? <GroupAvatar room={activeRoom} /> : <RoomIcon size={20} color={palette.textSecondary} style={{ flexShrink: 0 }} />}
          </RoomHeaderIcon>
          {roomHeading}
          <div style={{
            display: "flex",
            alignItems: "center",
            gap: spacing.unit * 0.5,
            flexShrink: 0,
          }}>
            {announcements?.role && !activeRoom.upgradePending && (
              <AnnouncementButton key={activeRoom.id} roomId={activeRoom.id} roomName={activeRoom.name}
                access={announcements} onPosted={handlePinnedStateChanged} />
            )}
            {searchToggle}
            <PinnedMessagesMenu
              roomId={activeRoom.id}
              open={pinnedMenuOpen}
              onOpenChange={setPinnedMenuOpen}
              onSelectEventId={handleSelectPinnedMessage}
            />
            <button
              type="button"
              onClick={() => setShowUsers((prev) => !prev)}
              title="Toggle member list"
              style={{
                background: "none",
                border: "none",
                cursor: "pointer",
                padding: spacing.unit,
                borderRadius: spacing.unit,
                display: "flex",
                alignItems: "center",
                justifyContent: "center",
                flexShrink: 0,
              }}
            >
              <Users
                size={20}
                color={showUsers ? palette.textHeading : palette.textSecondary}
                strokeWidth={showUsers ? 2.5 : 2}
              />
            </button>
            <RoomDownloadsButton roomId={activeRoom.id} />
            {isGroupChat && !callContent && <DmCallButtons group onStartCall={onStartCall} unavailable={callUnavailable} />}
            <AppUpdateButton />
          </div>
        </div>
      )}

      {callContent}

      {/* Content area: messages + optional user menu */}
      <div style={{
        flex: 1,
        minHeight: 0,
        display: "flex",
        overflow: "hidden",
      }}>
        {/* Messages column */}
        <div style={{
          position: "relative",
          flex: 1,
          display: "flex",
          flexDirection: "column",
          minWidth: 0,
          minHeight: 0,
          backgroundColor: palette.bgPrimary,
        }}>
          {announcements && <ActiveServerNotices
            items={announcements.serverNotices.filter(item => !item.senderUserId || !ignoredUsers.has(item.senderUserId))}
            onSelect={handleSelectPinnedMessage} />}
          {activeRoom.isEncrypted && <RoomIdentityWarnings key={activeRoom.id} roomId={activeRoom.id} accountId={userId} />}
          {unavailable.hasUnavailable && !unavailable.warningIgnored && !initialLoading && <UnavailableMessagesNotice
            acknowledged={unavailable.acknowledged} busy={unavailable.busy} error={unavailable.error} isAtLatest={isAtLatest}
            canClear={unavailable.canClear}
            onClear={() => { void unavailable.clearNotification(); }}
            onRecover={() => { setRecoveryOpen(true); void encryption.refresh(); }}
            onIgnore={unavailable.ignoreWarning}
            onJumpToRecent={() => { void jumpToRecent(); }}
          />}
          {rssFeed && <RssFeedStatusPanel feed={rssFeed} id={rssPanelId} onHide={() => {
            rssFeed.setExpanded(false);
            rssButtonRef.current?.focus();
          }} />}
          {activeRoom.upgradePending && (
            <div style={{ padding: spacing.unit * 2, borderBottom: `1px solid ${palette.border}` }}>
              This room was upgraded.{" "}
              <button type="button" disabled={retryingUpgrade} onClick={() => void retryUpgrade()}>
                {retryingUpgrade ? "Joining…" : "Open replacement"}
              </button>
              {upgradeResult?.roomId === activeRoom.id && <div role="status">{upgradeResult.message}</div>}
            </div>
          )}
          <RoomMediaScope
            roomId={activeRoom.id}
            joinRule={activeRoom.joinRule}
            isEncrypted={activeRoom.isEncrypted}
            getRoom={activeRoom.historyRoomIds?.length ? getRoom : undefined}
          >
          <MessageList
            ref={messageListRef}
            messages={timeline}
            threads={roomThreads.threads}
            isRssRoom={!!rssRoomId}
            threadReplies={roomThreads.replies}
            replyCounts={replyCounts}
            activeThreadId={activeThread?.root.eventId}
            onOpenThread={openThread}
            loadingOlder={loadingOlder || history.loading}
            initialLoading={initialLoading}
            hasOlder={(!inHistory && hasOlder) || history.hasOlder}
            historyError={history.error}
            hasUpgradeHistory={!!activeRoom.historyRoomIds?.length}
            isAtLatest={isAtLatest}
            latestEventId={latestEventId}
            latestPageRequestedAt={latestPageRequestedAt}
            automaticReadBlocked={!initialFetchFinished || !hasConfirmedTimeline || unavailable.blocked || !roomVisible || !!notificationJump || !!activeThread || roomThreads.resolving}
            privateReadOnly={unavailable.privateOnly}
            acknowledgedThrough={unavailable.acknowledgedThrough}
            onLoadOlder={!inHistory && hasOlder ? loadOlder : history.loadOlder}
            onLoadNewer={inHistory ? history.loadNewer : loadNewer}
            pendingRecentCount={pendingRecentCount}
            showJumpToRecent={inHistory || showJumpToRecent}
            onJumpToRecent={jumpToRecent}
            roomId={activeRoom.id}
            userId={userId}
            dmPeerUserId={dmPeerUserId}
            redactionPolicy={redactionPolicy}
            onRequestEdit={handleRequestEdit}
            onRequestReply={handleRequestReply}
            onReplyPreviewClick={handleReplyPreviewClick}
            allowReply={!activeRoom.upgradePending && canSendMessages === true}
            onMessagesMutated={refresh}
            onMessageRemoved={removeMessageById}
            canPinMessages={canPinMessages === true}
            pinnedEventIds={pinnedEventIds}
            onPinnedStateChanged={handlePinnedStateChanged}
            onOpenSenderProfile={setMessageSenderProfileUserId}
            onSenderContextMenu={openSenderMenu}
          />
          <div
            style={{
              position: "relative",
              flexShrink: 0,
              zIndex: 1,
              minWidth: 0,
            }}
          >
            <TypingIndicator
              names={typingNames}
              localTyping={localTyping}
            />
            <MessageInput
              key={activeRoom.id}
              onAutoFocus={onComposerAutoFocus}
              roomId={activeRoom.id}
              roomName={activeRoom.name}
              expectedDmPeerUserId={expectedDmPeerUserId}
              allowWindowFileDrop={!activeThread}
              composerPermission={
                activeRoom.upgradePending
                  ? "forbidden"
                  : canSendMessages === null
                  ? "loading"
                  : canSendMessages
                    ? "allowed"
                    : "forbidden"
              }
              onMessageSent={refresh}
              replyDraft={replyDraft && !ignoredUsers.has(replyDraft.sender) ? replyDraft : null}
              onCancelReply={clearReplyDraft}
              editingMessage={editingMessage}
              onCancelEdit={handleCancelEdit}
              onLocalTypingActive={setLocalTyping}
              selfUserId={userId}
              selfDisplayName={selfProfile.displayName}
              selfAvatarUrl={selfProfile.avatarUrl}
              fileSendBridge={fileSendBridge}
            />
          </div>
          {activeThread && (
            <ThreadDrawer
              key={activeThread.root.eventId}
              thread={activeThread}
              dmPeerUserId={dmPeerUserId}
              roomId={activeRoom.id}
              roomName={activeRoom.name}
              expectedDmPeerUserId={expectedDmPeerUserId}
              userId={userId}
              userName={selfProfile.displayName}
              userAvatar={selfProfile.avatarUrl}
              windowReplies={roomThreads.replies.get(activeThread.root.eventId) ?? NO_THREAD_REPLIES}
              composerPermission={
                activeRoom.upgradePending ? "forbidden" : canSendMessages === null
                  ? "loading"
                  : canSendMessages ? "allowed" : "forbidden"
              }
              fileSendBridge={fileSendBridge}
              redactionPolicy={redactionPolicy}
              onClose={closeThread}
              onCountChange={updateThreadCount}
              onOpenSenderProfile={setMessageSenderProfileUserId}
              onSenderContextMenu={openSenderMenu}
              onRoomMessagesMutated={refresh}
              onRoomMessageRemoved={removeMessageById}
              jumpEventId={selectedThread?.jumpEventId}
              fromNotification={selectedThread?.fromNotification}
              allowNotificationReceipt={roomVisible && !unavailable.blocked}
              privateReadOnly={unavailable.privateOnly}
            />
          )}
          </RoomMediaScope>
        </div>

        {/* User menu: inline on desktop, right drawer on mobile */}
        {!isMobile && showUsers && !isOneToOne && (
          <div style={{
            position: "relative",
            flexShrink: 0,
            zIndex: 1,
            alignSelf: "stretch",
            minHeight: 0,
            height: "100%",
          }}>
            <UserMenu
              width={userMenuWidth}
              roomId={activeRoom.id}
              userId={userId}
              onMemberContextMenu={openMemberMenu}
              onOpenProfile={setMessageSenderProfileUserId}
            />
            <div
              onMouseDown={userMenuResize.onMouseDown}
              onDoubleClick={() => onUserMenuWidthChange(spacing.userMenuWidth)}
              onMouseEnter={() => userMenuResize.setIsHovered(true)}
              onMouseLeave={() => userMenuResize.setIsHovered(false)}
              style={{
                position: "absolute",
                top: 0,
                bottom: 0,
                left: -(USER_MENU_RESIZE_HANDLE / 2),
                width: USER_MENU_RESIZE_HANDLE,
                cursor: "col-resize",
                backgroundColor: userMenuResize.isHovered ? palette.border : "transparent",
                transition: "background-color 0.15s",
                zIndex: 2,
              }}
              title="Drag to resize, double-click to reset"
            />
          </div>
        )}
      </div>

      {isMobile && !isOneToOne && (
        <SideDrawer
          open={showUsers}
          onClose={() => setShowUsers(false)}
          side="right"
          widthPx={userMenuPanelWidth}
        >
          <UserMenu
            width={userMenuPanelWidth}
            roomId={activeRoom.id}
            userId={userId}
            onMemberContextMenu={openMemberMenu}
            onOpenProfile={setMessageSenderProfileUserId}
          />
        </SideDrawer>
      )}

      {recoveryOpen && <Dialog aria-labelledby="chat-recovery-title"
        onClose={() => { if (!encryption.busy) { setRecoveryOpen(false); void refresh(); } }} style={{ width: 480, padding: 24 }}>
        <h2 id="chat-recovery-title" style={{ margin: "0 0 16px", fontSize: typography.fontSizeLarge }}>Recover encrypted messages</h2>
        <EncryptionSettingsPanel compact />
        <button type="button" disabled={!!encryption.busy} onClick={() => { setRecoveryOpen(false); void refresh(); }}
          style={{ marginTop: 16, padding: "8px 12px", borderRadius: 8, border: `1px solid ${palette.border}`,
            background: palette.bgTertiary, color: palette.textPrimary, font: "inherit", cursor: "pointer" }}>Close</button>
      </Dialog>}

      {messageSenderProfileUserId && (
        <UserProfileDialog
          roomId={activeRoom.id}
          userId={messageSenderProfileUserId}
          currentUserId={userId}
          onClose={() => setMessageSenderProfileUserId(null)}
          onStartDirectMessage={onStartDirectMessage}
          onOpenActions={isMobile ? openMemberMenu : undefined}
        />
      )}
      <RoomMemberContextMenu
        key={activeRoom.id}
        onCallMember={onCallMember}
        target={memberMenu?.roomId === activeRoom.id ? memberMenu : null}
        roomId={activeRoom.id}
        roomName={activeRoom.name}
        currentUserId={userId}
        moderationSpaceRootId={moderationSpaceRootId}
        moderationSpaceName={moderationSpaceName}
        onClose={closeMemberMenu}
        onOpenProfile={setMessageSenderProfileUserId}
        onStartDirectMessage={onStartDirectMessage}
      />
    </div>
  );
}
