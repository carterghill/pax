export type AndroidPushState =
  | "unconfigured"
  | "pending"
  | "registered"
  | "retrying"
  | "failed";

export interface AndroidPushStatus {
  state: AndroidPushState;
  remoteAvailable: boolean;
  retrying: boolean;
  confirmedAtMs: number | null;
  retryAfterMs: number | null;
  error: string | null;
}

export type MessageNotificationDelivery = "desktop" | "mobilePush" | "mobileLocal";

interface AndroidPushBridge {
  getPushRegistrationStatus?(): string;
  retryPushRegistration?(): void;
}

const VALID_STATES = new Set<AndroidPushState>([
  "unconfigured",
  "pending",
  "registered",
  "retrying",
  "failed",
]);

const DEFAULT_STATUS: AndroidPushStatus = {
  state: "pending",
  remoteAvailable: false,
  retrying: false,
  confirmedAtMs: null,
  retryAfterMs: null,
  error: null,
};

function androidPushBridge(): AndroidPushBridge | undefined {
  if (typeof window === "undefined") return undefined;
  return (window as Window & { PaxAndroid?: AndroidPushBridge }).PaxAndroid;
}

export function hasAndroidPushStatusBridge(): boolean {
  return typeof androidPushBridge()?.getPushRegistrationStatus === "function";
}

export function parseAndroidPushStatus(raw: string | null | undefined): AndroidPushStatus {
  if (!raw) return { ...DEFAULT_STATUS };
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const state =
      typeof parsed.state === "string" && VALID_STATES.has(parsed.state as AndroidPushState)
        ? (parsed.state as AndroidPushState)
        : "pending";
    return {
      state,
      remoteAvailable: parsed.remoteAvailable === true,
      retrying: parsed.retrying === true,
      confirmedAtMs: typeof parsed.confirmedAtMs === "number" ? parsed.confirmedAtMs : null,
      retryAfterMs: typeof parsed.retryAfterMs === "number" ? parsed.retryAfterMs : null,
      error: typeof parsed.error === "string" && parsed.error.trim().length > 0 ? parsed.error : null,
    };
  } catch {
    return { ...DEFAULT_STATUS };
  }
}

export function readAndroidPushStatus(): AndroidPushStatus | null {
  const bridge = androidPushBridge();
  if (typeof bridge?.getPushRegistrationStatus !== "function") return null;
  return parseAndroidPushStatus(bridge.getPushRegistrationStatus());
}

export function listenAndroidPushStatus(
  onChange: (status: AndroidPushStatus) => void,
): () => void {
  const bridge = androidPushBridge();
  if (typeof bridge?.getPushRegistrationStatus !== "function") {
    return () => {};
  }
  const emit = () => {
    onChange(parseAndroidPushStatus(bridge.getPushRegistrationStatus?.()));
  };
  emit();
  window.addEventListener("pax-android-push-status-changed", emit);
  return () => {
    window.removeEventListener("pax-android-push-status-changed", emit);
  };
}

export function retryAndroidPushRegistration(): void {
  androidPushBridge()?.retryPushRegistration?.();
}

export function shouldDeliverLocalAndroidFallback(
  delivery: MessageNotificationDelivery,
  status: AndroidPushStatus | null,
): boolean {
  if (delivery === "mobileLocal") return true;
  if (delivery === "mobilePush" && status !== null) {
    return !status.remoteAvailable;
  }
  return false;
}
