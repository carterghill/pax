package com.carter.pax

import android.content.Context
import org.json.JSONObject

internal data class ReconcileResult(
    val state: String,
    val retry: Boolean,
    val remoteAvailable: Boolean,
    val confirmedAtMs: Long?,
    val retryAfterMs: Long?,
    val error: String?,
)

internal data class StoredPushStatus(
    val state: String,
    val remoteAvailable: Boolean,
    val retrying: Boolean,
    val confirmedAtMs: Long?,
    val retryAfterMs: Long?,
    val error: String?,
    val confirmedToken: String?,
)

internal data class PushRegistrationSnapshot(
    val state: String,
    val remoteAvailable: Boolean,
    val retrying: Boolean,
    val confirmedAtMs: Long?,
    val retryAfterMs: Long?,
    val error: String?,
) {
    fun toJsonString(): String = JSONObject().apply {
        put("state", state)
        put("remoteAvailable", remoteAvailable)
        put("retrying", retrying)
        if (confirmedAtMs != null) put("confirmedAtMs", confirmedAtMs) else put("confirmedAtMs", JSONObject.NULL)
        if (retryAfterMs != null) put("retryAfterMs", retryAfterMs) else put("retryAfterMs", JSONObject.NULL)
        if (error != null) put("error", error) else put("error", JSONObject.NULL)
    }.toString()
}

internal fun parseReconcileOutcome(json: String?): ReconcileResult {
    if (json.isNullOrBlank()) {
        return ReconcileResult(
            state = "retrying",
            retry = true,
            remoteAvailable = false,
            confirmedAtMs = null,
            retryAfterMs = null,
            error = "Push registration failed",
        )
    }
    return runCatching {
        val obj = JSONObject(json)
        ReconcileResult(
            state = obj.optString("state", "retrying").ifBlank { "retrying" },
            retry = obj.optBoolean("retry", false),
            remoteAvailable = obj.optBoolean("remoteAvailable", false),
            confirmedAtMs = obj.opt("confirmedAtMs").let { if (it is Number) it.toLong() else null },
            retryAfterMs = obj.opt("retryAfterMs").let { if (it is Number) it.toLong() else null },
            error = obj.opt("error").let { if (it is String && it.isNotBlank()) it else null },
        )
    }.getOrElse {
        ReconcileResult(
            state = "retrying",
            retry = true,
            remoteAvailable = false,
            confirmedAtMs = null,
            retryAfterMs = null,
            error = "Push registration returned an unreadable status",
        )
    }
}

internal fun effectivePushSnapshot(
    stored: StoredPushStatus,
    currentToken: String?,
): PushRegistrationSnapshot {
    if (stored.state == "registered" && stored.remoteAvailable) {
        if (!currentToken.isNullOrEmpty() && stored.confirmedToken != currentToken) {
            return PushRegistrationSnapshot(
                state = "pending",
                remoteAvailable = false,
                retrying = true,
                confirmedAtMs = stored.confirmedAtMs,
                retryAfterMs = null,
                error = null,
            )
        }
    }
    return PushRegistrationSnapshot(
        state = stored.state,
        remoteAvailable = stored.remoteAvailable,
        retrying = stored.retrying,
        confirmedAtMs = stored.confirmedAtMs,
        retryAfterMs = stored.retryAfterMs,
        error = stored.error,
    )
}

internal object PaxPushStatus {
    private const val KEY_STATE = "push_status_state"
    private const val KEY_REMOTE_AVAILABLE = "push_status_remote_available"
    private const val KEY_RETRYING = "push_status_retrying"
    private const val KEY_CONFIRMED_AT = "push_status_confirmed_at_ms"
    private const val KEY_RETRY_AFTER = "push_status_retry_after_ms"
    private const val KEY_ERROR = "push_status_error"
    private const val KEY_CONFIRMED_TOKEN = "push_status_confirmed_token"

    private fun prefs(context: Context) =
        context.getSharedPreferences(PaxFCMService.PREFS_NAME, Context.MODE_PRIVATE)

    @Synchronized
    fun recordOutcome(context: Context, token: String, outcome: ReconcileResult) {
        val editor = prefs(context).edit()
            .putString(KEY_STATE, outcome.state)
            .putBoolean(KEY_REMOTE_AVAILABLE, outcome.remoteAvailable)
            .putBoolean(KEY_RETRYING, outcome.retry)
        if (outcome.confirmedAtMs != null) {
            editor.putLong(KEY_CONFIRMED_AT, outcome.confirmedAtMs)
        } else if (!outcome.remoteAvailable) {
            editor.remove(KEY_CONFIRMED_AT)
        }
        if (outcome.retryAfterMs != null) {
            editor.putLong(KEY_RETRY_AFTER, outcome.retryAfterMs)
        } else {
            editor.remove(KEY_RETRY_AFTER)
        }
        if (outcome.error != null) {
            editor.putString(KEY_ERROR, outcome.error)
        } else {
            editor.remove(KEY_ERROR)
        }
        if (outcome.remoteAvailable) {
            editor.putString(KEY_CONFIRMED_TOKEN, token)
        } else {
            editor.remove(KEY_CONFIRMED_TOKEN)
        }
        editor.commit()
        notifyUi()
    }

    @Synchronized
    fun recordFailure(context: Context, retry: Boolean, error: String) {
        prefs(context).edit()
            .putString(KEY_STATE, if (retry) "retrying" else "failed")
            .putBoolean(KEY_REMOTE_AVAILABLE, false)
            .putBoolean(KEY_RETRYING, retry)
            .remove(KEY_RETRY_AFTER)
            .putString(KEY_ERROR, error)
            .remove(KEY_CONFIRMED_TOKEN)
            .commit()
        notifyUi()
    }

    @Synchronized
    fun markTokenRotated(context: Context, newToken: String) {
        val p = prefs(context)
        if (p.getString(KEY_CONFIRMED_TOKEN, null) == newToken && p.getBoolean(KEY_REMOTE_AVAILABLE, false)) {
            return
        }
        p.edit()
            .putString(KEY_STATE, "pending")
            .putBoolean(KEY_REMOTE_AVAILABLE, false)
            .putBoolean(KEY_RETRYING, true)
            .remove(KEY_RETRY_AFTER)
            .remove(KEY_ERROR)
            .remove(KEY_CONFIRMED_TOKEN)
            .commit()
        notifyUi()
    }

    @Synchronized
    fun clear(context: Context) {
        prefs(context).edit()
            .remove(KEY_STATE)
            .remove(KEY_REMOTE_AVAILABLE)
            .remove(KEY_RETRYING)
            .remove(KEY_CONFIRMED_AT)
            .remove(KEY_RETRY_AFTER)
            .remove(KEY_ERROR)
            .remove(KEY_CONFIRMED_TOKEN)
            .commit()
        notifyUi()
    }

    @Synchronized
    fun readSnapshot(context: Context): PushRegistrationSnapshot {
        val p = prefs(context)
        val stored = StoredPushStatus(
            state = p.getString(KEY_STATE, "pending") ?: "pending",
            remoteAvailable = p.getBoolean(KEY_REMOTE_AVAILABLE, false),
            retrying = p.getBoolean(KEY_RETRYING, false),
            confirmedAtMs = if (p.contains(KEY_CONFIRMED_AT)) p.getLong(KEY_CONFIRMED_AT, 0L) else null,
            retryAfterMs = if (p.contains(KEY_RETRY_AFTER)) p.getLong(KEY_RETRY_AFTER, 0L) else null,
            error = p.getString(KEY_ERROR, null),
            confirmedToken = p.getString(KEY_CONFIRMED_TOKEN, null),
        )
        val currentToken = p.getString(PaxFCMService.PREF_FCM_TOKEN, null)?.takeIf { it.isNotEmpty() }
        return effectivePushSnapshot(stored, currentToken)
    }

    fun readJson(context: Context): String = readSnapshot(context).toJsonString()

    private fun notifyUi() {
        val activity = PaxCallNotifications.activity?.get() ?: return
        activity.runOnUiThread { activity.dispatchPushStatusChanged() }
    }
}
