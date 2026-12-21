import { Eye, EyeOff, LockKeyhole, Video } from "lucide-react";
import type { Message } from "../../../types/matrix";
import type { useTheme } from "../../../theme/ThemeContext";
import type { MediaViewerOpenPayload } from "../../../components/MediaViewerModal";
import { HistoryMediaScope, useMediaPreviewConfig, useRoomMediaScope } from "../../../context/MediaPreviewContext";
import MessageMarkdown from "../../../components/MessageMarkdown";
import MessageMatrixImage from "../../../components/MessageMatrixImage";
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
    mediaElement = showMediaPreview ? (
      <div>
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
        {hideButton}
      </div>
    ) : (
      <button
        type="button"
        onClick={() => setOverride(roomId, mediaItemKey, true)}
        style={previewButtonStyle}
      >
        <Eye size={15} aria-hidden />
        <span>{msg.sticker
          ? `Show sticker${msg.body ? ` (${msg.body})` : ""}`
          : `Show image preview${msg.fileDisplayName ? ` (${msg.fileDisplayName})` : ""}`}</span>
      </button>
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

  return (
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
}
