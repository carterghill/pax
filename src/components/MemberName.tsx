import { useTheme } from "../theme/ThemeContext";

/** Keep the actual MXID separate from text whose direction is controlled by the sender. */
export default function MemberName({ userId, label, stacked = false }: {
  userId: string;
  label: string;
  stacked?: boolean;
}) {
  const { palette, typography } = useTheme();
  const suffix = " (" + userId + ")";
  const line = stacked
    ? { display: "block", overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" } as const
    : undefined;
  if (!label.endsWith(suffix)) return <bdi title={userId} style={line}>{label}</bdi>;
  return (
    <span title={label} style={{ display: stacked ? "block" : "inline", minWidth: 0, overflowWrap: "anywhere" }}>
      <bdi style={line}>{label.slice(0, -suffix.length)}</bdi>{" "}
      <bdi dir="ltr" style={{
        ...line,
        color: palette.textSecondary,
        fontSize: "0.875em",
        fontWeight: typography.fontWeightNormal,
      }}>
        {stacked ? userId : "(" + userId + ")"}
      </bdi>
    </span>
  );
}
