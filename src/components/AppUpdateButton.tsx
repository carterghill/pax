import { useEffect, useId, useRef, useState } from "react";
import { ArrowDownCircle, Download, Loader2, RefreshCw } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import { useAppUpdater } from "../context/AppUpdaterContext";
import { useOverlayObstruction } from "../hooks/useOverlayObstruction";

const UPDATE_GREEN = "#23a55a";
const UPDATE_RED = "#f23f43";

interface AppUpdateButtonProps {
  /**
   * When true, positions the button in the top-right corner of its nearest
   * positioned ancestor (used on views that do not have a room header bar).
   */
  floating?: boolean;
}

export default function AppUpdateButton({ floating = false }: AppUpdateButtonProps) {
  const { palette, typography, spacing } = useTheme();
  const {
    supported,
    status,
    availableVersion,
    releaseNotes,
    progress,
    error,
    downloadAndInstall,
    relaunchApp,
  } = useAppUpdater();

  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [open, setOpen] = useState(false);

  const rootRef = useRef<HTMLDivElement>(null);
  const tooltipRef = useRef<HTMLDivElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const tooltipId = useId();

  const visible =
    supported &&
    availableVersion !== null &&
    (status === "available" ||
      status === "downloading" ||
      status === "installing" ||
      status === "ready" ||
      status === "error");

  const showTooltip = visible && (hovered || focused) && !open;

  useOverlayObstruction(tooltipRef, showTooltip);
  useOverlayObstruction(popoverRef, visible && open);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: MouseEvent) => {
      const el = rootRef.current;
      if (el && !el.contains(e.target as Node)) setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  if (!visible || !availableVersion) return null;

  const busy = status === "downloading" || status === "installing";
  const accentColor = status === "error" ? UPDATE_RED : UPDATE_GREEN;

  const tooltipTitle =
    status === "downloading"
      ? progress !== null
        ? `Downloading Pax v${availableVersion} (${progress}%)`
        : `Downloading Pax v${availableVersion}…`
      : status === "installing"
        ? `Installing Pax v${availableVersion}…`
        : status === "ready"
          ? `Pax v${availableVersion} ready — Click to restart`
          : status === "error"
            ? `Update failed — Click to retry`
            : `Update Ready! (v${availableVersion})`;

  const icon = busy ? (
    <Loader2
      size={20}
      color={accentColor}
      style={{ animation: "spin 1s linear infinite" }}
      aria-hidden="true"
    />
  ) : status === "ready" ? (
    <RefreshCw size={19} color={accentColor} strokeWidth={2.25} aria-hidden="true" />
  ) : (
    <ArrowDownCircle size={20} color={accentColor} strokeWidth={2.2} aria-hidden="true" />
  );

  return (
    <div
      ref={rootRef}
      style={
        floating
          ? {
              position: "absolute",
              top: spacing.unit * 3,
              right: spacing.unit * 4,
              zIndex: 40,
            }
          : {
              position: "relative",
              display: "flex",
              alignItems: "center",
              flexShrink: 0,
            }
      }
    >
      <button
        type="button"
        aria-label={tooltipTitle}
        aria-describedby={showTooltip ? tooltipId : undefined}
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((prev) => !prev)}
        onMouseEnter={() => setHovered(true)}
        onMouseLeave={() => setHovered(false)}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        style={{
          position: "relative",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: spacing.unit,
          border: "none",
          borderRadius: spacing.unit * 1.5,
          backgroundColor:
            hovered || open ? `${accentColor}22` : "transparent",
          cursor: "pointer",
          transition: "background-color 120ms ease",
          flexShrink: 0,
        }}
      >
        {icon}
      </button>

      {showTooltip && (
        <div
          ref={tooltipRef}
          id={tooltipId}
          role="tooltip"
          style={{
            position: "absolute",
            top: "calc(100% + 8px)",
            right: 0,
            zIndex: 950,
            padding: `${spacing.unit * 1.5}px ${spacing.unit * 2.5}px`,
            borderRadius: 6,
            backgroundColor: palette.bgSecondary,
            border: `1px solid ${palette.border}`,
            boxShadow: "0 8px 24px rgba(0, 0, 0, 0.38)",
            color: palette.textHeading,
            fontSize: typography.fontSizeSmall,
            fontWeight: typography.fontWeightMedium,
            fontFamily: typography.fontFamily,
            whiteSpace: "nowrap",
            pointerEvents: "none",
          }}
        >
          {tooltipTitle}
        </div>
      )}

      {open && (
        <div
          ref={popoverRef}
          role="dialog"
          aria-label={`Update Pax to v${availableVersion}`}
          style={{
            position: "absolute",
            top: "calc(100% + 8px)",
            right: 0,
            zIndex: 960,
            width: 310,
            maxWidth: "calc(100vw - 24px)",
            padding: spacing.unit * 3.5,
            borderRadius: 10,
            backgroundColor: palette.bgSecondary,
            border: `1px solid ${palette.border}`,
            boxShadow: "0 12px 32px rgba(0, 0, 0, 0.42)",
            color: palette.textPrimary,
            fontFamily: typography.fontFamily,
            display: "flex",
            flexDirection: "column",
            gap: spacing.unit * 2.5,
          }}
        >
          <div>
            <div
              style={{
                fontSize: typography.fontSizeBase,
                fontWeight: typography.fontWeightBold,
                color: palette.textHeading,
              }}
            >
              Pax v{availableVersion} is available
            </div>
            {releaseNotes && (
              <div
                style={{
                  marginTop: spacing.unit * 1.5,
                  fontSize: typography.fontSizeSmall,
                  color: palette.textSecondary,
                  lineHeight: 1.45,
                  whiteSpace: "pre-wrap",
                  wordBreak: "break-word",
                  maxHeight: 140,
                  overflowY: "auto",
                }}
              >
                {releaseNotes}
              </div>
            )}
          </div>

          {status === "downloading" && (
            <div style={{ display: "flex", flexDirection: "column", gap: spacing.unit }}>
              <div
                style={{
                  height: 6,
                  borderRadius: 999,
                  backgroundColor: palette.bgTertiary,
                  overflow: "hidden",
                }}
              >
                <div
                  style={{
                    height: "100%",
                    width: `${progress ?? 30}%`,
                    backgroundColor: UPDATE_GREEN,
                    transition: "width 120ms ease",
                  }}
                />
              </div>
              <div style={{ fontSize: 12, color: palette.textSecondary }}>
                {progress !== null
                  ? `Downloading update (${progress}%)…`
                  : "Downloading update…"}
              </div>
            </div>
          )}

          {status === "installing" && (
            <div style={{ fontSize: 12, color: palette.textSecondary }}>
              Installing update…
            </div>
          )}

          {status === "error" && error && (
            <div role="alert" style={{ fontSize: 12, color: UPDATE_RED, lineHeight: 1.4 }}>
              {error}
            </div>
          )}

          <div style={{ display: "flex", justifyContent: "flex-end", gap: spacing.unit * 2 }}>
            {status === "ready" ? (
              <button
                type="button"
                onClick={() => void relaunchApp()}
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: spacing.unit * 1.5,
                  padding: `${spacing.unit * 1.5}px ${spacing.unit * 3}px`,
                  borderRadius: 6,
                  border: "none",
                  backgroundColor: UPDATE_GREEN,
                  color: "#ffffff",
                  fontSize: typography.fontSizeSmall,
                  fontWeight: typography.fontWeightMedium,
                  cursor: "pointer",
                }}
              >
                <RefreshCw size={14} />
                Restart to update
              </button>
            ) : (
              <button
                type="button"
                disabled={busy}
                onClick={() => void downloadAndInstall()}
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: spacing.unit * 1.5,
                  padding: `${spacing.unit * 1.5}px ${spacing.unit * 3}px`,
                  borderRadius: 6,
                  border: "none",
                  backgroundColor: UPDATE_GREEN,
                  color: "#ffffff",
                  fontSize: typography.fontSizeSmall,
                  fontWeight: typography.fontWeightMedium,
                  cursor: busy ? "wait" : "pointer",
                  opacity: busy ? 0.7 : 1,
                }}
              >
                <Download size={14} />
                {status === "downloading"
                  ? "Downloading…"
                  : status === "installing"
                    ? "Installing…"
                    : status === "error"
                      ? "Retry update"
                      : "Update & Restart"}
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
