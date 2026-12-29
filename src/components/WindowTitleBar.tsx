import { useEffect, useState, type ReactNode } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Minus, Square, X } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";

const desktopWindow = isTauri() && !/Android|iPhone|iPad|iPod/i.test(navigator.userAgent)
  && !(navigator.userAgent.includes("Macintosh") && navigator.maxTouchPoints > 1)
  ? getCurrentWindow()
  : null;

export default function WindowTitleBar({ title = "Pax", children }: { title?: string; children?: ReactNode }) {
  const { palette, typography } = useTheme();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!desktopWindow) return;
    const sync = () => void desktopWindow.isMaximized().then(setMaximized).catch(console.error);
    sync();
    window.addEventListener("resize", sync);
    return () => window.removeEventListener("resize", sync);
  }, []);

  if (!desktopWindow) return null;
  const maximizeLabel = maximized ? "Restore" : "Maximize";
  return (
    <header
      className="pax-titlebar"
      style={{ backgroundColor: palette.bgTertiary, color: palette.textPrimary, fontFamily: typography.fontFamily }}
    >
      <div className="pax-titlebar-drag" data-tauri-drag-region>
        <img src="/logoIrisWhite.png" width="16" height="16" alt="" draggable={false} />
        {title}
      </div>
      {children}
      <button type="button" className="pax-caption-button" aria-label="Minimize" title="Minimize"
        onClick={() => void desktopWindow.minimize().catch(console.error)}>
        <Minus size={16} strokeWidth={1.5} aria-hidden="true" />
      </button>
      <button type="button" className="pax-caption-button" aria-label={maximizeLabel} title={maximizeLabel}
        onClick={() => void desktopWindow.toggleMaximize().catch(console.error)}>
        {maximized ? (
          <svg width="12" height="12" fill="none" stroke="currentColor" aria-hidden="true">
            <path d="M2.5 3V.5h9v9H9" />
            <rect x=".5" y="2.5" width="9" height="9" rx="1" />
          </svg>
        ) : <Square size={14} strokeWidth={1.75} aria-hidden="true" />}
      </button>
      <button type="button" className="pax-caption-button pax-caption-close" aria-label="Close" title="Close"
        onClick={() => void desktopWindow.close().catch(console.error)}>
        <X size={17} strokeWidth={1.5} aria-hidden="true" />
      </button>
    </header>
  );
}
