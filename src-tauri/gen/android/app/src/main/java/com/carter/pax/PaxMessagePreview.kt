package com.carter.pax

import android.content.Context
import org.json.JSONObject

internal object PaxMessagePreview {
    private const val PREF = "show_message_previews"
    private const val MAX_LENGTH = 500
    private const val GENERIC = "New message"

    private fun prefs(context: Context) =
        context.getSharedPreferences(PaxFCMService.PREFS_NAME, Context.MODE_PRIVATE)

    fun enabled(context: Context): Boolean = prefs(context).getBoolean(PREF, true)

    fun setEnabled(context: Context, enabled: Boolean) {
        prefs(context).edit().putBoolean(PREF, enabled).apply()
    }

    fun payloadBody(data: Map<String, String>): String? {
        if (data["type"] == "m.room.encrypted") return null
        data["content_body"]?.trim()?.takeIf { it.isNotEmpty() }?.let { return it }
        val content = data["content"] ?: return null
        return runCatching { JSONObject(content).opt("body") as? String }
            .getOrNull()?.trim()?.takeIf { it.isNotEmpty() }
    }

    // Gateways can flatten the content or omit its type entirely. A body alone
    // cannot tell us whether the notice is allowed in the recipient's room.
    enum class NoticeCheck { REQUIRED, UNKNOWN, ORDINARY }

    fun noticeCheck(data: Map<String, String>): NoticeCheck {
        if (data["type"] != null && data["type"] != "m.room.message") return NoticeCheck.ORDINARY
        val content = data["content"]?.let { runCatching { JSONObject(it) }.getOrNull() }
        val types = listOfNotNull(
            data["content_msgtype"], data["msgtype"], content?.opt("msgtype") as? String,
            content?.optJSONObject("m.new_content")?.opt("msgtype") as? String,
        )
        return when {
            "m.server_notice" in types -> NoticeCheck.REQUIRED
            types.none { it.isNotBlank() } -> NoticeCheck.UNKNOWN
            else -> NoticeCheck.ORDINARY
        }
    }

    data class Header(val title: String, val subText: String?)

    fun header(sender: String?, room: String?, isDirect: Boolean?): Header {
        if (sender == null) return Header(room ?: "Someone", null)
        // When room state is unavailable, avoid repeating the sender's name.
        val omitRoom = isDirect ?: sender.equals(room, ignoreCase = true)
        return Header(sender, if (omitRoom) null else room)
    }

    fun notificationBody(enabled: Boolean, resolved: String?, payload: String?): String {
        if (!enabled) return GENERIC
        val text = resolved?.trim()?.takeIf { it.isNotEmpty() } ?: payload ?: return GENERIC
        return if (text.length <= MAX_LENGTH) text else text.take(MAX_LENGTH - 1) + "…"
    }
}
