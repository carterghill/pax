import { useId, useState } from "react";
import { X } from "lucide-react";
import Dialog from "../../../components/Dialog";
import UserAvatar from "../../../components/UserAvatar";
import type { MemberLabelResolver } from "../../../data/RoomMemberStore";
import { useTheme } from "../../../theme/ThemeContext";

export default function ReadReceiptAvatars({ readers, resolveMemberLabel }: {
  readers: string[];
  resolveMemberLabel: MemberLabelResolver;
}) {
  const { palette, typography } = useTheme();
  const [open, setOpen] = useState(false);
  const heading = useId();
  const shown = readers.slice(0, 4);
  const extra = readers.length - shown.length;
  const names = readers.slice(0, 8).map(id => resolveMemberLabel(id));
  if (readers.length > names.length) names.push(`${readers.length - names.length} more`);
  const description = "Seen by " + names.join(", ");
  return <>
    <button type="button" title={description} aria-label={description} aria-haspopup="dialog"
      onClick={() => setOpen(true)}
      style={{ display: "flex", alignItems: "center", width: "fit-content", minHeight: 20,
        padding: "2px 5px", marginRight: -5, background: "transparent", border: 0,
        cursor: "pointer", borderRadius: 8, color: palette.textSecondary,
        font: "inherit", fontSize: typography.fontSizeSmall, lineHeight: "16px" }}>
      {shown.map((id, index) => (
        <UserAvatar key={id} userId={id} displayName={resolveMemberLabel(id)} size={16}
          style={{ marginInlineStart: index ? -3 : 0, boxShadow: `0 0 0 1px ${palette.bgPrimary}` }} />
      ))}
      {extra > 0 && <span style={{ marginInlineStart: 5 }}>+{extra}</span>}
    </button>
    {open && <Dialog aria-labelledby={heading} onClose={() => setOpen(false)}
      style={{ width: 340, padding: 18, display: "flex", flexDirection: "column", gap: 14 }}>
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
        <h2 id={heading} style={{ fontSize: typography.fontSizeLarge, margin: 0 }}>Seen by ({readers.length})</h2>
        <button type="button" aria-label="Close" onClick={() => setOpen(false)}
          style={{ background: "none", border: 0, cursor: "pointer", color: palette.textSecondary, padding: 4 }}>
          <X size={18} aria-hidden />
        </button>
      </div>
      <ul style={{ listStyle: "none", padding: 0, margin: 0, overflowY: "auto", maxHeight: "55dvh" }}>
        {readers.map(id => {
          const name = resolveMemberLabel(id);
          return <li key={id} style={{ display: "flex", alignItems: "center", gap: 10, paddingBlock: 6 }}>
            <UserAvatar userId={id} displayName={name} size={30} />
            <div style={{ overflowWrap: "anywhere", fontSize: typography.fontSizeBase }}>
              <bdi>{name}</bdi>
              {name !== id && <div style={{ color: palette.textSecondary, fontSize: typography.fontSizeSmall }}>
                <bdi dir="ltr">{id}</bdi>
              </div>}
            </div>
          </li>;
        })}
      </ul>
    </Dialog>}
  </>;
}
