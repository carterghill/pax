import { useEffect, useRef, useState, type ReactNode } from "react";
import { Eye, EyeOff, LockKeyhole, Megaphone, Server, Video } from "lucide-react";
import { roomAnnouncementRole, type AnnouncementRole } from "../api";
import type { Message } from "../../../types/matrix";
import type { useTheme } from "../../../theme/ThemeContext";
import type { MediaViewerOpenPayload } from "../../../components/MediaViewerModal";
import { HistoryMediaScope, useMediaPreviewConfig, useRoomMediaScope } from "../../../context/MediaPreviewContext";
import ImagePreview from "../../../components/ImagePreview";
import MessageMarkdown from "../../../components/MessageMarkdown";
import MessageMatrixImage, { matrixImageBox } from "../../../components/MessageMatrixImage";
import MessageMatrixVideo from "../../../components/MessageMatrixVideo";
import MessageMatrixAudio from "../../../components/MessageMatrixAudio";
import MessageFileAttachment from "../../../components/MessageFileAttachment";
import CircularUploadRing from "../../../components/CircularUploadRing";
import { attachmentPreviewItem } from "../../../utils/mediaPreviewChoices";
import { inferMediaViewerKind } from "../../../utils/mediaViewer";
import { inlineMediaAspectBoxStyle } from "../../../utils/inlineMediaLayout";

const UPLOAD_RING_SIZE = 16;
const UPLOAD_RING_STROKE = 2;

function shouldShowCaptionBelowMedia(msg: Message): boolean {
  if (msg.formattedBody?.trim()) return true;
  const body = msg.body.trim();
  if (!body) return false;
  const fname = (msg.fileDisplayName ?? "").trim();
  if (fname && body === fname && !msg.mentionedUserIds?.length && !msg.mentionsRoom) {
    const hasAttachmentUi =
      msg.localImagePreviewObjectUrl != null ||
      msg.imageMediaRequest != null ||
      msg.videoMediaRequest != null ||
      msg.fileMediaRequest != null ||
      msg.localFileUpload != null;
    if (hasAttachmentUi) return false;
  }
  return true;
}

interface MessageContentProps {
  msg: Message;
  selfUserId: string;
  spacingUnit: number;
  palette: ReturnType<typeof useTheme>["palette"];
  typography: ReturnType<typeof useTheme>["typography"];
  onOpenMediaViewer: (payload: MediaViewerOpenPayload) => void;
  onOpenDirectImage: (url: string, title: string) => void;
  onOpenSenderProfile?: (senderUserId: string) => void;
  resolveMemberLabel?: (userId: string) => string;
}

export default function MessageContent(props: MessageContentProps) {
  const source = props.msg.historyRoomId;
  const body = <MessageBody {...props} />;
  return source ? <HistoryMediaScope roomId={source}>{body}</HistoryMediaScope> : body;
}

const roleLabels = { creator: "Creator", administrator: "Administrator", moderator: "Moderator" };

// Only look up historical power levels for visible, marked messages. Keep a
// normal text fallback while loading, after edits, and on missing room state.
function NoticeFrame({ msg, roomId, palette, typography, children }:
  Pick<MessageContentProps, "msg" | "palette" | "typography"> & { roomId?: string; children: ReactNode }) {
  const frame = useRef<HTMLDivElement>(null);
  const [role, setRole] = useState<AnnouncementRole | null>(null);
  const server = msg.notice === "server";
  const { eventId, sender } = msg;
  useEffect(() => {
    if (server || !roomId || !frame.current) return;
    let active = true;
    const verify = () => {
      void roomAnnouncementRole(roomId, eventId, sender).then(value => {
        if (active) setRole(value);
      }).catch(() => {});
    };
    if (typeof IntersectionObserver === "undefined") {
      verify();
      return () => { active = false; };
    }
    const observer = new IntersectionObserver(entries => {
      if (active && entries.some(entry => entry.isIntersecting)) {
        observer.disconnect();
        verify();
      }
    });
    observer.observe(frame.current);
    return () => { active = false; observer.disconnect(); };
  }, [server, roomId, eventId, sender]);

  const Icon = server ? Server : Megaphone;
  return <div ref={frame} style={server || role ? {
    background: palette.bgSecondary, borderInlineStart: `3px solid ${palette.accent}`,
    borderRadius: 6, padding: "10px 14px", marginBlock: 4, overflowWrap: "anywhere",
  } : undefined}>
    {(server || role) && <div style={{ display: "flex", gap: 7, alignItems: "center", flexWrap: "wrap",
      color: palette.textHeading, fontSize: typography.fontSizeSmall, marginBottom: 6 }}>
      <Icon size={16} aria-hidden />
      <strong>{server ? "Server notice" : "Room announcement"}</strong>
      {role && <span>{roleLabels[role]}</span>}
      <bdi dir="ltr" style={{ color: palette.textSecondary }}>{sender}</bdi>
    </div>}
    {children}
  </div>;
}

function MessageBody({
  msg,
  selfUserId,
  spacingUnit,
  palette,
  typography,
  onOpenMediaViewer,
  onOpenDirectImage,
  onOpenSenderProfile,
  resolveMemberLabel,
}: MessageContentProps) {
  const { isMediaVisible, setOverride } = useMediaPreviewConfig();
  const { roomId, joinRule } = useRoomMediaScope();
  const request = msg.imageMediaRequest ?? msg.videoMediaRequest ?? msg.fileMediaRequest;
  const mediaItemKey = request == null ? "" : attachmentPreviewItem(msg.eventId, request);
  const showMediaPreview = request != null && isMediaVisible(roomId, joinRule, mediaItemKey);

  const previewButtonStyle = {
    display: "inline-flex",
    alignItems: "center",
    gap: spacingUnit * 1.5,
    padding: `${spacingUnit * 1.5}px ${spacingUnit * 2.5}px`,
    marginTop: spacingUnit,
    marginBottom: spacingUnit * 0.5,
    borderRadius: spacingUnit * 1.5,
    border: `1px solid ${palette.border}`,
    backgroundColor: palette.bgTertiary,
    color: palette.textPrimary,
    fontFamily: typography.fontFamily,
    fontSize: typography.fontSizeSmall,
    cursor: "pointer",
  } as const;

  const hideButton = (
    <button
      type="button"
      onClick={() => setOverride(roomId, mediaItemKey, false)}
      style={{
        display: "inline-flex",
        alignItems: "center",
        gap: 4,
        marginTop: spacingUnit * 0.5,
        padding: "2px 6px",
        borderRadius: spacingUnit,
        border: `1px solid ${palette.border}`,
        backgroundColor: "transparent",
        color: palette.textSecondary,
        fontFamily: typography.fontFamily,
        fontSize: typography.fontSizeSmall - 1,
        cursor: "pointer",
      }}
    >
      <EyeOff size={12} aria-hidden />
      Hide preview
    </button>
  );

  if (msg.decryptionFailed) return <div style={{ display: "flex", alignItems: "center", gap: 8, color: palette.textSecondary,
    fontSize: typography.fontSizeBase, lineHeight: 1.5 }}>
    <LockKeyhole size={15} aria-hidden="true" />Message unavailable on this device
  </div>;
  const uploadRing =
    msg.localFileUpload && msg.localFileUpload.phase !== "failed" ? (
      <CircularUploadRing
        progress={msg.localFileUpload.progress}
        size={UPLOAD_RING_SIZE}
        strokeWidth={UPLOAD_RING_STROKE}
      />
    ) : null;

  let mediaElement: React.ReactNode = null;
  let showCaption: boolean;
  let captionBody = msg.body;
  let showUploadError = false;

  if (msg.localImagePreviewObjectUrl && msg.imageMediaRequest == null) {
    mediaElement = (
      <div
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: spacingUnit * 1.5,
          maxWidth: "100%",
          marginTop: spacingUnit,
          marginBottom: spacingUnit,
        }}
      >
        <img
          src={msg.localImagePreviewObjectUrl}
          width={msg.imageWidth}
          height={msg.imageHeight}
          alt=""
          draggable={false}
          style={{
            maxWidth: "100%",
            maxHeight: 400,
            ...inlineMediaAspectBoxStyle(msg.imageWidth ?? 0, msg.imageHeight ?? 0, 400),
            height: "auto",
            objectFit: "contain",
            borderRadius: spacingUnit,
            display: "block",
          }}
        />
        {uploadRing}
      </div>
    );
    showCaption = shouldShowCaptionBelowMedia(msg);
    showUploadError = true;
  } else if (msg.imageMediaRequest != null) {
    const gif = msg.fileMime === "image/gif" || /\.gif$/i.test(msg.fileDisplayName || msg.body.trim());
    mediaElement = (
      <ImagePreview
        key={mediaItemKey}
        gif={gif}
        showLabel={msg.sticker ? "Show sticker" : "Show image preview"}
        hideLabel="Hide preview"
        blurhash={msg.imageBlurhash}
        visible={showMediaPreview}
        size={matrixImageBox(msg.imageWidth, msg.imageHeight, msg.sticker)}
        onChange={(visible) => setOverride(roomId, mediaItemKey, visible)}
      >
        <MessageMatrixImage
          request={msg.imageMediaRequest}
          stickerAlt={msg.sticker ? msg.body.trim() || "Sticker" : undefined}
          metaWidth={msg.imageWidth}
          metaHeight={msg.imageHeight}
          blurhash={msg.imageBlurhash}
          onExpand={() =>
            onOpenMediaViewer({
              kind: "image",
              request: msg.imageMediaRequest,
              fileName: msg.body.trim() || "Image",
              mimeType: null,
            })
          }
        />
      </ImagePreview>
    );
    showCaption = !msg.sticker && shouldShowCaptionBelowMedia(msg);
  } else if (
    msg.fileMime?.startsWith("video/") &&
    msg.localFileUpload &&
    msg.videoMediaRequest == null
  ) {
    mediaElement = (
      <div
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: spacingUnit * 1.5,
          maxWidth: "100%",
          marginTop: spacingUnit,
          marginBottom: spacingUnit * 0.5,
        }}
      >
        <div
          style={{
            display: "inline-flex",
            alignItems: "center",
            gap: spacingUnit * 1.5,
            minWidth: 0,
            padding: `${spacingUnit * 1.25}px ${spacingUnit * 2}px`,
            borderRadius: spacingUnit * 1.5,
            border: `1px solid ${palette.border}`,
            backgroundColor: palette.bgTertiary,
            color: palette.textPrimary,
            fontFamily: typography.fontFamily,
            fontSize: typography.fontSizeSmall,
          }}
        >
          <Video
            size={18}
            strokeWidth={2}
            style={{ flexShrink: 0, color: palette.textSecondary }}
            aria-hidden
          />
          <span
            style={{
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
              minWidth: 0,
            }}
          >
            {msg.fileDisplayName ?? "Video"}
          </span>
        </div>
        {uploadRing}
      </div>
    );
    showCaption = shouldShowCaptionBelowMedia(msg);
    showUploadError = true;
  } else if (msg.videoMediaRequest != null) {
    mediaElement = showMediaPreview ? (
      <div>
        <MessageMatrixVideo
          request={msg.videoMediaRequest}
          thumbnailRequest={msg.videoThumbnailRequest}
          metaWidth={msg.videoWidth}
          metaHeight={msg.videoHeight}
          mimeType={msg.fileMime}
        />
        {hideButton}
      </div>
    ) : (
      <button
        type="button"
        onClick={() => setOverride(roomId, mediaItemKey, true)}
        style={previewButtonStyle}
      >
        <Eye size={15} aria-hidden />
        <span>Show video preview{msg.fileDisplayName ? ` (${msg.fileDisplayName})` : ""}</span>
      </button>
    );
    showCaption = shouldShowCaptionBelowMedia(msg);
  } else if (msg.fileMediaRequest != null) {
    mediaElement = (
      <div
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: spacingUnit * 1.5,
          maxWidth: "100%",
        }}
      >
        <MessageFileAttachment
          fileName={msg.fileDisplayName ?? "Attachment"}
          mimeType={msg.fileMime}
          disabled={Boolean(
            msg.localFileUpload && msg.localFileUpload.phase !== "failed",
          )}
          onOpen={() =>
            onOpenMediaViewer({
              kind: inferMediaViewerKind(
                msg.fileMime,
                msg.fileDisplayName ?? "",
              ),
              request: msg.fileMediaRequest,
              fileName: msg.fileDisplayName ?? "Attachment",
              mimeType: msg.fileMime ?? null,
            })
          }
        />
        {uploadRing}
      </div>
    );
    showCaption = shouldShowCaptionBelowMedia(msg);
    showUploadError = true;
  } else if (
    msg.localFileUpload &&
    msg.fileDisplayName &&
    msg.fileMediaRequest == null &&
    !msg.localImagePreviewObjectUrl &&
    !msg.fileMime?.startsWith("video/")
  ) {
    mediaElement = (
      <div
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: spacingUnit * 1.5,
          maxWidth: "100%",
        }}
      >
        <MessageFileAttachment
          fileName={msg.fileDisplayName}
          mimeType={msg.fileMime}
          disabled={msg.localFileUpload.phase !== "failed"}
          onOpen={() => {}}
        />
        {uploadRing}
      </div>
    );
    showCaption = shouldShowCaptionBelowMedia(msg);
    showUploadError = true;
  } else {
    showCaption = true;
    captionBody = msg.unsupportedMatrixMsgtype?.trim()
      ? `${msg.body} · ${msg.unsupportedMatrixMsgtype.trim()}`
      : msg.body;
  }

  const content = (
    <>
      {msg.fileMediaRequest != null && msg.fileMime?.startsWith("audio/") && (
        showMediaPreview ? (
          <div>
            <MessageMatrixAudio
              request={msg.fileMediaRequest}
              fileName={msg.fileDisplayName ?? "Audio attachment"}
            />
            {hideButton}
          </div>
        ) : (
          <button
            type="button"
            onClick={() => setOverride(roomId, mediaItemKey, true)}
            style={previewButtonStyle}
          >
            <Eye size={15} aria-hidden />
            <span>Show audio preview ({msg.fileDisplayName ?? "Audio attachment"})</span>
          </button>
        )
      )}
      {mediaElement}
      {showCaption && (
        <MessageMarkdown
          messageId={msg.eventId}
          edited={Boolean(msg.edited)}
          onOpenDirectImage={onOpenDirectImage}
          mentionedUserIds={msg.mentionedUserIds}
          mentionsRoom={msg.mentionsRoom}
          formattedBody={msg.formattedBody}
          selfUserId={selfUserId}
          resolveMemberLabel={resolveMemberLabel}
          onMentionClick={onOpenSenderProfile}
        >
          {captionBody}
        </MessageMarkdown>
      )}
      {showUploadError && msg.localFileUpload?.phase === "failed" && (
        <p
          style={{
            margin: `${spacingUnit}px 0 0`,
            color: palette.textSecondary,
            fontSize: typography.fontSizeSmall,
          }}
        >
          {msg.localFileUpload.errorMessage ?? "Could not send file."}
        </p>
      )}
    </>
  );
  if (!msg.notice || msg.edited) return content;
  return <NoticeFrame key={JSON.stringify([roomId, msg.eventId, msg.sender, msg.notice])}
    roomId={roomId} msg={msg} palette={palette} typography={typography}>{content}</NoticeFrame>;
}
