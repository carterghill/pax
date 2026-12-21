import {
  useState,
  useRef,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
} from "react";

import type { Message } from "../types/matrix";
import { useTheme } from "../theme/ThemeContext";
import { paletteComposerOuterBorderStyle } from "../theme/paletteBorder";
import { EMOJI_ONLY_DISPLAY_SCALE, isOnlyEmojisAndWhitespace } from "../utils/emojifyTwemoji";
import { hrefLooksLikeDirectImageUrl } from "../utils/directImageUrl";
import {
  fillComposerEditorForEdit,
  getEditorPlainText,
  insertPlainTextAtSelection,
  insertImageAtSelection,
  syncComposerHeightAfterImages,
} from "../utils/composerEditorDom";
import { MODAL_LAYER_Z } from "./ModalLayer";
import { useComposerFileUpload } from "../features/chat/composer/useComposerFileUpload";
import type { MessageThreadTarget } from "../features/chat/api";
import { getClipboardImageFile } from "../features/chat/composer/clipboardImage";
import { useComposerTypingNotice } from "../features/chat/composer/useComposerTypingNotice";
import { useComposerMentions } from "../features/chat/composer/useComposerMentions";
import {
  useComposerSubmit,
  type EditingMessageRef,
  type MessageFileSendBridge,
  type SentThreadReply,
} from "../features/chat/composer/useComposerSubmit";
import { useComposerFormatting } from "../features/chat/composer/useComposerFormatting";
import { useComposerPicker } from "../features/chat/composer/useComposerPicker";
import ComposerContextBar from "../features/chat/composer/ComposerContextBar";
import ComposerFormattingToolbar from "../features/chat/composer/ComposerFormattingToolbar";
import ComposerMediaPickerPopover from "../features/chat/composer/ComposerMediaPickerPopover";
import MentionAutocompleteMenu from "../features/chat/composer/MentionAutocompleteMenu";
import ComposerInputRow from "../features/chat/composer/ComposerInputRow";
import ComposerFileDrop from "../features/chat/composer/ComposerFileDrop";
import ComposerAudioRecordingBar from "../features/chat/composer/ComposerAudioRecordingBar";
import { useComposerAudioRecording } from "../features/chat/composer/useComposerAudioRecording";
import ComposerCameraDialog from "../features/chat/composer/ComposerCameraDialog";

export type ComposerPermission = "loading" | "allowed" | "forbidden";
export type { EditingMessageRef, MessageFileSendBridge };

interface MessageInputProps {
  roomId: string;
  roomName: string;
  /** Requests focus once the editor is writable. Called when the request is fulfilled. */
  onAutoFocus?: () => void;
  onMessageSent: (reply?: SentThreadReply) => void;
  onSendError?: (error: string | null) => void;
  thread?: MessageThreadTarget;
  allowWindowFileDrop?: boolean;
  /** When set, the next text send is a Matrix rich reply to this message. */
  replyDraft?: Message | null;
  onCancelReply?: () => void;
  editingMessage?: EditingMessageRef | null;
  onCancelEdit?: () => void;
  /** Fires when this client starts/stops sending typing notices (Matrix sync usually omits self). */
  onLocalTypingActive?: (active: boolean) => void;
  /** When set, first text send creates the DM room then delivers the message (no room until send). */
  draftDmPeerUserId?: string | null;
  expectedDmPeerUserId?: string;
  onDraftDmFirstMessage?: (roomId: string) => void | Promise<void>;
  /** Read-only channel / power levels: disables the composer until allowed. */
  composerPermission?: ComposerPermission;
  /** Local Matrix user id (for optimistic file message rows). */
  selfUserId?: string;
  selfDisplayName?: string | null;
  selfAvatarUrl?: string | null;
  fileSendBridge?: MessageFileSendBridge | null;
}

/** Below `MODAL_LAYER_Z` so emoji/GIF popovers stay under full-screen modals. */
const COMPOSER_POPOVER_Z = MODAL_LAYER_Z - 1000;

function usesNativeCameraPicker() {
  return /Android|iPhone|iPad|iPod/.test(navigator.userAgent)
    || (navigator.userAgent.includes("Macintosh") && navigator.maxTouchPoints > 1);
}

export default function MessageInput({
  roomId,
  roomName,
  onAutoFocus,
  onMessageSent,
  onSendError,
  thread,
  allowWindowFileDrop = false,
  replyDraft = null,
  onCancelReply,
  editingMessage = null,
  onCancelEdit,
  onLocalTypingActive,
  draftDmPeerUserId = null,
  expectedDmPeerUserId,
  onDraftDmFirstMessage,
  composerPermission = "allowed",
  selfUserId = "",
  selfDisplayName = null,
  selfAvatarUrl = null,
  fileSendBridge = null,
}: MessageInputProps) {
  const interactionLocked =
    !draftDmPeerUserId &&
    (composerPermission === "loading" || composerPermission === "forbidden");
  const interactionLockedRef = useRef(interactionLocked);
  interactionLockedRef.current = interactionLocked;

  const editingMessageRef = useRef(editingMessage);
  const onCancelEditRef = useRef(onCancelEdit);
  editingMessageRef.current = editingMessage;
  onCancelEditRef.current = onCancelEdit;

  useEffect(() => {
    if (editingMessage) onCancelReply?.();
  }, [editingMessage, onCancelReply]);

  const [plainText, setPlainText] = useState("");
  /** True when the editor contains an embedded image (GIF, pasted image). Plain text alone is tracked in `plainText`. */
  const [hasComposerMedia, setHasComposerMedia] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const editorRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const editor = editorRef.current;
    if (!onAutoFocus || interactionLocked || !editor) return;
    editor.focus({ preventScroll: true });
    const selection = window.getSelection();
    if (selection && !editor.contains(selection.anchorNode)) {
      selection.collapse(editor, editor.childNodes.length);
    }
    onAutoFocus();
  }, [interactionLocked, onAutoFocus]);

  const rootRef = useRef<HTMLDivElement>(null);
  const { palette, typography, spacing, resolvedColorScheme } = useTheme();
  const composerScope = JSON.stringify([selfUserId, roomId, thread?.rootEventId]);

  const {
    fileInputRef,
    pendingFile,
    pendingFileRef,
    preparationRef,
    setPendingFile,
    attachFile,
    attachRecording,
    handleFileSelected,
    clearPendingFile,
  } = useComposerFileUpload({ roomId, scope: composerScope, interactionLocked, fileSendBridge });
  const recordingEnabled = !!roomId && !!fileSendBridge && !draftDmPeerUserId && !interactionLocked && !editingMessage;
  const audioRecording = useComposerAudioRecording({
    scope: composerScope,
    enabled: recordingEnabled,
    onRecorded: attachRecording,
  });
  const recordingActive = audioRecording.phase != null;
  const cameraPickerRef = useRef<HTMLInputElement>(null);
  const [cameraSession, setCameraSession] = useState<{ scope: string; photo: File | null } | null>(null);
  const nativeCamera = usesNativeCameraPicker();
  const cameraEnabled = recordingEnabled && !recordingActive && !pendingFile && !sending;
  const cameraActive = cameraEnabled && cameraSession?.scope === composerScope;
  const uploadDisabled = !!pendingFile || !!draftDmPeerUserId || interactionLocked || recordingActive;

  useEffect(() => {
    if (!cameraActive) setCameraSession(null);
  }, [cameraActive]);

  function openCamera() {
    if (nativeCamera) cameraPickerRef.current?.click();
    else setCameraSession({ scope: composerScope, photo: null });
  }

  const { clearTypingTimeout, handleComposerActivity, sendTyping } = useComposerTypingNotice({
    roomId,
    draftDmPeerUserId,
    interactionLocked,
    editing: editingMessage != null,
    composerPermission,
    enabled: !thread,
    onLocalTypingActive,
  });

  const {
    formatOpen,
    setFormatOpen,
    activeFormats,
    refreshFormats,
    formatGroups,
  } = useComposerFormatting({ editorRef });

  const emojiOnlyComposer = useMemo(() => isOnlyEmojisAndWhitespace(plainText), [plainText]);

  const composerImgStyle = useMemo(
    () => ({ borderRadius: spacing.unit, maxWidth: "100%" }),
    [spacing.unit],
  );

  const COMPOSER_MAX_AUTO_LINES = 6;
  const composerMaxHeightPx = useMemo(() => {
    const fontSize = emojiOnlyComposer
      ? typography.fontSizeBase * EMOJI_ONLY_DISPLAY_SCALE
      : typography.fontSizeBase;
    const linePx = fontSize * typography.lineHeight;
    const padV = spacing.unit * 3 * 2;
    return Math.ceil(padV + COMPOSER_MAX_AUTO_LINES * linePx);
  }, [emojiOnlyComposer, typography.fontSizeBase, typography.lineHeight, spacing.unit]);

  // ─── Height sync ──────────────────────────────────────────────────────────

  const syncHeight = useCallback(() => {
    const el = editorRef.current;
    if (!el) return;
    el.style.height = "auto";
    const sh = el.scrollHeight;
    const capped = Math.min(sh, composerMaxHeightPx);
    el.style.height = `${capped}px`;
    el.style.overflowY = sh > composerMaxHeightPx ? "auto" : "hidden";
  }, [composerMaxHeightPx]);

  /** Sync React state and height from the live editor DOM (needed after GIF/image insert when synthetic `input` may not run). */
  const refreshComposerDomState = useCallback(() => {
    const el = editorRef.current;
    if (!el) return;
    const text = getEditorPlainText(el);
    const media = el.querySelector("img") != null;
    setPlainText(text);
    setHasComposerMedia(media);
    syncHeight();
  }, [syncHeight]);

  const {
    pickerOpen,
    setPickerOpen,
    pickerTab,
    setPickerTab,
    popoverPos,
    pickerAnchorRef,
    emojiPickerMountRef,
    giphyApiKey,
    handlePickerToggle,
    handleGifSelect,
  } = useComposerPicker({
    editorRef,
    rootRef,
    interactionLockedRef,
    composerImgStyle,
    refreshComposerDomState,
    syncHeight,
    resolvedColorScheme,
    spacingUnit: spacing.unit,
  });

  const {
    mentionMenuProps,
    resolveMemberLabel,
    getComposerMentionDisplayName,
    makeComposerMentionSpan,
    handleComposerInputMentions,
    handleMentionKeyDown,
  } = useComposerMentions({
    roomId,
    selfUserId,
    editorRef,
    palette,
    typography,
    refreshComposerDomState,
  });

  useLayoutEffect(syncHeight, [syncHeight]);

  useEffect(() => {
    document.execCommand("defaultParagraphSeparator", false, "div");
  }, []);

  // ─── Editor input handler ─────────────────────────────────────────────────

  function handleEditorInput() {
    if (interactionLocked) return;
    const el = editorRef.current;
    if (!el) return;
    handleComposerInputMentions();
    const text = getEditorPlainText(el);
    const media = el.querySelector("img") != null;
    setPlainText(text);
    setHasComposerMedia(media);
    syncHeight();

    handleComposerActivity({ text, hasMedia: media });
  }

  const handleEditorPaste = useCallback(
    (e: React.ClipboardEvent<HTMLDivElement>) => {
      if (interactionLocked) {
        e.preventDefault();
        return;
      }
      e.preventDefault();
      const image = getClipboardImageFile(e.clipboardData);
      if (image) {
        if (!draftDmPeerUserId && !editingMessage && !recordingActive && !cameraActive) void attachFile(image);
        return;
      }
      const text = e.clipboardData.getData("text/plain");
      const el = editorRef.current;
      if (!el) return;
      const trimmed = text.trim();
      if (hrefLooksLikeDirectImageUrl(trimmed)) {
        insertImageAtSelection(el, trimmed, composerImgStyle, () => syncHeight());
      } else {
        insertPlainTextAtSelection(el, text);
      }
      refreshComposerDomState();
    },
    [attachFile, cameraActive, composerImgStyle, draftDmPeerUserId, editingMessage, interactionLocked, recordingActive, refreshComposerDomState, syncHeight],
  );

  // ─── Edit message loading ─────────────────────────────────────────────────

  useEffect(() => {
    if (!editingMessage) return;
    const el = editorRef.current;
    if (!el) return;
    fillComposerEditorForEdit(el, editingMessage, composerImgStyle, {
      getDisplayName: getComposerMentionDisplayName,
      makeSpan: makeComposerMentionSpan,
    });
    const text = getEditorPlainText(el);
    const media = el.querySelector("img") != null;
    setPlainText(text);
    setHasComposerMedia(media);
    syncHeight();
    syncComposerHeightAfterImages(el, syncHeight);
    requestAnimationFrame(() => {
      el.focus();
      const sel = window.getSelection();
      if (sel) {
        sel.selectAllChildren(el);
        sel.collapseToEnd();
      }
    });
  }, [
    editingMessage,
    composerImgStyle,
    getComposerMentionDisplayName,
    makeComposerMentionSpan,
    syncHeight,
  ]);

  // ─── Send / key handling ──────────────────────────────────────────────────

  const { handleSend, handleStickerSelect } = useComposerSubmit({
    roomId,
    interactionLocked: interactionLocked || recordingActive || cameraActive,
    sending,
    setSending,
    editorRef,
    pendingFile,
    pendingFileRef,
    preparationRef,
    setPendingFile,
    fileSendBridge,
    selfUserId,
    resolveMemberLabel,
    selfDisplayName,
    selfAvatarUrl,
    draftDmPeerUserId,
    expectedDmPeerUserId,
    onDraftDmFirstMessage,
    replyDraft,
    onCancelReply,
    editingMessage,
    onCancelEdit,
    thread,
    onMessageSent,
    onSendError: onSendError ?? setSendError,
    setPlainText,
    setHasComposerMedia,
    setPickerOpen,
    sendTyping,
    clearTypingTimeout,
    refreshFormats,
    syncHeight,
  });

  function cancelEdit() {
    const el = editorRef.current;
    if (el) el.innerHTML = "";
    refreshComposerDomState();
    onCancelEdit?.();
  }

  function handleKeyDown(e: React.KeyboardEvent) {
    if (interactionLocked) return;
    if (handleMentionKeyDown(e)) return;

    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      handleSend();
      return;
    }
    if (e.key === "Escape") {
      if (pickerOpen) {
        e.preventDefault();
        setPickerOpen(false);
        return;
      }
      if (formatOpen) {
        e.preventDefault();
        setFormatOpen(false);
        return;
      }
      if (replyDraft && onCancelReply) {
        e.preventDefault();
        onCancelReply();
        return;
      }
      if (editingMessage && onCancelEdit) {
        e.preventDefault();
        cancelEdit();
      }
    }
  }

  useEffect(() => {
    if (composerPermission !== "loading") return;
    setPickerOpen(false);
    setFormatOpen(false);
  }, [composerPermission, setPickerOpen, setFormatOpen]);

  useEffect(() => {
    if (draftDmPeerUserId) return;
    if (composerPermission !== "forbidden") return;

    setPickerOpen(false);
    setFormatOpen(false);
    clearPendingFile();

    const el = editorRef.current;
    if (el) {
      el.innerHTML = "";
      setPlainText("");
      setHasComposerMedia(false);
    }
    syncHeight();
    if (editingMessageRef.current && onCancelEditRef.current) {
      onCancelEditRef.current();
    }
  }, [composerPermission, draftDmPeerUserId, setPickerOpen, setFormatOpen, clearPendingFile, syncHeight]);

  // ─── Layout constants ─────────────────────────────────────────────────────

  const formatBtnGap = spacing.unit * 0.75;
  const groupGap = spacing.unit * 1.5;
  const inputToolIconSize = 20;
  const inputToolBtnSize = inputToolIconSize + spacing.unit * 3;
  const inputToolBtnRadius = Math.max(3, spacing.unit * 0.55);
  const hoverToolBtn = (e: React.MouseEvent<HTMLButtonElement>, active: boolean, enter: boolean) => {
    if (active) return;
    e.currentTarget.style.backgroundColor = enter ? palette.bgHover : "transparent";
    e.currentTarget.style.color = enter ? palette.textPrimary : palette.textSecondary;
  };
  const canSend =
    !interactionLocked &&
    !recordingActive &&
    !cameraActive &&
    (plainText.trim().length > 0 || hasComposerMedia || !!pendingFile) &&
    !sending &&
    pendingFile?.phase !== "error";

  const defaultPlaceholder = editingMessage
    ? "Edit message"
    : thread ? "Reply in thread…" : `Message #${roomName}`;
  const placeholderText = interactionLocked
    ? composerPermission === "loading"
      ? "Loading…"
      : "You don't have permission to send messages in this channel."
    : defaultPlaceholder;

  // ─── Render ───────────────────────────────────────────────────────────────

  const composerOuterBorder = paletteComposerOuterBorderStyle(palette);

  return (
    <>
      {sendError && (
        <div role="alert" style={{
          padding: `0 ${spacing.unit * 3}px ${spacing.unit * 2}px`,
          color: palette.textPrimary,
          fontSize: typography.fontSizeSmall,
          overflowWrap: "anywhere",
        }}>
          {sendError}
        </div>
      )}
      {allowWindowFileDrop && roomId && (
        <ComposerFileDrop onFile={uploadDisabled || cameraActive ? undefined : attachFile} />
      )}
      {nativeCamera && (
        <input
          key={composerScope}
          ref={cameraPickerRef}
          type="file"
          accept="image/*"
          capture="environment"
          hidden
          onChange={(event) => {
            const photo = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (photo && cameraEnabled) setCameraSession({ scope: composerScope, photo });
          }}
        />
      )}
      {cameraActive && (
        <ComposerCameraDialog
          nativePhoto={cameraSession.photo}
          onRetryNative={nativeCamera ? openCamera : undefined}
          onClose={() => setCameraSession(null)}
          onAccept={(photo) => {
            void attachFile(photo);
            setCameraSession(null);
          }}
        />
      )}
      <style>{`
        [data-pax-composer] strong, [data-pax-composer] b { font-weight: bold; }
        [data-pax-composer] em, [data-pax-composer] i { font-style: italic; }
        [data-pax-composer] del, [data-pax-composer] s, [data-pax-composer] strike { text-decoration: line-through; }
        [data-pax-composer] code:not(pre code) {
          background: ${palette.bgHover};
          padding: 0.1em 0.35em;
          border-radius: 3px;
          font-family: 'Consolas', 'Courier New', monospace;
          font-size: 0.9em;
        }
        [data-pax-composer] pre {
          background: ${palette.bgHover};
          padding: ${spacing.unit * 2}px;
          border-radius: ${spacing.unit}px;
          font-family: 'Consolas', 'Courier New', monospace;
          font-size: 0.9em;
          white-space: pre-wrap;
          word-break: normal;
          overflow-wrap: anywhere;
          margin: ${spacing.unit}px 0;
        }
        [data-pax-composer] a {
          color: #5b9bd5;
          text-decoration: underline;
        }
        [data-pax-composer] blockquote {
          border-left: 3px solid ${palette.border};
          padding-left: ${spacing.unit * 2}px;
          margin: ${spacing.unit}px 0;
          color: ${palette.textSecondary};
        }
        [data-pax-composer] h1 { font-size: 1.4em; font-weight: bold; margin: 0; }
        [data-pax-composer] h2 { font-size: 1.2em; font-weight: bold; margin: 0; }
        [data-pax-composer] hr { border: none; border-top: 1px solid ${palette.border}; margin: ${spacing.unit}px 0; }
        [data-pax-composer] ul, [data-pax-composer] ol { margin: 0; padding-left: ${spacing.unit * 5}px; }
        /* Single block wrapper (incl. empty div+br); UA margin can inflate scrollHeight and show a bogus scrollbar. */
        [data-pax-composer] > div:only-child { margin: 0; }
        [data-pax-composer-root] button:disabled { cursor: default !important; }
        [data-pax-composer-root] [data-pax-composer][contenteditable="false"] { cursor: default !important; }
        [data-pax-composer] span[data-pax-mention-user-id]:hover {
          background-color: ${palette.accent}38 !important;
        }
      `}</style>

      <div
        ref={rootRef}
        data-pax-composer-root
        style={{ padding: `0 ${spacing.unit * 3}px ${spacing.unit * 3}px`, position: "relative" }}
      >

      <MentionAutocompleteMenu
        {...mentionMenuProps}
        palette={palette}
        typography={typography}
        spacing={spacing}
        resolvedColorScheme={resolvedColorScheme}
        zIndex={COMPOSER_POPOVER_Z}
      />

      <div
        style={{
          backgroundColor: palette.bgActive,
          borderRadius: spacing.unit * 1.5,
          display: "flex",
          flexDirection: "column",
          minWidth: 0,
          ...(composerOuterBorder ? { border: composerOuterBorder } : {}),
        }}
      >
        <ComposerContextBar
          replyDraft={replyDraft}
          resolveMemberLabel={resolveMemberLabel}
          showReply={!!replyDraft && !!onCancelReply && !editingMessage}
          onCancelEdit={thread && editingMessage && onCancelEdit ? cancelEdit : undefined}
          pendingFile={pendingFile}
          palette={palette}
          typography={typography}
          spacing={spacing}
          onCancelReply={onCancelReply}
          onClearPendingFile={clearPendingFile}
        />
        <ComposerAudioRecordingBar {...audioRecording} />
        <ComposerInputRow
          fileInputRef={fileInputRef}
          editorRef={editorRef}
          pickerAnchorRef={pickerAnchorRef}
          pendingFile={pendingFile}
          draftDmPeerUserId={draftDmPeerUserId}
          uploadDisabled={uploadDisabled}
          canRecordAudio={recordingEnabled}
          interactionLocked={interactionLocked}
          plainText={plainText}
          hasComposerMedia={hasComposerMedia}
          emojiOnlyComposer={emojiOnlyComposer}
          placeholderText={placeholderText}
          composerMaxHeightPx={composerMaxHeightPx}
          pickerOpen={pickerOpen}
          formatOpen={formatOpen}
          canSend={canSend}
          editingMessage={editingMessage}
          palette={palette}
          typography={typography}
          spacing={spacing}
          inputToolBtnSize={inputToolBtnSize}
          inputToolBtnRadius={inputToolBtnRadius}
          inputToolIconSize={inputToolIconSize}
          onFileSelected={handleFileSelected}
          onRecordAudio={() => void audioRecording.start()}
          onCamera={cameraEnabled ? openCamera : undefined}
          onEditorInput={handleEditorInput}
          onEditorKeyDown={handleKeyDown}
          onEditorPaste={handleEditorPaste}
          onPickerToggle={handlePickerToggle}
          onFormatToggle={() => setFormatOpen((open) => !open)}
          onSend={() => void handleSend()}
          onHoverToolButton={hoverToolBtn}
        />

        <ComposerFormattingToolbar
          formatOpen={formatOpen}
          formatGroups={formatGroups}
          activeFormats={activeFormats}
          palette={palette}
          spacing={spacing}
          formatBtnGap={formatBtnGap}
          groupGap={groupGap}
          inputToolBtnSize={inputToolBtnSize}
          inputToolBtnRadius={inputToolBtnRadius}
          inputToolIconSize={inputToolIconSize}
        />
      </div>
    </div>
      <ComposerMediaPickerPopover
        open={pickerOpen}
        popoverPos={popoverPos}
        pickerTab={pickerTab}
        emojiPickerMountRef={emojiPickerMountRef}
        giphyApiKey={giphyApiKey}
        palette={palette}
        typography={typography}
        spacing={spacing}
        resolvedColorScheme={resolvedColorScheme}
        zIndex={COMPOSER_POPOVER_Z}
        onPickerTabChange={setPickerTab}
        onGifSelect={handleGifSelect}
        stickerRoomId={draftDmPeerUserId ? null : roomId}
        stickerDisabled={!!editingMessage || sending || interactionLocked || recordingActive || cameraActive}
        onStickerSelect={handleStickerSelect}
      />
    </>
  );
}
