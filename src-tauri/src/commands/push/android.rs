use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[cfg(target_os = "android")]
use std::ptr;

#[cfg(target_os = "android")]
use jni::{
    objects::{JObject, JString},
    sys::jstring,
    JNIEnv,
};
use matrix_sdk::{
    config::RequestConfig,
    ruma::{
        api::{
            client::push::{set_pusher::v3::Request, PusherIds, PusherInit, PusherKind},
            error::{ErrorKind, RetryAfter},
        },
        push::HttpPusherData,
    },
    Client, HttpError,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(target_os = "android")]
use tokio::sync::Mutex;

#[cfg(target_os = "android")]
use super::push_gateway_url;
use super::{ensure_call_rule, notify_url, APP_DISPLAY_NAME, APP_ID};
#[cfg(target_os = "android")]
use crate::call_notifications::android::{app_state, runtime, saved_client, COLD_STORE};
use crate::{commands::pax_auth::atomic_write, voice_presence::now_ms};

#[cfg(target_os = "android")]
pub(crate) static REGISTRATION_LOCK: Mutex<()> = Mutex::const_new(());
const REFRESH_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReconcileOutcome {
    pub state: String,
    pub retry: bool,
    pub remote_available: bool,
    pub confirmed_at_ms: Option<u64>,
    pub retry_after_ms: Option<u64>,
    pub error: Option<String>,
}

impl ReconcileOutcome {
    fn unconfigured() -> Self {
        Self {
            state: "unconfigured".into(),
            retry: false,
            remote_available: false,
            confirmed_at_ms: None,
            retry_after_ms: None,
            error: None,
        }
    }

    fn pending() -> Self {
        Self {
            state: "pending".into(),
            retry: false,
            remote_available: false,
            confirmed_at_ms: None,
            retry_after_ms: None,
            error: None,
        }
    }

    fn registered(confirmed_at_ms: u64, retry: bool, retry_after_ms: Option<u64>) -> Self {
        Self {
            state: "registered".into(),
            retry,
            remote_available: true,
            confirmed_at_ms: Some(confirmed_at_ms),
            retry_after_ms,
            error: None,
        }
    }

    fn failed(retry: bool, retry_after_ms: Option<u64>, error: String) -> Self {
        Self {
            state: if retry { "retrying" } else { "failed" }.into(),
            retry,
            remote_available: false,
            confirmed_at_ms: None,
            retry_after_ms,
            error: Some(error),
        }
    }
}

// Store attempted tokens before sending the request. A timeout or process exit
// can happen after the homeserver accepts a pusher.
#[derive(Default, Deserialize, Serialize)]
struct Registration {
    pushkeys: Vec<String>,
    current: Option<RegisteredPusher>,
    retry_after_ms: u64,
    #[serde(default)]
    last_error: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct RegisteredPusher {
    pushkey: String,
    url: String,
    registered_at_ms: u64,
}

fn registration_path(base: &Path, client: &Client) -> Option<PathBuf> {
    let key = serde_json::to_vec(&(client.homeserver().as_str(), client.session_meta()?)).ok()?;
    let hash = Sha256::digest(key);
    Some(base.join(format!("android-pusher-{hash:x}.json")))
}

impl Registration {
    fn read(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(registration) => Ok(registration),
                Err(error) => {
                    log::warn!(
                        "[push] Resetting unreadable Android pusher registration state: {error}"
                    );
                    Ok(Self::default())
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        atomic_write(
            path,
            &serde_json::to_vec(self).map_err(|error| error.to_string())?,
        )
    }
}

fn pusher_ids(pushkey: String) -> PusherIds {
    PusherIds::new(pushkey, APP_ID.to_owned())
}

async fn send_pusher(client: &Client, request: Request) -> Result<(), HttpError> {
    client
        .send(request)
        .with_request_config(
            RequestConfig::new()
                .timeout(Duration::from_secs(5))
                .disable_retry(),
        )
        .await
        .map(|_| ())
}

async fn remove_pusher(client: &Client, pushkey: String) -> Result<(), HttpError> {
    match send_pusher(client, Request::delete(pusher_ids(pushkey))).await {
        Err(error) if matches!(error.client_api_error_kind(), Some(ErrorKind::NotFound)) => Ok(()),
        result => result,
    }
}

fn retry_after(error: &HttpError) -> Option<Duration> {
    let ErrorKind::LimitExceeded(limit) = error.client_api_error_kind()? else {
        return None;
    };
    limit.retry_after.map(|retry| match retry {
        RetryAfter::Delay(delay) => delay,
        RetryAfter::DateTime(deadline) => deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    })
}

fn should_retry(error: &HttpError) -> bool {
    match error.as_client_api_error() {
        Some(error) => {
            let status = error.status_code;
            status.is_server_error() || matches!(status.as_u16(), 408 | 429)
        }
        None => true,
    }
}

fn record_request_failure(
    path: &Path,
    registration: &mut Registration,
    error: &HttpError,
    clear_current_on_permanent: bool,
) -> Result<(bool, Option<u64>, String), String> {
    let message = error.to_string();
    log::warn!("[push] Could not reconcile the Android pusher: {message}");
    let retry = should_retry(error);
    let now = now_ms();
    let retry_after_deadline = retry_after(error).map(|delay| {
        let millis = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        now.saturating_add(millis)
    });
    if let Some(deadline) = retry_after_deadline {
        registration.retry_after_ms = deadline;
    } else if !retry {
        registration.retry_after_ms = 0;
    }
    if clear_current_on_permanent && !retry {
        registration.current = None;
    }
    registration.last_error = Some(message.clone());
    registration.save(path)?;
    let active_retry_after = (registration.retry_after_ms > now).then_some(registration.retry_after_ms);
    Ok((retry, active_retry_after, message))
}

async fn reconcile_with_client(
    base: &Path,
    gateway: Option<&str>,
    client: Option<&Client>,
    pushkey: String,
) -> Result<ReconcileOutcome, String> {
    if pushkey.is_empty() || pushkey.len() > 512 {
        return Ok(ReconcileOutcome::failed(
            false,
            None,
            "Invalid push token".into(),
        ));
    }
    let Some(gateway) = gateway else {
        return Ok(ReconcileOutcome::unconfigured());
    };
    let url = match notify_url(gateway) {
        Ok(url) => url,
        Err(error) => {
            log::error!("[push] {error}");
            return Ok(ReconcileOutcome::failed(false, None, error));
        }
    };
    let Some(client) = client else {
        return Ok(ReconcileOutcome::pending());
    };
    let Some(path) = registration_path(base, client) else {
        return Ok(ReconcileOutcome::pending());
    };
    let mut registration = Registration::read(&path)?;
    let now = now_ms();
    let fresh_confirmed_at = registration
        .current
        .as_ref()
        .filter(|pusher| {
            pusher.pushkey == pushkey
                && pusher.url == url
                && now.saturating_sub(pusher.registered_at_ms) < REFRESH_INTERVAL_MS
        })
        .map(|pusher| pusher.registered_at_ms);

    if now < registration.retry_after_ms {
        let deadline = Some(registration.retry_after_ms);
        return Ok(match fresh_confirmed_at {
            Some(confirmed_at) => ReconcileOutcome::registered(confirmed_at, true, deadline),
            None => ReconcileOutcome::failed(
                true,
                deadline,
                registration
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "Rate limited by homeserver".into()),
            ),
        });
    }

    let confirmed_at = if let Some(confirmed_at) = fresh_confirmed_at {
        confirmed_at
    } else {
        if !registration.pushkeys.contains(&pushkey) {
            registration.pushkeys.push(pushkey.clone());
            registration.save(&path)?;
        }
        let pusher = PusherInit {
            ids: pusher_ids(pushkey.clone()),
            app_display_name: APP_DISPLAY_NAME.into(),
            device_display_name: "Pax (Android)".into(),
            kind: PusherKind::Http(HttpPusherData::new(url.clone())),
            lang: "en".into(),
            profile_tag: None,
        };
        if let Err(error) = send_pusher(client, Request::post(pusher.into())).await {
            let (retry, retry_after_ms, message) =
                record_request_failure(&path, &mut registration, &error, true)?;
            return Ok(ReconcileOutcome::failed(retry, retry_after_ms, message));
        }
        let registered_at = now_ms();
        registration.current = Some(RegisteredPusher {
            pushkey: pushkey.clone(),
            url,
            registered_at_ms: registered_at,
        });
        registration.retry_after_ms = 0;
        registration.last_error = None;
        registration.save(&path)?;
        ensure_call_rule(client).await;
        registered_at
    };

    while let Some(old) = registration
        .pushkeys
        .iter()
        .find(|key| **key != pushkey)
        .cloned()
    {
        if let Err(error) = remove_pusher(client, old.clone()).await {
            let (retry, retry_after_ms, _message) =
                record_request_failure(&path, &mut registration, &error, false)?;
            return Ok(ReconcileOutcome::registered(
                confirmed_at,
                retry,
                retry_after_ms,
            ));
        }
        registration.pushkeys.retain(|key| key != &old);
        registration.save(&path)?;
    }

    Ok(ReconcileOutcome::registered(confirmed_at, false, None))
}

#[cfg(target_os = "android")]
async fn reconcile(base: &Path, pushkey: String) -> Result<ReconcileOutcome, String> {
    let gateway = push_gateway_url();
    if gateway.is_none() {
        return Ok(ReconcileOutcome::unconfigured());
    }
    let _registration = REGISTRATION_LOCK.lock().await;
    let store = COLD_STORE.lock().await;
    let (client, _cold_store) = if let Some(state) = app_state() {
        let client = state.client.lock().await.clone();
        drop(store);
        (client, None)
    } else {
        (saved_client(base).await, Some(store))
    };
    reconcile_with_client(base, gateway, client.as_ref(), pushkey).await
}

/// Called with REGISTRATION_LOCK held and before revoking the Matrix session.
pub(crate) async fn unregister(base: &Path, client: &Client, current_token: Option<String>) {
    let Some(path) = registration_path(base, client) else {
        return;
    };
    let mut pushkeys = match Registration::read(&path) {
        Ok(registration) => registration.pushkeys,
        Err(error) => {
            log::warn!("[push] Could not read the Android pusher registration: {error}");
            Vec::new()
        }
    };
    // Also remove the token from installations that predate native registration.
    if let Some(token) =
        current_token.filter(|token| !token.is_empty() && !pushkeys.contains(token))
    {
        pushkeys.push(token);
    }
    for pushkey in pushkeys {
        if let Err(error) = remove_pusher(client, pushkey).await {
            log::warn!("[push] Could not remove an Android pusher on sign-out: {error}");
        }
    }
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("[push] Could not remove the local Android pusher registration: {error}");
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_carter_pax_PaxPushJob_reconcile(
    mut env: JNIEnv<'_>,
    _this: JObject<'_>,
    base: JString<'_>,
    token: JString<'_>,
) -> jstring {
    let run = || -> Option<jstring> {
        let base = PathBuf::from(String::from(env.get_string(&base).ok()?));
        let token = String::from(env.get_string(&token).ok()?);
        let outcome = runtime()?.block_on(async {
            match tokio::time::timeout(Duration::from_secs(20), reconcile(&base, token)).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(error)) => {
                    log::warn!("[push] Android registration could not be completed: {error}");
                    ReconcileOutcome::failed(true, None, error)
                }
                Err(_) => ReconcileOutcome::failed(
                    true,
                    None,
                    "Push registration timed out".into(),
                ),
            }
        });
        let json = serde_json::to_string(&outcome).ok()?;
        Some(env.new_string(json).ok()?.into_raw())
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .ok()
        .flatten()
        .unwrap_or(ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
    };

    fn test_session() -> SavedSession {
        SavedSession {
            user_id: USER.to_owned(),
            device_id: "ANDROIDDEV".to_owned(),
            access_token: "test_token".to_owned(),
            refresh_token: None,
        }
    }

    fn set_pusher_route(server: &Server, status: u16, body: serde_json::Value) {
        server.state.lock().unwrap().route_overrides.insert(
            ("POST".into(), "/_matrix/client/v3/pushers/set".into()),
            (status, body),
        );
    }

    #[tokio::test]
    async fn server_failure_marks_remote_unavailable_and_retries_until_confirmed() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(
            &server,
            503,
            json!({ "errcode": "M_UNKNOWN", "error": "Gateway down" }),
        );
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;

        let failed = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(failed.state, "retrying");
        assert!(failed.retry);
        assert!(!failed.remote_available);
        assert!(failed.confirmed_at_ms.is_none());
        assert!(failed.error.is_some());

        set_pusher_route(&server, 200, json!({}));
        let registered = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(registered.state, "registered");
        assert!(!registered.retry);
        assert!(registered.remote_available);
        assert!(registered.confirmed_at_ms.is_some());
        assert!(registered.error.is_none());
    }

    #[tokio::test]
    async fn permanent_client_error_does_not_retry_and_leaves_remote_unavailable() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(
            &server,
            400,
            json!({ "errcode": "M_INVALID_PARAM", "error": "Bad pusher" }),
        );
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;

        let outcome = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.state, "failed");
        assert!(!outcome.retry);
        assert!(!outcome.remote_available);
        assert!(outcome.error.is_some());
    }

    #[tokio::test]
    async fn rate_limit_sets_retry_after_and_defers_until_deadline() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(
            &server,
            429,
            json!({
                "errcode": "M_LIMIT_EXCEEDED",
                "error": "Too many requests",
                "retry_after_ms": 60_000
            }),
        );
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;

        let first = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(first.state, "retrying");
        assert!(first.retry);
        assert!(!first.remote_available);
        assert!(first.retry_after_ms.is_some());

        // Even if the server would now succeed, the retry_after deadline defers the call.
        set_pusher_route(&server, 200, json!({}));
        let deferred = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(deferred.state, "retrying");
        assert!(deferred.retry);
        assert!(!deferred.remote_available);
    }

    #[tokio::test]
    async fn token_replacement_keeps_current_registered_when_old_cleanup_fails() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(&server, 200, json!({}));
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;

        let first = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-old".into(),
        )
        .await
        .unwrap();
        assert!(first.remote_available);

        // Register token-new, then seed a leftover old pushkey and fail its deletion.
        let rotated = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-new".into(),
        )
        .await
        .unwrap();
        assert_eq!(rotated.state, "registered");
        assert!(rotated.remote_available);
        assert!(!rotated.retry);

        let path = registration_path(&dir.0, &client).unwrap();
        let mut reg = Registration::read(&path).unwrap();
        reg.pushkeys.push("token-stale".into());
        reg.save(&path).unwrap();
        set_pusher_route(
            &server,
            503,
            json!({ "errcode": "M_UNKNOWN", "error": "cleanup failed" }),
        );

        let cleanup_retry = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-new".into(),
        )
        .await
        .unwrap();
        assert_eq!(cleanup_retry.state, "registered");
        assert!(cleanup_retry.remote_available);
        assert!(cleanup_retry.retry);
    }

    #[tokio::test]
    async fn corrupt_registration_file_recovers_cleanly() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(&server, 200, json!({}));
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;
        let path = registration_path(&dir.0, &client).unwrap();
        std::fs::write(&path, b"{not valid json").unwrap();

        let outcome = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.state, "registered");
        assert!(outcome.remote_available);
        assert!(!outcome.retry);
    }

    #[tokio::test]
    async fn unconfigured_gateway_reports_unconfigured() {
        let dir = TestDir::new();
        let outcome = reconcile_with_client(&dir.0, None, None, "token-1".into())
            .await
            .unwrap();
        assert_eq!(outcome.state, "unconfigured");
        assert!(!outcome.remote_available);
        assert!(!outcome.retry);
    }

    #[tokio::test]
    async fn unregister_removes_registration_file_on_sign_out() {
        let dir = TestDir::new();
        let server = Server::start().await;
        set_pusher_route(&server, 200, json!({}));
        let client = client_without_sync(&server.home, &dir.0, test_session()).await;

        let registered = reconcile_with_client(
            &dir.0,
            Some("https://push.example.org"),
            Some(&client),
            "token-1".into(),
        )
        .await
        .unwrap();
        assert!(registered.remote_available);

        let path = registration_path(&dir.0, &client).unwrap();
        assert!(path.exists());
        unregister(&dir.0, &client, Some("token-1".into())).await;
        assert!(!path.exists());
    }
}
