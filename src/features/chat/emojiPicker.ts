/** Both pickers share the same deferred code and emoji database. */
export function mountEmojiPicker(
  mount: HTMLElement,
  colorScheme: string,
  kind: "composer" | "reaction",
  select: (native: string) => void,
) {
  let active = true;
  void Promise.all([import("emoji-mart"), import("@emoji-mart/data")])
    .then(([{ Picker }, { default: data }]) => {
      if (!active) return;
      new Picker({
        parent: mount,
        data,
        theme: colorScheme === "light" ? "light" : "dark",
        set: "native",
        searchPosition: "sticky",
        ...(kind === "composer"
          ? { maxFrequentRows: 4, skinTonePosition: "search", previewPosition: "bottom" }
          : { maxFrequentRows: 3, previewPosition: "none" }),
        onEmojiSelect: (emoji: { native: string }) => {
          if (active) select(emoji.native);
        },
      });
    })
    .catch((error) => console.error("Could not load emoji picker", error));
  return () => {
    active = false;
    mount.replaceChildren();
  };
}
