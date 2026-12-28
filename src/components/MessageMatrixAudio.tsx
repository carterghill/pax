import { useCallback, useEffect, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { acquireMatrixMedia } from "../features/chat/media";
import { useMediaLifecycle } from "../features/chat/messages/useMediaLifecycle";
import { useTheme } from "../theme/ThemeContext";

const IS_LINUX_DESKTOP =
  navigator.userAgent.includes("Linux") && !navigator.userAgent.includes("Android");
// Reserve WebView2's native audio control height before the file arrives.
const MIN_HEIGHT = navigator.userAgent.includes("Windows") ? 54 : 40;

export default function MessageMatrixAudio({ request, fileName }: { request: unknown; fileName: string }) {
  const requestKey = JSON.stringify(request);
  return <AudioPlayer key={requestKey} requestKey={requestKey} fileName={fileName} />;
}

function AudioPlayer({ requestKey, fileName }: { requestKey: string; fileName: string }) {
  const { palette, typography } = useTheme();
  const { container, active, attach } = useMediaLifecycle();
  const [src, setSrc] = useState<string>();
  const [failed, setFailed] = useState(false);

  const bind = useCallback((audio: HTMLAudioElement | null) => {
    if (!audio || !src) return;
    // Keep the platform control height after releasing the player.
    if (container.current) container.current.style.minHeight = Math.max(MIN_HEIGHT, audio.offsetHeight) + "px";
    return attach(audio, src);
  }, [attach, container, src]);

  useEffect(() => {
    setSrc(undefined);
    if (!active || failed) return;
    const media = acquireMatrixMedia(JSON.parse(requestKey));
    const controller = new AbortController();
    let objectUrl: string | undefined;
    void media.path.then(async (path) => {
      if (controller.signal.aborted) return;
      const assetUrl = convertFileSrc(path);
      if (!IS_LINUX_DESKTOP) {
        setSrc(assetUrl);
        return;
      }

      // WebKitGTK can fetch Tauri assets but can reject their byte-range reads
      // from an HTML media element. A Blob URL lets WebKit handle the ranges.
      const response = await fetch(assetUrl, { signal: controller.signal });
      if (!response.ok) throw new Error(`Audio asset returned HTTP ${response.status}`);
      const blob = await response.blob();
      if (controller.signal.aborted) return;
      objectUrl = URL.createObjectURL(blob);
      setSrc(objectUrl);
    }).catch(() => {
      if (!controller.signal.aborted) setFailed(true);
    });
    return () => {
      controller.abort();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
      media.dispose();
    };
  }, [requestKey, active, failed]);

  return (
    <div ref={container} style={{ minHeight: MIN_HEIGHT, display: "flex", alignItems: "center" }}>
      {active && src && !failed ? (
        <audio
          ref={bind}
          controls
          preload="metadata"
          aria-label={`Play ${fileName}`}
          onError={() => setFailed(true)}
          style={{ width: 300, maxWidth: "100%" }}
        />
      ) : (
        <span style={{ color: palette.textSecondary, fontSize: typography.fontSizeSmall }}>
          {failed ? "Could not play audio" : active ? "Loading audio…" : null}
        </span>
      )}
    </div>
  );
}
