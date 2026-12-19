package com.carter.pax

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import android.webkit.JavascriptInterface
import org.json.JSONArray
import org.json.JSONObject
import org.webrtc.ContextUtils
import java.lang.ref.WeakReference
import java.util.concurrent.atomic.AtomicReference

class MainActivity : TauriActivity() {
  private var webViewRef: WebView? = null
  private val pendingNotificationOpen = AtomicReference<String?>()
  @Volatile private var windowFocused = false
  private val notificationPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
    if (granted && PaxCallNotifications.canPost(this)) {
      webViewRef?.evaluateJavascript("window.dispatchEvent(new Event('pax-notification-permission-granted'))", null)
    }
  }
  private val microphonePermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
    webViewRef?.evaluateJavascript(
      "window.dispatchEvent(new CustomEvent('pax-microphone-permission',{detail:$granted}))",
      null,
    )
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    ContextUtils.initialize(applicationContext)
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    PaxCallNotifications.createChannel(this)
    PaxMessageNotifications.createChannel(this)
    PaxCallNotifications.activity = WeakReference(this)
    pendingNotificationOpen.set(savedInstanceState?.getString("pendingNotificationOpen"))
    val restoringIntent = savedInstanceState != null &&
      savedInstanceState.getString("launchRoom") == intent.getStringExtra("room_id") &&
      savedInstanceState.getString("launchEvent") == intent.getStringExtra("event_id")
    handleNotificationIntent(intent, restoring = restoringIntent)
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    outState.putString("pendingNotificationOpen", pendingNotificationOpen.get())
    outState.putString("launchRoom", intent.getStringExtra("room_id"))
    outState.putString("launchEvent", intent.getStringExtra("event_id"))
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    windowFocused = hasFocus
    if (hasFocus) webViewRef?.evaluateJavascript("window.dispatchEvent(new Event('pax-android-focus'))", null)
  }

  override fun onDestroy() {
    if (PaxCallNotifications.activity?.get() == this) PaxCallNotifications.activity = null
    super.onDestroy()
  }

  override fun onResume() {
    super.onResume()
    PaxPushJob.schedule(this)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleNotificationIntent(intent)
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    webView.addJavascriptInterface(PaxBridge(), "PaxAndroid")
    webViewRef = webView

    onBackPressedDispatcher.addCallback(
        this,
        object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                webView.evaluateJavascript(
                    "(function(){try{if(window.__paxAndroidBackHandlesNav){" +
                        "window.dispatchEvent(new CustomEvent('pax-android-back'));return true;}" +
                        "return false;}catch(e){return false;}})()"
                ) { result ->
                    val consumed =
                        result == "true" ||
                            result == "\"true\""
                    if (!consumed) {
                        isEnabled = false
                        onBackPressedDispatcher.onBackPressed()
                        isEnabled = true
                    }
                }
            }
        }
    )
  }

  private fun handleNotificationIntent(intent: Intent?, restoring: Boolean = false) {
    val i = intent ?: return
    if (i.action == PaxCallNotifications.ANSWER || i.action == PaxCallNotifications.OPEN) {
      val call = PaxCallNotifications.select(this, i) ?: return
      if (i.action == PaxCallNotifications.ANSWER) {
        PaxCallNotifications.queueAction(this, call, "answer")
      }
      return
    }
    // The saved pending target already accounts for consumption of the activity's launch intent.
    if (restoring || i.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
    val roomId = i.getStringExtra("room_id")?.trim() ?: return
    if (roomId.isEmpty()) return
    val eventId = i.getStringExtra("event_id")?.trim()?.takeIf { it.isNotEmpty() }
    pendingNotificationOpen.set(JSONObject().put("roomId", roomId).put("eventId", eventId).toString())
    webViewRef?.evaluateJavascript("window.dispatchEvent(new Event('pax-android-notification-open'))", null)
  }

  internal fun dispatchCallNotificationAction() {
    webViewRef?.evaluateJavascript("window.dispatchEvent(new Event('pax-call-notification-action'))", null)
  }

  internal fun dispatchPushStatusChanged() {
    webViewRef?.evaluateJavascript("window.dispatchEvent(new Event('pax-android-push-status-changed'))", null)
  }

  inner class PaxBridge {
    @JavascriptInterface
    fun getPendingNotificationOpen(): String? = pendingNotificationOpen.get()

    @JavascriptInterface
    fun acknowledgeNotificationOpen(payload: String) {
      pendingNotificationOpen.updateAndGet { if (it == payload) null else it }
    }

    @JavascriptInterface
    fun isWindowFocused(): Boolean = windowFocused

    @JavascriptInterface
    fun dismissReadMessages(roomId: String, eventIds: String, latestPageRequestedAt: Long) {
      val ids = JSONArray(eventIds)
      val covered = (0 until ids.length()).map { ids.getString(it) }.toSet()
      PaxMessageNotifications.dismissRead(this@MainActivity, roomId, covered, latestPageRequestedAt)
    }

    @JavascriptInterface
    fun dismissRoomsNotifications(roomIdsJson: String, beforeTimestampMs: Long) {
      val ids = JSONArray(roomIdsJson)
      val rooms = (0 until ids.length()).map { ids.getString(it) }.toSet()
      PaxMessageNotifications.dismissRooms(this@MainActivity, rooms, beforeTimestampMs)
    }

    @JavascriptInterface
    fun getShowMessagePreviews(): Boolean = PaxMessagePreview.enabled(this@MainActivity)

    @JavascriptInterface
    fun setShowMessagePreviews(enabled: Boolean) = PaxMessagePreview.setEnabled(this@MainActivity, enabled)

    @JavascriptInterface
    fun showMessageNotification(roomId: String, eventId: String, sender: String, roomLabel: String?, message: String?) {
      val body = PaxMessagePreview.notificationBody(PaxMessagePreview.enabled(this@MainActivity), message, null)
      PaxMessageNotifications.post(this@MainActivity, roomId, eventId, sender, body, subText = roomLabel)
    }

    @JavascriptInterface
    fun setBadgeSessionActive(active: Boolean) {
      PaxMessageNotifications.setSessionActive(this@MainActivity, active)
      if (active) {
        PaxPushJob.schedule(this@MainActivity, replacePending = true)
      } else {
        pendingNotificationOpen.set(null)
        PaxPushJob.cancel(this@MainActivity)
        PaxPushStatus.clear(this@MainActivity)
      }
    }

    @JavascriptInterface
    fun requestNotificationPermission() {
      runOnUiThread {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
          checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        ) return@runOnUiThread
        val prefs = getSharedPreferences(PaxFCMService.PREFS_NAME, Context.MODE_PRIVATE)
        val requested = "notification_permission_requested"
        if (prefs.getBoolean(requested, false)) return@runOnUiThread
        prefs.edit().putBoolean(requested, true).apply()
        notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
      }
    }

    @JavascriptInterface
    fun canPostIncomingCalls(): Boolean = PaxCallNotifications.canPost(this@MainActivity)

    @JavascriptInterface
    fun hasMicrophonePermission(): Boolean =
      checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

    @JavascriptInterface
    fun requestMicrophonePermission() {
      runOnUiThread { microphonePermission.launch(Manifest.permission.RECORD_AUDIO) }
    }

    @JavascriptInterface
    fun showIncomingCall(id: String, roomId: String, caller: String, expiresAt: Long, eventId: String, matrixVoip: Boolean, video: Boolean) {
      PaxCallNotifications.show(this@MainActivity, PaxCallNotifications.Call(id, roomId, caller, expiresAt, matrixVoip, video = video), eventId)
    }

    @JavascriptInterface
    fun closeIncomingCall(id: String, ended: Boolean) {
      PaxCallNotifications.close(this@MainActivity, id, ended)
    }

    @JavascriptInterface
    fun takeCallNotificationAction(): String = PaxCallNotifications.takeAction(this@MainActivity)

    @JavascriptInterface
    fun setCallNotificationBusy(busy: Boolean) { PaxCallNotifications.busy = busy }

    @JavascriptInterface
    fun getFcmToken(): String {
        val prefs = getSharedPreferences(PaxFCMService.PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getString(PaxFCMService.PREF_FCM_TOKEN, "") ?: ""
    }

    @JavascriptInterface
    fun getPushRegistrationStatus(): String = PaxPushStatus.readJson(this@MainActivity)

    @JavascriptInterface
    fun retryPushRegistration() {
        PaxPushJob.schedule(this@MainActivity, replacePending = true)
    }
  }

}
