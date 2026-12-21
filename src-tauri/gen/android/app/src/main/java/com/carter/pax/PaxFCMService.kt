package com.carter.pax

import android.app.NotificationManager
import android.content.Context
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import org.json.JSONObject

/**
 * Receives FCM data messages forwarded by Sygnal (Matrix push gateway).
 *
 * Sygnal sends data-only messages (no `notification` block), so
 * [onMessageReceived] fires whether the app is foreground or background.
 * We build and show an Android system notification directly — no need
 * to route through the WebView / Tauri layer, which may not be alive.
 *
 * [onNewToken] saves the latest token and schedules Matrix pusher registration.
 */
class PaxFCMService : FirebaseMessagingService() {

    companion object {
        const val PREFS_NAME = "pax_push"
        const val PREF_FCM_TOKEN = "fcm_token"
    }

    override fun onCreate() {
        super.onCreate()
        PaxMessageNotifications.createChannel(this)
    }

    override fun onNewToken(token: String) {
        super.onNewToken(token)
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(PREF_FCM_TOKEN, token)
            .commit()
        PaxPushStatus.markTokenRotated(this, token)
        PaxPushJob.schedule(this, replacePending = true)
    }

    /**
     * Called for every data message from Sygnal.
     *
     * Homeserver + Sygnal normally send (among others):
     *   - `sender`, `sender_display_name`, `room_name`, `room_alias`, `room_id`, `event_id`
     *   - `content` (legacy FCM: JSON string with `body`) or `content_body` (FCM HTTP v1)
     *
     * An event ID and room ID let us resolve a missing body on this device.
     */
    override fun onMessageReceived(message: RemoteMessage) {
        super.onMessageReceived(message)
        val data = message.data
        if (data.isEmpty() || !PaxMessageNotifications.sessionActive(this)) return

        var roomName = data["room_name"]?.trim()?.takeIf { it.isNotEmpty() }
        val roomAlias = data["room_alias"]?.trim()?.takeIf { it.isNotEmpty() }
        var isDirect = data["is_direct"]?.toBooleanStrictOrNull()
        val senderId = data["sender"]?.trim()?.takeIf { it.isNotEmpty() }
        // Default to the exact Matrix ID until local synced room state confirms
        // the sender's display name is unambiguous.
        var senderName = senderId ?: data["sender_display_name"]?.trim()?.takeIf { it.isNotEmpty() }
        val roomId = data["room_id"] ?: ""
        val eventId = data["event_id"]?.trim()?.takeIf { it.isNotEmpty() } ?: ""
        val type = data["type"]
        if (eventId.isEmpty() && type.isNullOrBlank() && ("unread" in data || "missed_calls" in data)) {
            val unread = data["unread"]?.trim()?.toIntOrNull()
            val missedCalls = data["missed_calls"]?.trim()?.toIntOrNull()
            if (unread == 0) {
                PaxMessageNotifications.clearAllMessages(this, includeMissedCalls = missedCalls == 0)
            }
            return
        }

        val directCallEvent = type == "com.carter.pax.direct_call" || type?.startsWith("m.call.") == true ||
            type in setOf("org.matrix.msc4075.rtc.notification", "m.rtc.notification", "org.matrix.msc4310.rtc.decline", "m.rtc.decline", "com.carter.pax.rtc.answer")
        val noticeCheck = PaxMessagePreview.noticeCheck(data)
        val payloadPreview = if (noticeCheck == PaxMessagePreview.NoticeCheck.ORDINARY) {
            PaxMessagePreview.payloadBody(data)
        } else null
        var resolvedPreview: String? = null
        val inspectEvent = directCallEvent || type == "m.room.encrypted" || type == null ||
            (type == "m.room.message" && payloadPreview == null)
        val resolved = if (roomId.isNotEmpty() && (inspectEvent || type == "m.room.message" || senderId != null)) {
            runCatching {
                val targetEvent = eventId.takeIf { inspectEvent && it.isNotEmpty() }
                PaxCallPush.resolve(applicationInfo.dataDir, roomId, targetEvent, senderId)?.let { JSONObject(it) }
            }.getOrNull()
        } else null
        val kind = resolved?.optString("kind")
        if (resolved != null) {
            when (kind) {
                "ring" -> {
                    PaxCallNotifications.parse(resolved)?.let { PaxCallNotifications.show(this, it, eventId) }
                    return
                }
                "ended" -> {
                    PaxCallNotifications.parse(resolved)?.let { PaxCallNotifications.close(this, it.id, true) }
                    return
                }
                "missed" -> {
                    val call = PaxCallNotifications.parse(resolved) ?: return
                    val ringEventId = resolved.optString("ringEventId").ifBlank { eventId }
                    PaxCallNotifications.close(this, call.id, true)
                    val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                    manager.cancel(eventId, 0)
                    manager.cancel(ringEventId, 0)
                    val tag = "missed:${call.id}"
                    PaxMessageNotifications.post(
                        this,
                        call.roomId,
                        ringEventId,
                        getString(R.string.pax_missed_call),
                        call.caller,
                        tag = tag,
                        missedCall = true,
                    )
                    return
                }
                "ignore" -> return
                "message", "event", "room" -> {
                    isDirect = resolved.opt("isDirect") as? Boolean ?: isDirect
                    roomName = resolved.optString("roomName", "").trim().takeIf { it.isNotEmpty() } ?: roomName
                    senderName = resolved.optString("sender", "").trim().takeIf { it.isNotEmpty() } ?: senderName
                    resolvedPreview = resolved.opt("preview") as? String
                }
            }
        }
        if (directCallEvent || PaxCallNotifications.hasSeenRing(this, eventId)) return
        // A room lookup alone does not authorize a plaintext notice preview.
        if (noticeCheck == PaxMessagePreview.NoticeCheck.REQUIRED && kind != "message") return

        val header = PaxMessagePreview.header(senderName, roomName ?: roomAlias, isDirect)
        val body = PaxMessagePreview.notificationBody(
            PaxMessagePreview.enabled(this), resolvedPreview, payloadPreview,
        )

        val silent = shouldPostSilently(type, kind, resolved?.optBoolean("sound") == true)
        PaxMessageNotifications.post(this, roomId, eventId, header.title, body, subText = header.subText, silent = silent)
    }
}

// setSilent(true) also suppresses Android's heads-up banner. Once the resolver
// confirms a notifiable chat message, its preview and Matrix sound tweak are irrelevant.
internal fun shouldPostSilently(pushType: String?, resolvedKind: String?, soundRequested: Boolean): Boolean =
    when (resolvedKind) {
        "message" -> false
        "event" -> !soundRequested
        // An unresolved encrypted event could still be a call the recipient silenced.
        else -> pushType == null || pushType == "m.room.encrypted"
    }
