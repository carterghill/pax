import type { Message } from "../types/matrix";

export interface HistoryCursor {
  source: string;
  from: string | null;
  eventId?: string;
}

interface HistoryPage extends HistoryCursor {
  olderToken: string | null;
  messages: Message[];
}

export interface HistoryWindow {
  pages: HistoryPage[];
  newer: HistoryCursor[];
}

const MAX_HISTORY_PAGES = 4;

// Matrix paginates backwards. Keep the request cursors for pages we pass
// so scrolling back towards the live room can fill the gap in order.
export function moveHistoryWindow(current: HistoryWindow, page: HistoryPage, direction: "older" | "newer" | "around"): HistoryWindow {
  if (direction === "around") return { pages: [page], newer: [] };
  const pages = current.pages.slice();
  const newer = current.newer.slice();
  // A filtered page only advances the cursor. A long run of them must
  // never evict the messages the reader is looking at.
  if (pages[0]?.messages.length === 0) pages.shift();
  if (direction === "older") {
    pages.unshift(page);
    if (page.messages.length && pages.length > MAX_HISTORY_PAGES) {
      const { source, from, eventId } = pages.pop()!;
      newer.push({ source, from, eventId });
    }
  } else {
    newer.pop();
    if (page.messages.length) pages.push(page);
    if (pages.length > MAX_HISTORY_PAGES) pages.shift();
  }
  return { pages, newer };
}
