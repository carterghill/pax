import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import type { Room } from "../types/matrix";
import { resolvePresenceWithDnd } from "../utils/statusMessage";

type PeerPresence = { presence: string; statusMsg: string | null };
const homeserverOf = (userId: string) => userId.slice(userId.indexOf(":") + 1);
const Context = createContext<{ homeserver: string; updates: Record<string, PeerPresence> }>({
  homeserver: "", updates: {},
});

export function DmPresenceProvider({ viewerId, children }: { viewerId: string; children: ReactNode }) {
  const [updates, setUpdates] = useState<Record<string, PeerPresence>>({});
  useEffect(() => {
    const unlisten = listen<PeerPresence & { userId: string }>("presence", ({ payload }) => {
      const { userId, presence, statusMsg } = payload;
      setUpdates((prev) => prev[userId]?.presence === presence && prev[userId]?.statusMsg === statusMsg
        ? prev : { ...prev, [userId]: { presence, statusMsg } });
    });
    return () => { void unlisten.then((stop) => stop()); };
  }, []);
  return <Context.Provider value={{ homeserver: homeserverOf(viewerId), updates }}>{children}</Context.Provider>;
}

export function useDmPeerPresence(room: Pick<Room, "dmPeerUserId" | "dmPeerPresence" | "dmPeerStatusMsg">) {
  const { homeserver, updates } = useContext(Context);
  const peerId = room.dmPeerUserId;
  const live = peerId ? updates[peerId] : undefined;
  const statusMsg = live ? live.statusMsg : room.dmPeerStatusMsg;
  // Draft DMs have a peer MXID before they have a backend room snapshot.
  const remote = peerId && homeserver && homeserverOf(peerId) !== homeserver;
  const presence = live?.presence ?? room.dmPeerPresence ?? (remote ? "remote" : "offline");
  return { presence: resolvePresenceWithDnd(presence, statusMsg), statusMsg };
}
