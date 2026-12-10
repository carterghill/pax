interface AndroidMessageNotifications {
  getPendingNotificationOpen(): string | null;
  acknowledgeNotificationOpen(payload: string): void;
  isWindowFocused(): boolean;
  dismissReadMessages(roomId: string, eventIds: string, latestPageRequestedAt: number): void;
}

export function androidMessageNotifications() {
  return (window as Window & { PaxAndroid?: Partial<AndroidMessageNotifications> }).PaxAndroid;
}

/** A foreground Android activity can own focus while its WebView has no focused element. */
export function canReadVisibleRoom() {
  return document.visibilityState === "visible"
    && (androidMessageNotifications()?.isWindowFocused?.() ?? document.hasFocus());
}

export interface NotificationTarget {
  roomId: string;
  eventId?: string;
}

/** Android keeps the latest tap until the signed-in layout can resolve its room. */
export function listenForAndroidNotificationOpen(open: (target: NotificationTarget) => boolean) {
  const bridge = androidMessageNotifications();
  const checkPending = () => {
    const payload = bridge?.getPendingNotificationOpen?.();
    if (payload && open(JSON.parse(payload))) bridge?.acknowledgeNotificationOpen?.(payload);
  };
  window.addEventListener("pax-android-notification-open", checkPending);
  checkPending();
  return () => window.removeEventListener("pax-android-notification-open", checkPending);
}
