package com.buadive.phone

import android.content.ClipboardManager
import android.webkit.JavascriptInterface
import org.json.JSONObject

/**
 * `window.DiveApp`. The page needs its answers at once, which addWebMessageListener cannot give, so
 * this is a JavaScript interface. Android offers those to every page in the WebView, so MainActivity
 * lets nothing but the paired Mac load, and each call checks again who is asking.
 */
class Bridge(private val app: MainActivity, private val store: Store) {
    private fun <T> answer(value: () -> T): T {
        check(app.showsPairedMac) { "Only for the paired Mac" }
        return value()
    }

    private fun act(action: () -> Unit) = answer { app.runOnUiThread(action) }

    @JavascriptInterface
    fun version(): String = answer { BuildConfig.VERSION_NAME }

    @JavascriptInterface
    fun build(): Int = answer { BuildConfig.BUILD }

    @JavascriptInterface
    fun notifications(): String = answer {
        when {
            store.notificationsOn() -> "on"
            store.notificationsBlocked -> "blocked"
            else -> "off"
        }
    }

    @JavascriptInterface
    fun askNotifications() = act(app::askNotifications)

    @JavascriptInterface
    fun background(): Boolean = answer(app::runsInBackground)

    @JavascriptInterface
    fun askBackground() = act(app::askBackground)

    @JavascriptInterface
    fun openSettings() = act(app::openAppSettings)

    @JavascriptInterface
    fun setAlerts(approvals: Boolean, finished: Boolean) = answer {
        store.approvals = approvals
        store.finished = finished
        app.runOnUiThread { ConnectionService.sync(app) }
    }

    @JavascriptInterface
    fun alerts(): String = answer {
        JSONObject().put("approvals", store.approvals).put("finished", store.finished).toString()
    }

    /** The page's list as JSON: `[{base,name,notify,current}]`. */
    @JavascriptInterface
    fun computers(list: String) = act { app.keepComputers(list) }

    @JavascriptInterface
    fun keepAwake(on: Boolean) = act { app.keepAwake(on) }

    /** WebView refuses navigator.clipboard.readText(), whatever the user allows. */
    @JavascriptInterface
    fun clipboard(): String = answer {
        val copied = app.getSystemService(ClipboardManager::class.java).primaryClip
        copied?.getItemAt(0)?.coerceToText(app)?.toString().orEmpty()
    }

    /** WebView has no speechSynthesis, so reading aloud needs the app. */
    @JavascriptInterface
    fun speak(text: String, language: String) = act { app.speak(text, language) }

    @JavascriptInterface
    fun stopSpeaking() = act(app::stopSpeaking)

    @JavascriptInterface
    fun scan() = act(app::scan)

    @JavascriptInterface
    fun forget() = act(app::forget)
}
