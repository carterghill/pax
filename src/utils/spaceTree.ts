type SpaceChild = { id: string; isSpace: boolean };

export function indexSpaceChildren<T extends SpaceChild & { parentSpaceIds: string[] }>(rooms: readonly T[]) {
  const children = new Map<string | null, T[]>();
  for (const room of rooms) {
    for (const parent of room.parentSpaceIds.length ? room.parentSpaceIds : [null]) {
      const siblings = children.get(parent);
      if (siblings) siblings.push(room);
      else children.set(parent, [room]);
    }
  }
  const channels = new Map(Array.from(children, ([id, rows]) => [id, rows.filter((room) => !room.isSpace)]));
  return {
    childrenBySpace: (id: string | null) => children.get(id) ?? [],
    roomsBySpace: (id: string | null) => channels.get(id) ?? [],
  };
}

/** Descendant spaces and channels, with each Matrix room ID yielded once per root. */
export function* spaceDescendants<T extends SpaceChild>(
  root: string, childrenBySpace: (id: string) => readonly T[],
): Generator<T> {
  const seen = new Set([root]);
  const pending = [...childrenBySpace(root)].reverse();
  while (pending.length) {
    const child = pending.pop()!;
    if (seen.has(child.id)) continue;
    seen.add(child.id);
    yield child;
    if (child.isSpace) {
      const rows = childrenBySpace(child.id);
      for (let i = rows.length - 1; i >= 0; i--) pending.push(rows[i]);
    }
  }
}
