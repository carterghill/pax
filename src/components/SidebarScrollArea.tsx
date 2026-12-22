import { useLayoutEffect, useRef, type ReactNode } from "react";
import "./SidebarScrollArea.css";

export default function SidebarScrollArea({ children, padding }: { children: ReactNode; padding: number }) {
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const thumb = useRef<HTMLDivElement>(null);

  const scale = useRef(0);

  useLayoutEffect(() => {
    const area = viewport.current!;
    const handle = thumb.current!;
    let idleTimer: number | undefined;

    function position() {
      handle.style.transform = `translateY(${Math.max(0, Math.min(area.scrollTop, area.scrollHeight - area.clientHeight)) * scale.current}px)`;
    }

    function measure() {
      const height = area.clientHeight;
      const total = content.current!.offsetHeight;
      const travel = height - Math.max(24, height * height / Math.max(1, total));
      handle.hidden = total <= height || travel <= 0;
      scale.current = handle.hidden ? 0 : travel / (total - height);
      handle.style.height = `${height - travel}px`;
      position();
    }

    function onScroll() {
      position();
      handle.classList.add("scrolling");
      window.clearTimeout(idleTimer);
      idleTimer = window.setTimeout(() => handle.classList.remove("scrolling"), 650);
    }

    const observer = new ResizeObserver(measure);
    observer.observe(area);
    observer.observe(content.current!);
    measure();
    area.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      observer.disconnect();
      area.removeEventListener("scroll", onScroll);
      window.clearTimeout(idleTimer);
    };
  }, []);

  const drag = useRef({ y: 0, top: 0 });
  return (
    <div className="sidebar-scroll" ref={viewport}>
      {/* Keep the overlay inside the viewport so wheel events still scroll the list. */}
      <div className="sidebar-scroll-track" aria-hidden="true">
        <div
          className="sidebar-scroll-thumb"
          ref={thumb}
          onPointerDown={event => {
            if (event.button !== 0) return;
            event.preventDefault();
            drag.current = { y: event.clientY, top: viewport.current!.scrollTop };
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={event => {
            if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
            if (scale.current > 0) {
              const delta = (event.clientY - drag.current.y) / scale.current;
              viewport.current!.scrollTop = drag.current.top + delta;
            }
          }}
        />
      </div>
      <div ref={content} style={{ padding }}>{children}</div>
    </div>
  );
}
