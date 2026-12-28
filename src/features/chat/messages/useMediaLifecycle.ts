import { useCallback, useEffect, useRef, useState } from "react";

export function observeMediaRow(row: HTMLElement, setActive: (active: boolean) => void) {
  if (typeof IntersectionObserver === "undefined") {
    setActive(true);
    return;
  }
  const doc = row.ownerDocument;
  let visible = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const update = () => {
    clearTimeout(timer);
    if (visible) {
      setActive(true);
      return;
    }
    // Allow a brief scroll reversal or seek. Check the actual element
    // again at eviction time, including buffering and picture-in-picture.
    timer = setTimeout(() => {
      const media = row.querySelector<HTMLMediaElement>("video, audio");
      if (media && ((!media.paused && !media.ended) || doc.pictureInPictureElement === media)) return;
      if (media && "webkitDisplayingFullscreen" in media && media.webkitDisplayingFullscreen) return;
      if (doc.fullscreenElement && row.contains(doc.fullscreenElement)) return;
      setActive(false);
    }, 300);
  };
  const observer = new IntersectionObserver((entries) => {
    visible = entries[entries.length - 1].isIntersecting;
    update();
  }, { root: row.closest("[data-timeline-scroll]") });
  observer.observe(row);
  const events = ["pause", "ended", "leavepictureinpicture", "webkitendfullscreen", "error"];
  for (const event of events) row.addEventListener(event, update, true);
  doc.addEventListener("fullscreenchange", update);
  return () => {
    observer.disconnect();
    clearTimeout(timer);
    for (const event of events) row.removeEventListener(event, update, true);
    doc.removeEventListener("fullscreenchange", update);
  };
}

// The row and its dimensions outlive the native player. Preserve the user's
// position and controls without keeping a decoder or attachment open.
export function useMediaLifecycle() {
  const container = useRef<HTMLDivElement>(null);
  const saved = useRef({ time: 0, volume: 1, muted: false, rate: 1 });
  const [active, setActive] = useState(false);
  useEffect(() => {
    if (container.current) return observeMediaRow(container.current, setActive);
  }, []);

  const attach = useCallback((media: HTMLMediaElement, src: string) => {
    const settings = saved.current;
    media.volume = settings.volume;
    media.muted = settings.muted;
    media.defaultPlaybackRate = settings.rate;
    const restore = () => {
      if (settings.time > 0 && settings.time < media.duration) media.currentTime = settings.time;
    };
    media.addEventListener("loadedmetadata", restore, { once: true });
    if (settings.time > 0) media.preload = "metadata";
    media.src = src;
    return () => {
      media.removeEventListener("loadedmetadata", restore);
      if (media.readyState >= 1) settings.time = media.ended ? 0 : media.currentTime;
      settings.volume = media.volume;
      settings.muted = media.muted;
      settings.rate = media.playbackRate;
      media.pause();
      media.removeAttribute("src");
      media.load();
    };
  }, []);
  return { container, active, attach };
}
