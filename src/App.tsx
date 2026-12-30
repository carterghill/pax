import "./App.css";
import { useState, useEffect, useRef, useMemo, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { restoreSession, type RestoreWait } from "./utils/restoreSession";
import MainLayout from "./layouts/MainLayout";
import { UserAvatarStoreProvider } from "./context/UserAvatarStore";
import { NotificationSettingsProvider } from "./context/NotificationSettingsContext";
import { IgnoredUsersProvider } from "./context/IgnoredUsersContext";
import { VoicePresenceProvider } from "./context/VoicePresenceContext";
import { DmPresenceProvider } from "./context/DmPresenceContext";
import { RoomMemberStoreProvider } from "./context/RoomMemberStore";
import { RoomDownloadsProvider } from "./context/RoomDownloadsContext";
import { useTheme } from "./theme/ThemeContext";
import { useRooms } from "./hooks/useRooms";
import { clearMessageCache, useMessageUpdates } from "./hooks/useMessages";
import { clearPersistedSpaceHomeCache } from "./utils/spaceHomeCache";
import { clearPersistedRoomsList } from "./utils/roomsCache";
import { getAndroidPushKey, setAndroidBadgeSessionActive } from "./utils/appBadge";
import { useExternalLinkInterceptor } from "./hooks/useExternalLinks";
import { listen } from "@tauri-apps/api/event";
import QuitConfirmDialog from "./components/QuitConfirmDialog";
import { homeserverUrlToHostname, localpartFromUserId, sanitizeSignupUsernameInput } from "./utils/matrix";
import { usePushNotifications } from "./hooks/usePushNotifications";
import { EncryptionProvider } from "./context/EncryptionContext";
import { MediaPreviewProvider } from "./context/MediaPreviewContext";
import EncryptionRecovery, { EncryptionSignOut } from "./components/EncryptionRecovery";
import AuthPrompt, { type Prompt } from "./components/AuthPrompt";
import { ThreadReadsProvider } from "./context/ThreadReadsContext";
import AuthModeSelector, { type AccountMode } from "./components/AuthModeSelector";
import Dialog from "./components/Dialog";
import PaxConversionForm from "./components/PaxConversionForm";
import RoomLinkPreview, { RoomLinkPreviewProvider } from "./components/RoomLinkPreview";
import { useRoomInviteLink } from "./hooks/useRoomInviteLink";

if (import.meta.env.DEV) {
  const w = window as unknown as { invoke: typeof invoke; listen: typeof listen };
  w.invoke = invoke;
  w.listen = listen;
}

interface AuthConfig {
  default_homeserver: string | null;
}

interface SignInMethods {
  homeserver: string;
  serverName: string | null;
  password: boolean;
  passwordSignup: boolean;
  paxSignup: boolean;
  sso: boolean;
  oauth: boolean;
  oauthSignup: boolean;
}

interface LoginDetails {
  homeserver: string;
  userId: string | null;
  rememberMe: boolean;
  message: string | null;
}

type RestoreError =
  | { kind: "noSavedLogin" }
  | { kind: "signedOut"; details: LoginDetails | null; message: string }
  | { kind: "unreadable" | "keychain"; message: string };

function App() {
  useMessageUpdates();
  const { palette, typography, spacing, resolvedColorScheme } = useTheme();

  useEffect(() => {
    // File drops that aren't handled by a composer must never open the file in the webview.
    function ignoreFileDrop(event: DragEvent) {
      const transfer = event.dataTransfer;
      if (!transfer?.types.includes("Files")) return;
      event.preventDefault();
      transfer.dropEffect = "none";
    }

    window.addEventListener("dragover", ignoreFileDrop);
    window.addEventListener("drop", ignoreFileDrop);
    return () => {
      window.removeEventListener("dragover", ignoreFileDrop);
      window.removeEventListener("drop", ignoreFileDrop);
    };
  }, []);

  useEffect(() => {
    const root = document.getElementById("root");
    document.documentElement.style.backgroundColor = palette.bgPrimary;
    document.body.style.backgroundColor = palette.bgPrimary;
    document.body.style.color = palette.textPrimary;
    document.body.style.fontFamily = typography.fontFamily;
    document.body.style.fontSize = `${typography.fontSizeBase}px`;
    if (root) {
      root.style.backgroundColor = palette.bgPrimary;
      root.style.color = palette.textPrimary;
    }
  }, [palette.bgPrimary, palette.textPrimary, typography.fontFamily, typography.fontSizeBase]);

  const authStyles = useMemo(
    () => ({
      container: {
        position: "relative" as const,
        display: "flex",
        flexDirection: "column" as const,
        alignItems: "center",
        justifyContent: "safe center",
        height: "100%",
        overflowY: "auto" as const,
        width: "100%",
        padding: spacing.unit * 5,
        gap: spacing.unit * 4,
        backgroundColor: palette.bgPrimary,
        color: palette.textPrimary,
        fontFamily: typography.fontFamily,
      },
      logoWrap: {
        width: 80,
        height: 80,
        borderRadius: "50%",
        backgroundColor: palette.accent,
        marginBottom: spacing.unit,
        overflow: "hidden",
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        flexShrink: 0,
      },
      logoImg: {
        width: "100%",
        height: "100%",
        objectFit: "contain" as const,
        display: "block",
      },
      signingIn: {
        color: palette.textSecondary,
        fontSize: typography.fontSizeBase,
      },
      tabRow: {
        display: "flex",
        gap: 0,
        borderRadius: spacing.unit * 2,
        overflow: "hidden",
        border: `1px solid ${palette.border}`,
      },
      tab: {
        padding: `${spacing.unit * 2}px ${spacing.unit * 6}px`,
        background: "transparent",
        color: palette.textSecondary,
        border: "none",
        cursor: "pointer",
        fontSize: typography.fontSizeBase,
        fontWeight: typography.fontWeightMedium,
        transition: "background 0.15s, color 0.15s",
      },
      tabActive: {
        padding: `${spacing.unit * 2}px ${spacing.unit * 6}px`,
        background: palette.accent,
        color: "#fff",
        border: "none",
        cursor: "pointer",
        fontSize: typography.fontSizeBase,
        fontWeight: typography.fontWeightBold,
      },
      form: {
        display: "flex",
        flexDirection: "column" as const,
        gap: spacing.unit * 2 + spacing.unit / 2,
        width: "100%",
        maxWidth: 340,
      },
      input: {
        padding: `${spacing.unit * 2 + spacing.unit / 2}px ${spacing.unit * 3}px`,
        borderRadius: spacing.unit * 1.5,
        border: `1px solid ${palette.border}`,
        background: palette.bgTertiary,
        color: palette.textPrimary,
        fontSize: typography.fontSizeBase,
        outline: "none",
      },
      checkboxLabel: {
        display: "flex",
        alignItems: "center",
        gap: spacing.unit * 2,
        cursor: "pointer",
        color: palette.textSecondary,
        fontSize: typography.fontSizeSmall,
      },
      button: {
        padding: `${spacing.unit * 2 + spacing.unit / 2}px`,
        borderRadius: spacing.unit * 1.5,
        border: "none",
        background: palette.accent,
        color: "#fff",
        fontSize: typography.fontSizeBase,
        fontWeight: typography.fontWeightBold,
        cursor: "pointer",
        marginTop: spacing.unit,
        transition: "background-color 0.15s, opacity 0.15s",
      },
      error: {
        color: resolvedColorScheme === "dark" ? "#f38ba8" : "#c62828",
        fontSize: typography.fontSizeSmall,
        textAlign: "center" as const,
        marginTop: spacing.unit,
      },
      usernameHint: {
        color: palette.textSecondary,
        fontSize: typography.fontSizeSmall,
        lineHeight: 1.45,
        margin: 0,
      },
      usernamePreview: {
        color: palette.textSecondary,
        fontSize: typography.fontSizeSmall,
        lineHeight: 1.45,
        margin: 0,
        fontFamily:
          'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace',
        wordBreak: "break-all" as const,
      },
    }),
    [palette, typography, spacing, resolvedColorScheme],
  );

  const [homeserver, setHomeserver] = useState("");
  const [username, setUsername] = useState("");
  const prefilledLoginRef = useRef<{ homeserver: string; userId: string } | null>(null);
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [serverInput, setServerInput] = useState("");
  const [methods, setMethods] = useState<SignInMethods | null>(null);
  const [prompt, setPrompt] = useState<Prompt | null>(null);
  const [checkingServer, setCheckingServer] = useState(false);
  const [serverError, setServerError] = useState<string | null>(null);
  const [userId, setUserId] = useState<string | null>(null);
  const [assignedId, setAssignedId] = useState<string | null>(null);
  const [rememberMe, setRememberMe] = useState(false);
  const [savedLoginUnreadable, setSavedLoginUnreadable] = useState(false);
  const [keychainMessage, setKeychainMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const authBusyRef = useRef(false);
  const [authProgress, setAuthProgress] = useState<string | null>(null);
  const [accountMode, setAccountMode] = useState<AccountMode>("pax-password");
  const autoLoginAttemptedRef = useRef(false);
  const syncStartedRef = useRef(false);
  const [autoLoggingIn, setAutoLoggingIn] = useState(true);
  const [restoreWait, setRestoreWait] = useState<RestoreWait | null>(null);

  const [tab, setTab] = useState<"login" | "signup">("login");
  const [authConfig, setAuthConfig] = useState<AuthConfig | null>(null);
  const [quitConfirmOpen, setQuitConfirmOpen] = useState(false);
  const [conversionOpen, setConversionOpen] = useState(false);
  const [conversionError, setConversionError] = useState<string | null>(null);
  const roomLink = useRoomInviteLink();
  const { invite, error: inviteError, loading: inviteLoading, dismiss: dismissInvite } = roomLink;
  const [joinedInviteRoomId, setJoinedInviteRoomId] = useState<string | null>(null);
  const clearJoinedInviteRoom = useCallback(() => setJoinedInviteRoomId(null), []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listen("app-close-request", async () => {
      try {
        const pref = await invoke<string | null>("get_close_window_preference");
        if (pref === "minimize_tray") {
          await invoke("hide_main_window");
          return;
        }
        if (pref === "quit") {
          await invoke("exit_app");
          return;
        }
      } catch (e) {
        console.error(e);
      }
      if (!cancelled) setQuitConfirmOpen(true);
    }).then((fn) => {
      if (!cancelled) unlisten = fn;
      else fn();
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // Open all external (http/https) link clicks in the system browser.
  useExternalLinkInterceptor();

  // Fetch auth config from backend (env-driven defaults)
  useEffect(() => {
    invoke<AuthConfig>("get_auth_config").then((cfg) => {
      setAuthConfig(cfg);
    }).catch(() => {
      setAuthConfig({ default_homeserver: null });
    });
  }, []);

  useEffect(() => {
    const unlisten = listen<string>("auth-progress", ({ payload }) => {
      if (authBusyRef.current) setAuthProgress(payload);
    });
    return () => { void unlisten.then((stop) => stop()); };
  }, []);

  useEffect(() => {
    const subscription = listen<Prompt>("auth-prompt", ({ payload }) => {
      setPrompt(payload);
    });
    const ended = listen<string>("auth-prompt-ended", ({ payload }) => {
      setPrompt(current => current?.reply === payload ? null : current);
    });
    return () => {
      void subscription.then(stop => stop());
      void ended.then(stop => stop());
    };
  }, []);

  const discover = useCallback(async (input: string) => {
    setCheckingServer(true);
    setServerError(null);
    try {
      const result = await invoke<SignInMethods>("discover_homeserver", { input });
      setHomeserver(result.homeserver);
      setMethods(result);
      setAccountMode(result.paxSignup ? "pax-password" : "matrix-password");
      if (input.trim().startsWith("@")) {
        prefilledLoginRef.current = null;
        setUsername(input.trim());
      }
    } catch (e) { setServerError(String(e)); }
    finally { setCheckingServer(false); }
  }, []);

  useEffect(() => {
    if (!autoLoggingIn && !keychainMessage && !userId && authConfig?.default_homeserver && !methods && !serverError && !checkingServer) {
      void discover(authConfig.default_homeserver);
    }
  }, [authConfig, userId, autoLoggingIn, keychainMessage, methods, serverError, checkingServer, discover]);

  function changeServer() {
    setMethods(null);
    setServerError(null);
    setError(null);
    setPassword("");
    setConfirmPassword("");
    setUsername("");
    setTab("login");
    prefilledLoginRef.current = null;
  }

  const showSignedOut = useCallback(() => {
    setAndroidBadgeSessionActive(false);
    syncStartedRef.current = false;
    clearMessageCache();
    clearPersistedSpaceHomeCache();
    clearPersistedRoomsList();
    setPassword("");
    setConfirmPassword("");
    setUserId(null);
    setAssignedId(null);
    setMethods(null);
    setServerInput("");
    setServerError(null);
    setJoinedInviteRoomId(null);
    setTab("login");
  }, []);

  const prefillUsername = useCallback(({ homeserver, userId }: LoginDetails) => {
    prefilledLoginRef.current = userId ? { homeserver, userId } : null;
    setUsername(userId ? localpartFromUserId(userId) : "");
  }, []);

  function loginIdentifier() {
    const saved = prefilledLoginRef.current;
    // For the unchanged prefill, keep the exact account ID and its homeserver together.
    if (saved && saved.homeserver.replace(/\/+$/, "") === homeserver.replace(/\/+$/, "")) {
      return saved.userId;
    }
    return username.trim();
  }

  useEffect(() => {
    const unlisten = listen<LoginDetails>("session-ended", ({ payload }) => {
      showSignedOut();
      setServerInput(payload.homeserver);
      prefillUsername(payload);
      setRememberMe(payload.rememberMe);
      setError(payload.message);
    });
    return () => { void unlisten.then((stop) => stop()); };
  }, [prefillUsername, showSignedOut]);

  const enterSession = useCallback(async (id: string) => {
    setSavedLoginUnreadable(false);
    setUserId(id);
    if (syncStartedRef.current) return;
    syncStartedRef.current = true;
    try {
      await invoke("start_sync");
    } catch (error) {
      showSignedOut();
      throw error;
    }
  }, [showSignedOut]);

  async function handleBrowser(oauth: boolean) {
    if (authBusyRef.current) return;
    authBusyRef.current = true;
    setLoading(true);
    setError(null);
    setPassword("");
    setConfirmPassword("");
    setAuthProgress(null);
    try {
      const id = await invoke<string>("browser_login", {
        homeserver, oauth, signup: tab === "signup", persistSession: rememberMe,
      });
      await enterSession(id);
    } catch (e) { setError(String(e)); }
    finally {
      setPrompt(null);
      setLoading(false);
      authBusyRef.current = false;
    }
  }

  async function handleLogin() {
    if (authBusyRef.current) return;
    if (!username.trim() || !password) { setError("Username and password are required"); return; }
    const identifier = loginIdentifier();
    if (methods?.serverName && identifier.startsWith("@") && !identifier.endsWith(":" + methods.serverName)) {
      setError("This Matrix ID belongs to another homeserver. Check the account domain.");
      return;
    }
    authBusyRef.current = true;
    setAuthProgress(null);
    setLoading(true);
    setError(null);
    try {
      const id = await invoke<string>("login", {
        homeserver,
        username: identifier,
        serverName: methods?.serverName,
        password,
        persistSession: rememberMe,
      });
      await enterSession(id);
      setPassword("");
      setConfirmPassword("");
    } catch (e) {
      if (String(e).startsWith("PAX_CONVERSION_PENDING:")) {
        setConversionOpen(true); setConversionError(null); setPassword("");
      } else { setError(String(e)); }
    }
    setLoading(false);
    authBusyRef.current = false;
  }

  async function resumeConversion(currentPassword: string, newPassword: string) {
    if (authBusyRef.current) return;
    authBusyRef.current = true; setLoading(true); setConversionError(null);
    try {
      const id = await invoke<string>("resume_pax_conversion", {
        homeserver, username: loginIdentifier(), serverName: methods?.serverName, currentPassword, newPassword, persistSession: rememberMe,
      });
      await enterSession(id);
      setConversionOpen(false); setPassword("");
    } catch (e) { setConversionError(String(e)); throw e; }
    finally { authBusyRef.current = false; setLoading(false); }
  }

  async function handleRegister() {
    if (authBusyRef.current) return;
    if (password !== confirmPassword) {
      setError("Passwords do not match");
      return;
    }
    if (!password) {
      setError("Password is required");
      return;
    }
    if (!username) {
      setError("Username is required");
      return;
    }
    if (accountMode === "pax-password" && Array.from(password).length < 12) {
      setError("Use at least 12 characters for your Pax password. A few unrelated words work well.");
      return;
    }
    authBusyRef.current = true;
    setAuthProgress(null);
    setLoading(true);
    setError(null);
    let registeredId: string | undefined;
    try {
      registeredId = await invoke<string>("register", {
        homeserver,
        username,
        password,
        accountMode,
        persistSession: rememberMe,
        serverName: methods?.serverName,
      });
      await enterSession(registeredId);
      if (localpartFromUserId(registeredId) !== username) setAssignedId(registeredId);
      setPassword("");
      setConfirmPassword("");
    } catch (e) {
      const pending = e && typeof e === "object" && "userId" in e && typeof e.userId === "string"
        && "message" in e && typeof e.message === "string" ? e : null;
      const id = registeredId ?? pending?.userId;
      if (typeof id === "string") {
        // The homeserver has already created the account. Do not submit the
        // original name again, even if the user opted out of saved sessions.
        prefilledLoginRef.current = null;
        setTab("login");
        setUsername(id);
        setPassword("");
        setConfirmPassword("");
        setError(`Your account ${id} was created. ${pending?.message ?? String(e)} Sign in on this device with the same password to continue.`);
      } else {
        setError(String(e));
      }
    }
    setPrompt(null);
    setLoading(false);
    authBusyRef.current = false;
  }

  async function handleSignOut() {
    setAndroidBadgeSessionActive(false);
    try {
      await invoke("logout", { androidPushKey: getAndroidPushKey() });
      setError(null);
    } catch (error) {
      setError(String(error));
    } finally {
      prefilledLoginRef.current = null;
      showSignedOut();
    }
  }

  useEffect(() => {
    if (!restoreWait) return;
    const retry = () => restoreWait.resume(true);
    const timer = restoreWait.delayMs === null ? undefined : window.setTimeout(retry, restoreWait.delayMs);
    window.addEventListener("online", retry);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("online", retry);
    };
  }, [restoreWait]);

  const restoreLogin = useCallback(async (allowKeychainPrompt: boolean) => {
    if (authBusyRef.current) return;
    authBusyRef.current = true;
    setAutoLoggingIn(true);
    setKeychainMessage(null);
    setError(null);
    try {
      const id = await restoreSession(async () => {
        setRestoreWait(null);
        try {
          return await invoke<string>("restore_session", { allowKeychainPrompt });
        } catch (error) {
          const failure = error as RestoreError | null;
          if (failure?.kind === "signedOut" && failure.message === "PAX_RESTORE_UNAVAILABLE") {
            const creds = failure.details;
            if (creds) {
              if (!authConfig?.default_homeserver) setServerInput(creds.homeserver);
              setRememberMe(creds.rememberMe);
              if (creds.userId) prefillUsername(creds);
            }
            throw failure.message;
          }
          throw error;
        }
      }, setRestoreWait);
      if (id !== null) await enterSession(id);
    } catch (e) {
      if (!e || typeof e !== "object" || !("kind" in e)) {
        setError(String(e));
        return;
      }
      const failure = e as RestoreError;
      if (failure.kind === "noSavedLogin") return;
      if (failure.kind === "keychain") {
        setKeychainMessage(failure.message);
      } else if (failure.kind === "unreadable") {
        setSavedLoginUnreadable(true);
        setError(failure.message);
      } else if (failure.kind === "signedOut") {
        const creds = failure.details;
        if (!creds) {
          setError(failure.message);
          return;
        }
        if (!authConfig?.default_homeserver) setServerInput(creds.homeserver);
        setRememberMe(creds.rememberMe);
        if (creds.userId) {
          prefillUsername(creds);
          if (failure.message.startsWith("PAX_CONVERSION_PENDING:")) {
            setConversionOpen(true);
          } else {
            setError(creds.message ?? failure.message);
          }
        }
      }
    } finally {
      authBusyRef.current = false;
      setRestoreWait(null);
      setAutoLoggingIn(false);
    }
  }, [authConfig, enterSession, prefillUsername]);

  useEffect(() => {
    if (autoLoginAttemptedRef.current || userId || !authConfig) return;
    autoLoginAttemptedRef.current = true;
    void restoreLogin(false);
  }, [userId, authConfig, restoreLogin]);

  async function forgetUnreadableLogin() {
    if (authBusyRef.current) return;
    authBusyRef.current = true;
    setLoading(true);
    try {
      await invoke("clear_saved_credentials");
      setSavedLoginUnreadable(false);
      setRememberMe(false);
      setError(null);
    } catch (error) {
      setError(String(error));
    } finally {
      setLoading(false);
      authBusyRef.current = false;
    }
  }

  function switchTab(newTab: "login" | "signup") {
    if (authBusyRef.current) return;
    if (newTab === tab) return;
    setTab(newTab);
    setPassword("");
    setConfirmPassword("");
    setError(null);
    if (newTab === "signup") {
      prefilledLoginRef.current = null;
      setUsername((u) => sanitizeSignupUsernameInput(localpartFromUserId(u)));
    }
  }

  const signupHomeserverHost = methods?.serverName;
  const showPassword = tab === "login" ? methods?.password : methods?.passwordSignup;
  const showOAuth = tab === "login" ? methods?.oauth : methods?.oauthSignup;
  const showSignup = methods?.passwordSignup || methods?.oauthSignup || methods?.sso;

  const quitOverlay =
    quitConfirmOpen ? (
      <QuitConfirmDialog onClose={() => setQuitConfirmOpen(false)} />
    ) : null;

  const authPrompt = prompt && <AuthPrompt key={prompt.reply} prompt={prompt}
    onDone={() => setPrompt(current => current === prompt ? null : current)} />;

  if (userId) {
    // `useRooms` primes the `UserAvatarStore` from the get_rooms
    // response, so it MUST run inside `<UserAvatarStoreProvider>` —
    // `useUserAvatarStoreOptional()` in App's own scope returns null
    // (the provider doesn't exist yet at that level) and the
    // priming path silently no-ops. Split out into a child
    // component so hooks run in the right context.
    return (
      <>
        <EncryptionProvider key={userId} userId={userId}>
        <MediaPreviewProvider key={userId} userId={userId}>
        <ThreadReadsProvider userId={userId}>
        <UserAvatarStoreProvider userId={userId}>
          <NotificationSettingsProvider>
            <VoicePresenceProvider>
              <RoomMemberStoreProvider>
                <RoomDownloadsProvider>
                  <IgnoredUsersProvider userId={userId}>
                    <DmPresenceProvider viewerId={userId}>
                      <AuthedApp
                        userId={userId}
                        onSignOut={handleSignOut}
                        loadingStyles={authStyles}
                        joinedInviteRoomId={joinedInviteRoomId}
                        onLinkedRoomOpen={setJoinedInviteRoomId}
                        onInviteRoomOpened={clearJoinedInviteRoom}
                        roomLink={roomLink}
                      />
                    </DmPresenceProvider>
                  </IgnoredUsersProvider>
                </RoomDownloadsProvider>
              </RoomMemberStoreProvider>
            </VoicePresenceProvider>
          </NotificationSettingsProvider>
        </UserAvatarStoreProvider>
        </ThreadReadsProvider>
        </MediaPreviewProvider>
        <EncryptionRecovery userId={userId} />
        </EncryptionProvider>
        {assignedId === userId && (
          <Dialog aria-labelledby="assigned-id-title" onClose={() => setAssignedId(null)} style={{ width: 420, padding: 24 }}>
            <h2 id="assigned-id-title">Your Matrix ID</h2>
            <p>Your homeserver assigned a different username. Use this ID to sign in again.</p>
            <p style={{ ...authStyles.usernamePreview, userSelect: "text" }}>{assignedId}</p>
            <button type="button" style={authStyles.button} onClick={() => setAssignedId(null)}>Continue</button>
          </Dialog>
        )}
        {authPrompt}
        {quitOverlay}
      </>
    );
  }

  if (autoLoggingIn || keychainMessage) {
    return (
      <>
        <div style={authStyles.container}>
          <div style={authStyles.logoWrap}>
            <img src="/logoWhiteAlt.png" alt="pax" style={authStyles.logoImg} />
          </div>
          {keychainMessage ? (
            <div style={{ ...authStyles.form, textAlign: "center" }}>
              <p style={authStyles.usernameHint}>
                {keychainMessage} Your saved login and encrypted messages use separate keys.
                macOS may ask you to approve each one.
              </p>
              <button type="button" style={authStyles.button} onClick={() => void restoreLogin(true)}>
                Unlock saved login
              </button>
              <button type="button" style={authStyles.tab} onClick={() => setKeychainMessage(null)}>
                Back to sign in
              </button>
            </div>
          ) : restoreWait ? (
            <div style={authStyles.form}>
              <p role="status" style={{ ...authStyles.usernameHint, textAlign: "center" }}>
                Pax couldn’t verify your saved session with the homeserver.{" "}
                {restoreWait.delayMs === null
                  ? "Check your connection and try again."
                  : `Retrying in ${restoreWait.delayMs / 1000} s…`}
              </p>
              <button type="button" style={authStyles.button} onClick={() => restoreWait.resume(true)}>Try again</button>
              <button type="button" style={authStyles.tab} onClick={() => restoreWait.resume(false)}>Sign in manually</button>
            </div>
          ) : <p style={authStyles.signingIn}>Signing in...</p>}
        </div>
        {quitOverlay}
      </>
    );
  }

  return (
    <>
    <div style={authStyles.container}>
      <div style={authStyles.logoWrap}>
        <img src="/logoWhiteAlt.png" alt="pax" style={authStyles.logoImg} />
      </div>

      {methods && (
        <div style={{ ...authStyles.usernameHint, textAlign: "center", overflowWrap: "anywhere" }}>
          <strong>{methods.serverName ?? homeserverUrlToHostname(homeserver)}</strong>
          {methods.serverName && methods.serverName !== homeserverUrlToHostname(homeserver) && <div>{homeserver}</div>}
          {!authConfig?.default_homeserver && <button type="button" disabled={loading} onClick={changeServer}
            style={{ ...authStyles.tab, padding: "4px 10px", fontSize: "inherit", color: palette.accent }}>Change</button>}
        </div>
      )}
      {methods && showSignup && <div style={authStyles.tabRow}>
        <button
          type="button"
          disabled={loading}
          style={tab === "login" ? authStyles.tabActive : authStyles.tab}
          onClick={() => switchTab("login")}
        >
          Sign in
        </button>
        <button
          type="button"
          disabled={loading}
          style={tab === "signup" ? authStyles.tabActive : authStyles.tab}
          onClick={() => switchTab("signup")}
        >
          Create account
        </button>
      </div>}

      <div style={authStyles.form}>
        {(invite || inviteError || inviteLoading) && (
          <section aria-label="Shared room" style={{
            border: `1px solid ${palette.border}`, borderRadius: spacing.unit * 2,
            padding: spacing.unit * 3, display: "grid", gap: spacing.unit * 2,
          }}>
            {inviteLoading && <p role="status" style={authStyles.usernameHint}>Opening link…</p>}
            {inviteError && <p role="alert" style={{ ...authStyles.error, margin: 0 }}>{inviteError}</p>}
            {invite && (
              <p style={{ ...authStyles.usernameHint, overflowWrap: "anywhere" }}>
                Sign in with your Matrix account to open <strong>{invite.roomId}</strong>.
              </p>
            )}
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              <button type="button" disabled={loading} style={authStyles.tab} onClick={() => dismissInvite()}>Dismiss</button>
            </div>
          </section>
        )}
        {!methods ? (
          <form style={authStyles.form} onSubmit={(e) => {
            e.preventDefault();
            if (!checkingServer) void discover(authConfig?.default_homeserver || serverInput);
          }}>
            {!authConfig?.default_homeserver && <>
              <label htmlFor="homeserver" style={{ fontWeight: 600 }}>Homeserver</label>
              <input id="homeserver" style={authStyles.input} placeholder="example.org or @you:example.org"
                disabled={checkingServer} required autoCapitalize="none" spellCheck={false} autoComplete="off"
                value={serverInput} onChange={e => { setServerInput(e.target.value); setServerError(null); }} />
              <p style={authStyles.usernameHint}>Enter your account domain, full Matrix ID or HTTPS homeserver URL.</p>
            </>}
            {serverError && <p role="alert" style={authStyles.error}>{serverError}</p>}
            {checkingServer || (authConfig?.default_homeserver && !serverError)
              ? <p role="status" style={{ ...authStyles.usernameHint, textAlign: "center" }}>Checking sign-in options…</p>
              : <button type="submit" style={authStyles.button}>{serverError ? "Try again" : "Continue"}</button>}
          </form>
        ) : <>
          {showPassword && <>
            <input
              style={authStyles.input}
              placeholder={
                tab === "signup"
                  ? "Username (one word — e.g. janedoe)"
                  : methods.serverName ? "Username or Matrix ID" : "Full Matrix ID"
              }
              value={username}
              aria-label="Username"
              autoComplete="username"
              autoCapitalize="none"
              spellCheck={false}
              disabled={loading}
              onChange={(e) => {
                prefilledLoginRef.current = null;
                setUsername(
                  tab === "signup"
                    ? sanitizeSignupUsernameInput(e.target.value)
                    : e.target.value,
                );
              }}
              onKeyDown={(e) => {
                if (tab === "signup" && e.key === " ") {
                  e.preventDefault();
                  return;
                }
                if (e.key === "Enter" && tab === "login") handleLogin();
              }}
            />
            {tab === "signup" && (
              <>
                <p style={authStyles.usernameHint}>
                  Use lowercase letters, numbers and{" "}
                  <span style={authStyles.usernamePreview}>. _ = - / +</span>
                </p>
                {username && signupHomeserverHost ? (
                  <p style={authStyles.usernamePreview}>
                    Requested ID <bdi>@{username}:{signupHomeserverHost}</bdi>
                  </p>
                ) : null}
              </>
            )}
            <input
              style={authStyles.input}
              type="password"
              placeholder="Password"
              aria-label="Password"
              autoComplete={tab === "signup" ? "new-password" : "current-password"}
              disabled={loading}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && tab === "login") handleLogin();
              }}
            />

            {tab === "signup" && (
              <>
                <input
                  style={authStyles.input}
                  type="password"
                  placeholder="Confirm Password"
                  aria-label="Confirm password"
                  autoComplete="new-password"
                  disabled={loading}
                  value={confirmPassword}
                  onChange={(e) => setConfirmPassword(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") handleRegister();
                  }}
                />
                {methods.paxSignup && <AuthModeSelector value={accountMode} onChange={setAccountMode} disabled={loading} />}
              </>
            )}
          </>}

          {(showPassword || showOAuth || methods.sso) && (
            <label style={authStyles.checkboxLabel}>
              <input
                type="checkbox"
                disabled={loading}
                checked={rememberMe}
                onChange={(e) => setRememberMe(e.target.checked)}
              />
              <span>Remember me</span>
            </label>
          )}

          {showPassword && <button type="button" style={{ ...authStyles.button, opacity: loading ? 0.7 : 1 }}
            onClick={() => void (tab === "login" ? handleLogin() : handleRegister())} disabled={loading}>
            {tab === "login" ? "Sign in" : "Create account"}
          </button>}
          {showPassword && (methods.sso || showOAuth) && <span style={{ ...authStyles.usernameHint, textAlign: "center" }}>or</span>}
          {(showOAuth || methods.sso) && <>
            {showOAuth && <button type="button" disabled={loading} onClick={() => void handleBrowser(true)}
              style={{ ...authStyles.button, ...(showPassword ? { background: palette.bgTertiary, color: palette.textPrimary } : {}) }}>
              {tab === "login" ? "Continue with OAuth" : "Create account with OAuth"}
            </button>}
            {methods.sso && <button type="button" disabled={loading} onClick={() => void handleBrowser(false)}
              style={{ ...authStyles.button, ...(showPassword || showOAuth ? { background: palette.bgTertiary, color: palette.textPrimary } : {}) }}>
              {tab === "login" ? "Continue with SSO" : "Create account with SSO"}
            </button>}
          </>}
          {loading && <span role="status" style={{ ...authStyles.usernameHint, textAlign: "center" }}>{authProgress ?? "Connecting…"}</span>}
        </>}
        {authPrompt}
        {error && <p role="alert" style={authStyles.error}>{error}</p>}
        {savedLoginUnreadable && <details style={authStyles.usernameHint}>
          <summary>Can’t open your saved login?</summary>
          <p>Unlock your system credential store and try again. If the key is lost, you can forget the saved login on this device. You may need your recovery key to read older messages.</p>
          <button type="button" disabled={loading} onClick={() => void forgetUnreadableLogin()}
            style={{ ...authStyles.tab, color: palette.textPrimary }}>Forget saved login</button>
        </details>}
        {tab === "signup" && error?.startsWith("This account was already created.") && (
          <button type="button" disabled={loading} onClick={() => switchTab("login")}
            style={{ ...authStyles.tab, color: palette.textPrimary }}>Sign in to finish setup</button>
        )}
      </div>
    </div>
    {quitOverlay}
    {conversionOpen && <Dialog aria-labelledby="pax-conversion-title" onClose={() => { if (!loading) setConversionOpen(false); }} style={{ width: 480, padding: 24 }}>
      <PaxConversionForm pending busy={loading} error={conversionError} onSubmit={resumeConversion} onClose={() => setConversionOpen(false)} />
    </Dialog>}
    </>
  );
}

type LoadingStyles = {
  container: React.CSSProperties;
  logoWrap: React.CSSProperties;
  logoImg: React.CSSProperties;
  signingIn: React.CSSProperties;
};

/**
 * Authenticated-session shell.
 *
 * This component exists so `useRooms` runs inside
 * `<UserAvatarStoreProvider>` — the provider is rendered by `App`,
 * which means hooks in `App` itself live *outside* the provider's
 * context. Without this split, `useUserAvatarStoreOptional()` in
 * `useRooms` returns null and the `primeDmPeerAvatars` fast-path
 * silently does nothing; every DM avatar then has to go through the
 * `requestFetch` fallback, which causes the frame-or-two initials
 * flash on every warm restart.
 */
function AuthedApp({
  userId,
  onSignOut,
  loadingStyles,
  joinedInviteRoomId,
  onLinkedRoomOpen,
  onInviteRoomOpened,
  roomLink,
}: {
  userId: string;
  onSignOut: () => void;
  loadingStyles: LoadingStyles;
  joinedInviteRoomId: string | null;
  onLinkedRoomOpen: (roomId: string) => void;
  onInviteRoomOpened: () => void;
  roomLink: ReturnType<typeof useRoomInviteLink>;
}) {
  const {
    rooms,
    spaces,
    roomsBySpace, childrenBySpace,
    getRoom,
    fetchRooms,
    markInviteSeen,
    upsertOptimisticRoom,
    initialLoadComplete,
  } = useRooms(userId);

  useEffect(() => {
    if (joinedInviteRoomId) void fetchRooms();
  }, [fetchRooms, joinedInviteRoomId]);

  useEffect(() => {
    setAndroidBadgeSessionActive(true);
  }, [userId]);

  // iOS push tokens are registered through the WebView.
  const { unregisterPush } = usePushNotifications({ userId });
  const [signOutRequested, setSignOutRequested] = useState(false);
  const { invite, error, loading, dismiss } = roomLink;
  const openRoom = useCallback((roomId: string) => {
    dismiss();
    onLinkedRoomOpen(roomId);
  }, [dismiss, onLinkedRoomOpen]);

  // Wrap the sign-out handler to unregister the pusher first.
  const handleSignOut = useCallback(async () => {
    await unregisterPush();
    onSignOut();
  }, [onSignOut, unregisterPush]);

  if (!initialLoadComplete) {
    return (
      <div style={loadingStyles.container}>
        <div style={loadingStyles.logoWrap}>
          <img src="/logoWhiteAlt.png" alt="pax" style={loadingStyles.logoImg} />
        </div>
        <p style={loadingStyles.signingIn}>Loading rooms...</p>
      </div>
    );
  }

  return (
    <>
    <RoomLinkPreviewProvider key={userId} getRoom={getRoom} openRoom={openRoom}>
      <MainLayout
        userId={userId}
        onSignOut={() => setSignOutRequested(true)}
        rooms={{ rooms, spaces, roomsBySpace, childrenBySpace, getRoom, fetchRooms, markInviteSeen, upsertOptimisticRoom }}
        joinedInviteRoomId={joinedInviteRoomId}
        onInviteRoomOpened={onInviteRoomOpened}
      />
      {(invite || error || loading) && (
        <Dialog aria-labelledby="room-link-title" onClose={() => dismiss()} style={{ width: 410, padding: 20 }}>
          <h2 id="room-link-title" style={{ marginTop: 0 }}>Open Matrix room</h2>
          {loading && <p role="status">Opening link…</p>}
          {error && <p role="alert">{error}</p>}
          {invite && <RoomLinkPreview url={invite.url} allowUnknownJoin />}
          <div style={{ display: "flex", justifyContent: "flex-end", gap: 8, marginTop: 14 }}>
            {error && <button type="button" disabled>Link unavailable</button>}
            <button type="button" onClick={() => dismiss()}>Close</button>
          </div>
        </Dialog>
      )}
    </RoomLinkPreviewProvider>
    {signOutRequested && <EncryptionSignOut onCancel={() => setSignOutRequested(false)} onSignOut={handleSignOut} />}
    </>
  );
}

export default App;
