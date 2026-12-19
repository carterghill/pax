package com.carter.pax

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.Person
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicInteger

internal data class RoomAlertEntry(
    val eventId: String,
    val sender: String,
    val body: String,
    val timestamp: Long,
    val silent: Boolean,
)

internal data class RoomAlertMergeResult(
    val entries: List<RoomAlertEntry>,
    val changed: Boolean,
    val shouldAlertLoudly: Boolean,
)

internal object PaxMessageNotifications {
    private const val TAG = "PaxNotifications"
    private const val ALERTS = "pax_message_alerts"
    private const val LEGACY_ALERTS = "pax_messages"
    private const val LEGACY_UNREAD = "pax_unread_messages"
    private const val ACTIVE = "badge_session_active"
    private const val GROUP_MESSAGES = "com.carter.pax.MESSAGES"
    private const val SUMMARY_TAG = "pax_messages_summary"
    private const val ROOM_TAG_PREFIX = "room:"
    private const val MISSED_TAG_PREFIX = "missed:"
    private const val EXTRA_SILENT = "com.carter.pax.silent"
    private const val EXTRA_ROOM_ID = "com.carter.pax.roomId"
    private const val EXTRA_EVENT_ID = "com.carter.pax.eventId"
    private const val EXTRA_ENTRIES = "com.carter.pax.entries"
    private const val EXTRA_CONVERSATION_TITLE = "com.carter.pax.conversationTitle"
    private const val MAX_ROOM_ENTRIES = 10
    private val nextId = AtomicInteger()
    private val recentlyRead = LinkedHashSet<Pair<String, String>>()
    private val recentlyAlerted = LinkedHashSet<Pair<String, String>>()

    fun createChannel(context: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = context.getSystemService(NotificationManager::class.java)
        // Retire the separate unread-count notification on upgrade, including any visible copy.
        if (manager.getNotificationChannel(LEGACY_UNREAD) != null) {
            manager.cancel("pax-unread", 0)
            manager.deleteNotificationChannel(LEGACY_UNREAD)
        }
        if (manager.getNotificationChannel(ALERTS) != null) return
        val previous = manager.getNotificationChannel(LEGACY_ALERTS)
        val importance = previous?.importance ?: NotificationManager.IMPORTANCE_HIGH
        val alerts = NotificationChannel(ALERTS, "Messages", importance).apply {
            description = "Matrix message notifications"
            if (previous != null) {
                setShowBadge(previous.canShowBadge())
                setSound(previous.sound, previous.audioAttributes)
                vibrationPattern = previous.vibrationPattern
                enableVibration(previous.shouldVibrate())
                lightColor = previous.lightColor
                enableLights(previous.shouldShowLights())
                lockscreenVisibility = previous.lockscreenVisibility
            } else {
                enableVibration(true)
            }
        }
        manager.createNotificationChannel(alerts)
    }

    private fun prefs(context: Context) =
        context.getSharedPreferences(PaxFCMService.PREFS_NAME, Context.MODE_PRIVATE)

    fun sessionActive(context: Context): Boolean = prefs(context).getBoolean(ACTIVE, true)

    fun pushRegistrationActive(context: Context): Boolean = prefs(context).getBoolean(ACTIVE, false)

    @Synchronized
    fun dismissRead(context: Context, roomId: String, eventIds: Set<String>, latestPageRequestedAt: Long) {
        // FCM and Matrix sync can deliver the same event in either order.
        for (eventId in eventIds) recentlyRead.add(roomId to eventId)
        while (recentlyRead.size > 512) recentlyRead.remove(recentlyRead.first())
        val manager = context.getSystemService(NotificationManager::class.java)
        val roomTag = roomTag(roomId)
        for (alert in manager.activeNotifications) {
            if (alert.tag == SUMMARY_TAG || alert.tag?.startsWith(MISSED_TAG_PREFIX) == true) continue
            val extras = alert.notification.extras
            val room = extras.getString(EXTRA_ROOM_ID)
            if (alert.tag == roomTag && alert.id == 0) {
                val existing = decodeEntries(extras.getString(EXTRA_ENTRIES))
                if (existing.isNotEmpty()) {
                    val remaining = pruneReadEntries(existing, roomId, room ?: roomId, eventIds, latestPageRequestedAt)
                    if (remaining.isEmpty()) {
                        manager.cancel(alert.tag, alert.id)
                    } else if (remaining.size < existing.size) {
                        val conversationTitle = extras.getString(EXTRA_CONVERSATION_TITLE)
                        notifyRoom(context, manager, roomId, conversationTitle, remaining, alertLoudly = false)
                    }
                    continue
                }
            }
            // Older versions tagged ordinary alerts with the Matrix event ID alone.
            val event = extras.getString(EXTRA_EVENT_ID) ?: alert.tag
            if (isReadAlert(roomId, eventIds, latestPageRequestedAt, room, event, alert.postTime)) {
                manager.cancel(alert.tag, alert.id)
            }
        }
        updateGroupSummary(context, manager)
    }

    @Synchronized
    fun dismissRooms(context: Context, roomIds: Set<String>, beforeTimestampMs: Long) {
        if (roomIds.isEmpty()) return
        val manager = context.getSystemService(NotificationManager::class.java)
        for (alert in manager.activeNotifications) {
            if (alert.tag == SUMMARY_TAG || alert.tag?.startsWith(MISSED_TAG_PREFIX) == true) continue
            val extras = alert.notification.extras
            val room = extras.getString(EXTRA_ROOM_ID)
                ?: alert.tag?.takeIf { it.startsWith(ROOM_TAG_PREFIX) }?.removePrefix(ROOM_TAG_PREFIX)
                ?: continue
            if (room !in roomIds) continue
            if (alert.tag == roomTag(room) && alert.id == 0) {
                val existing = decodeEntries(extras.getString(EXTRA_ENTRIES))
                if (existing.isNotEmpty()) {
                    val remaining = pruneEntriesBefore(existing, beforeTimestampMs)
                    if (remaining.isEmpty()) {
                        manager.cancel(alert.tag, alert.id)
                    } else if (remaining.size < existing.size) {
                        val conversationTitle = extras.getString(EXTRA_CONVERSATION_TITLE)
                        notifyRoom(context, manager, room, conversationTitle, remaining, alertLoudly = false)
                    }
                    continue
                }
            }
            if (alert.postTime < beforeTimestampMs) {
                manager.cancel(alert.tag, alert.id)
            }
        }
        updateGroupSummary(context, manager)
    }

    @Synchronized
    fun clearAllMessages(context: Context, includeMissedCalls: Boolean = false) {
        val manager = context.getSystemService(NotificationManager::class.java)
        for (alert in manager.activeNotifications) {
            val isMissed = alert.tag?.startsWith(MISSED_TAG_PREFIX) == true
            if (isMissed && !includeMissedCalls) continue
            val inMessageChannel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val channel = alert.notification.channelId
                channel == ALERTS || channel == LEGACY_ALERTS
            } else {
                alert.tag == SUMMARY_TAG ||
                    alert.tag?.startsWith(ROOM_TAG_PREFIX) == true ||
                    alert.notification.extras.containsKey(EXTRA_ROOM_ID)
            }
            if (inMessageChannel) {
                manager.cancel(alert.tag, alert.id)
            }
        }
        manager.cancel(SUMMARY_TAG, 0)
    }

    @Synchronized
    fun setSessionActive(context: Context, active: Boolean) {
        prefs(context).edit().putBoolean(ACTIVE, active).apply()
        if (!active) {
            recentlyRead.clear()
            recentlyAlerted.clear()
            clearAllMessages(context, includeMissedCalls = true)
        }
    }

    @Synchronized
    fun post(
        context: Context,
        roomId: String,
        eventId: String,
        title: String,
        body: String,
        subText: String? = null,
        tag: String? = eventId.takeIf { it.isNotEmpty() },
        missedCall: Boolean = false,
        silent: Boolean = false,
    ) {
        if (!sessionActive(context) || (roomId to eventId) in recentlyRead) return
        if (shouldSuppressDuplicateAlert(roomId, eventId, missedCall, silent, recentlyAlerted)) return

        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        if (!missedCall && roomId.isNotEmpty()) {
            val rTag = roomTag(roomId)
            val previous = manager.activeNotifications
                .firstOrNull { alert -> alert.tag == rTag && alert.id == 0 }
                ?.notification
            val existing = decodeEntries(previous?.extras?.getString(EXTRA_ENTRIES))
            val incoming = RoomAlertEntry(
                eventId = eventId,
                sender = title,
                body = body,
                timestamp = System.currentTimeMillis(),
                silent = silent,
            )
            val merged = mergeRoomAlertEntry(existing, incoming, MAX_ROOM_ENTRIES)
            if (!merged.changed) return

            // Remove any legacy per-event notification for this event.
            if (eventId.isNotEmpty()) {
                manager.cancel(eventId, 0)
            }
            val conversationTitle = subText ?: previous?.extras?.getString(EXTRA_CONVERSATION_TITLE)
            notifyRoom(context, manager, roomId, conversationTitle, merged.entries, alertLoudly = merged.shouldAlertLoudly)
            if (!silent && eventId.isNotEmpty()) {
                recentlyAlerted.add(roomId to eventId)
                while (recentlyAlerted.size > 512) recentlyAlerted.remove(recentlyAlerted.first())
            }
            updateGroupSummary(context, manager)
            return
        }

        // Missed calls and roomless fallback notifications keep standalone tags.
        val pendingIntent = buildOpenIntent(context, roomId, eventId)
        val previous = tag?.let {
            manager.activeNotifications.firstOrNull { alert -> alert.tag == tag && alert.id == 0 }?.notification
        }
        val wasSilent = previous != null && (previous.extras.getBoolean(EXTRA_SILENT) ||
            NotificationCompat.getGroupAlertBehavior(previous) == NotificationCompat.GROUP_ALERT_SUMMARY)
        if (silent && previous != null && !wasSilent) return

        fun buildNotification(smallIcon: Int) =
            NotificationCompat.Builder(context, ALERTS)
                .setSmallIcon(smallIcon)
                .setContentTitle(title)
                .setSubText(subText)
                .setContentText(body)
                .setAutoCancel(true)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setSilent(silent)
                .setOnlyAlertOnce(eventId.isNotEmpty() && (silent || !wasSilent))
                .setContentIntent(pendingIntent)
                .apply {
                    extras.putString(EXTRA_ROOM_ID, roomId)
                    extras.putString(EXTRA_EVENT_ID, eventId)
                    if (silent) extras.putBoolean(EXTRA_SILENT, true)
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O && !silent) {
                        setDefaults(NotificationCompat.DEFAULT_SOUND or NotificationCompat.DEFAULT_VIBRATE)
                    }
                    if (missedCall) {
                        setStyle(NotificationCompat.BigTextStyle().bigText(body))
                        setCategory(NotificationCompat.CATEGORY_MISSED_CALL)
                    }
                }
                .build()

        val id = if (tag == null) nextId.getAndIncrement() else 0
        notifyWithFallbackIcon(manager, tag, id, ::buildNotification)
    }

    private fun roomTag(roomId: String): String = "$ROOM_TAG_PREFIX$roomId"

    private fun buildOpenIntent(context: Context, roomId: String, eventId: String): PendingIntent {
        // Tap opens the app (MainActivity is singleTask, so it'll reuse the existing instance).
        // `event_id` lets the WebView scroll to the notified message after switching rooms.
        val intent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
            action = "com.carter.pax.MESSAGE.$roomId/$eventId"
            putExtra("room_id", roomId)
            if (eventId.isNotEmpty()) putExtra("event_id", eventId)
        }
        return PendingIntent.getActivity(
            context,
            roomId.hashCode() xor eventId.hashCode(),
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun notifyRoom(
        context: Context,
        manager: NotificationManager,
        roomId: String,
        conversationTitle: String?,
        entries: List<RoomAlertEntry>,
        alertLoudly: Boolean,
    ) {
        val latest = entries.last()
        val pendingIntent = buildOpenIntent(context, roomId, latest.eventId)
        val me = Person.Builder().setName("You").build()
        val style = NotificationCompat.MessagingStyle(me).apply {
            if (!conversationTitle.isNullOrBlank()) {
                setConversationTitle(conversationTitle)
                setGroupConversation(true)
            } else {
                setGroupConversation(false)
            }
            for (entry in entries) {
                val sender = Person.Builder().setName(entry.sender).build()
                addMessage(entry.body, entry.timestamp, sender)
            }
        }
        val fallbackTitle = conversationTitle?.takeIf { it.isNotBlank() } ?: latest.sender
        val fallbackText = if (!conversationTitle.isNullOrBlank()) "${latest.sender}: ${latest.body}" else latest.body
        val encoded = encodeEntries(entries)
        val allSilent = entries.all { it.silent }

        fun buildNotification(smallIcon: Int) =
            NotificationCompat.Builder(context, ALERTS)
                .setSmallIcon(smallIcon)
                .setContentTitle(fallbackTitle)
                .setContentText(fallbackText)
                .setStyle(style)
                .setWhen(latest.timestamp)
                .setNumber(entries.size)
                .setAutoCancel(true)
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setGroup(GROUP_MESSAGES)
                .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
                .setSilent(!alertLoudly)
                .setOnlyAlertOnce(!alertLoudly)
                .setContentIntent(pendingIntent)
                .apply {
                    extras.putString(EXTRA_ROOM_ID, roomId)
                    extras.putString(EXTRA_EVENT_ID, latest.eventId)
                    extras.putString(EXTRA_ENTRIES, encoded)
                    if (!conversationTitle.isNullOrBlank()) {
                        extras.putString(EXTRA_CONVERSATION_TITLE, conversationTitle)
                    }
                    if (allSilent) extras.putBoolean(EXTRA_SILENT, true)
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O && alertLoudly) {
                        setDefaults(NotificationCompat.DEFAULT_SOUND or NotificationCompat.DEFAULT_VIBRATE)
                    }
                }
                .build()

        notifyWithFallbackIcon(manager, roomTag(roomId), 0, ::buildNotification)
    }

    private fun updateGroupSummary(context: Context, manager: NotificationManager) {
        val roomAlerts = manager.activeNotifications.count { alert ->
            alert.tag?.startsWith(ROOM_TAG_PREFIX) == true && alert.id == 0
        }
        if (roomAlerts < 2) {
            manager.cancel(SUMMARY_TAG, 0)
            return
        }
        val openApp = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pendingIntent = PendingIntent.getActivity(
            context,
            SUMMARY_TAG.hashCode(),
            openApp,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        fun buildSummary(smallIcon: Int) =
            NotificationCompat.Builder(context, ALERTS)
                .setSmallIcon(smallIcon)
                .setContentTitle("Pax")
                .setContentText("$roomAlerts conversations")
                .setAutoCancel(true)
                .setGroup(GROUP_MESSAGES)
                .setGroupSummary(true)
                .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
                .setSilent(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(pendingIntent)
                .build()

        notifyWithFallbackIcon(manager, SUMMARY_TAG, 0, ::buildSummary)
    }

    private fun notifyWithFallbackIcon(
        manager: NotificationManager,
        tag: String?,
        id: Int,
        builder: (Int) -> android.app.Notification,
    ) {
        try {
            manager.notify(tag, id, builder(R.drawable.ic_stat_pax))
        } catch (e: RuntimeException) {
            Log.w(TAG, "Posting notification with ic_stat_pax failed; using system fallback icon", e)
            manager.notify(tag, id, builder(android.R.drawable.ic_dialog_info))
        }
    }

    private fun encodeEntries(entries: List<RoomAlertEntry>): String {
        val array = JSONArray()
        for (entry in entries) {
            array.put(
                JSONObject().apply {
                    put("eventId", entry.eventId)
                    put("sender", entry.sender)
                    put("body", entry.body)
                    put("timestamp", entry.timestamp)
                    put("silent", entry.silent)
                },
            )
        }
        return array.toString()
    }

    private fun decodeEntries(raw: String?): List<RoomAlertEntry> {
        if (raw.isNullOrBlank()) return emptyList()
        return runCatching {
            val array = JSONArray(raw)
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    val obj = array.optJSONObject(i) ?: continue
                    add(
                        RoomAlertEntry(
                            eventId = obj.optString("eventId", ""),
                            sender = obj.optString("sender", "Someone"),
                            body = obj.optString("body", "New message"),
                            timestamp = obj.optLong("timestamp", 0L),
                            silent = obj.optBoolean("silent", false),
                        ),
                    )
                }
            }
        }.getOrDefault(emptyList())
    }
}

internal fun mergeRoomAlertEntry(
    existing: List<RoomAlertEntry>,
    incoming: RoomAlertEntry,
    maxEntries: Int = 10,
): RoomAlertMergeResult {
    if (incoming.eventId.isNotEmpty()) {
        val index = existing.indexOfFirst { it.eventId == incoming.eventId }
        if (index >= 0) {
            val previous = existing[index]
            if (incoming.silent && !previous.silent) {
                return RoomAlertMergeResult(existing, changed = false, shouldAlertLoudly = false)
            }
            val upgradedToLoud = previous.silent && !incoming.silent
            val updated = existing.toMutableList()
            updated[index] = incoming.copy(timestamp = if (previous.timestamp > 0L) previous.timestamp else incoming.timestamp)
            return RoomAlertMergeResult(updated, changed = true, shouldAlertLoudly = upgradedToLoud)
        }
    }
    val combined = (existing + incoming).takeLast(maxEntries.coerceAtLeast(1))
    return RoomAlertMergeResult(combined, changed = true, shouldAlertLoudly = !incoming.silent)
}

internal fun pruneReadEntries(
    existing: List<RoomAlertEntry>,
    readRoom: String,
    alertRoom: String?,
    coveredEvents: Set<String>,
    latestPageRequestedAt: Long,
): List<RoomAlertEntry> = existing.filterNot { entry ->
    isReadAlert(readRoom, coveredEvents, latestPageRequestedAt, alertRoom, entry.eventId, entry.timestamp)
}

internal fun pruneEntriesBefore(
    existing: List<RoomAlertEntry>,
    beforeTimestampMs: Long,
): List<RoomAlertEntry> = existing.filter { entry -> entry.timestamp >= beforeTimestampMs }

internal fun shouldSuppressDuplicateAlert(
    roomId: String,
    eventId: String,
    missedCall: Boolean,
    silent: Boolean,
    recentlyAlerted: Set<Pair<String, String>>,
): Boolean {
    if (missedCall || eventId.isEmpty()) return false
    return (roomId to eventId) in recentlyAlerted
}

internal fun isReadAlert(
    readRoom: String, coveredEvents: Set<String>, latestPageRequestedAt: Long,
    alertRoom: String?, alertEvent: String?, postedAt: Long,
): Boolean {
    if (alertRoom == null) return alertEvent in coveredEvents
    if (alertRoom != readRoom) return false
    // A receipt at the live head also covers alerts posted before the history
    // request, even when their rows fall outside the returned page.
    return alertEvent in coveredEvents || postedAt < latestPageRequestedAt
}
