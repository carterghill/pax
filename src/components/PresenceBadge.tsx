import { Globe } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";

const colors: Record<string, string> = {
  online: "#23a55a",
  unavailable: "#f0b232",
  dnd: "#f23f43",
  offline: "#80848e",
};

export default function PresenceBadge({ presence, surface = "bgSecondary", offset = -1 }: {
  presence: string;
  surface?: "bgPrimary" | "bgSecondary";
  offset?: number;
}) {
  const { palette } = useTheme();
  const position = { position: "absolute", bottom: offset, right: offset, borderRadius: "50%" } as const;
  if (presence === "remote") {
    return (
      <Globe
        size={10}
        strokeWidth={1.75}
        role="img"
        aria-label="Remote member, presence unknown"
        style={{ ...position, color: palette.textSecondary, backgroundColor: palette[surface] }}
      >
        <title>Remote member, presence unknown</title>
      </Globe>
    );
  }
  return (
    <span
      title={presence}
      style={{
        ...position, width: 10, height: 10,
        backgroundColor: colors[presence] ?? colors.offline,
        border: `2px solid ${palette[surface]}`,
      }}
    />
  );
}
