package com.buadive.phone

import android.content.Context
import android.webkit.CookieManager
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.edit
import java.security.MessageDigest

/** What the app remembers. The connection's cookie stays in the WebView's own store. */
class Store(private val context: Context) {
    private val prefs = context.getSharedPreferences("dive", Context.MODE_PRIVATE)

    var mac: Mac?
        get() = prefs.getString("base", null)?.let { Mac(it, prefs.getString("pin", null)) }
        set(value) = prefs.edit {
            putString("base", value?.base)
            putString("pin", value?.pin)
        }
    var approvals: Boolean
        get() = prefs.getBoolean("approvals", true)
        set(value) = prefs.edit { putBoolean("approvals", value) }
    var finished: Boolean
        get() = prefs.getBoolean("finished", true)
        set(value) = prefs.edit { putBoolean("finished", value) }

    /** Whether Android has stopped showing the notification question. */
    var notificationsBlocked: Boolean
        get() = prefs.getBoolean("notificationsBlocked", false)
        set(value) = prefs.edit { putBoolean("notificationsBlocked", value) }
    var askedNotifications: Boolean
        get() = prefs.getBoolean("askedNotifications", false)
        set(value) = prefs.edit { putBoolean("askedNotifications", value) }

    /** Kept so a run that ends while Android has stopped the service is still reported. */
    var running: Boolean
        get() = prefs.getBoolean("running", false)
        set(value) = prefs.edit { putBoolean("running", value) }

    /** Digest of the cookie the Mac no longer accepts, so the service stays off until a new pairing. */
    private var refused: String?
        get() = prefs.getString("refused", null)
        set(value) = prefs.edit { putString("refused", value) }

    fun cookie(): String? = mac?.let { mac ->
        CookieManager.getInstance().getCookie(mac.base)?.split("; ")?.firstOrNull { it.startsWith("dive=") }
    }?.takeIf { sha256(it.toByteArray()) != refused }

    fun refuse(cookie: String) {
        refused = sha256(cookie.toByteArray())
    }

    fun notificationsOn() = NotificationManagerCompat.from(context).areNotificationsEnabled()

    fun wantsConnection() = (approvals || finished) && notificationsOn() && cookie() != null
}

fun sha256(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
