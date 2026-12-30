import type { ReactNode } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { useTheme } from "../theme/ThemeContext";

const macOS = navigator.userAgent.includes("Macintosh") && navigator.maxTouchPoints <= 1;
const desktop = isTauri() && (macOS || !/Android|iPhone|iPad|iPod|Macintosh/i.test(navigator.userAgent));

export default function WindowTitleBar({ children }: { children: ReactNode }) {
  const { palette, typography } = useTheme();
  if (!desktop) return null;

  // Only macOS overlays native controls on the webview. Other desktops
  // draw their own title above it and need space only for active updates.
  return (
    <header
      className="pax-titlebar"
      style={{ backgroundColor: palette.bgTertiary, color: palette.textPrimary, fontFamily: typography.fontFamily }}
    >
      {macOS && (
        <div className="pax-titlebar-drag" data-tauri-drag-region>
          pax
        </div>
      )}
      {children}
    </header>
  );
}
