package com.buadive.phone

import android.content.Context
import android.content.SharedPreferences
import android.webkit.CookieManager
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.edit
import java.security.MessageDigest

/** What the app remembers. Each connection's cookie stays in the WebView's own store. */
class Store(private val context: Context) {
    private val prefs = context.getSharedPreferences("dive", Context.MODE_PRIVATE)

    var mac: Mac?
        get() = prefs.getString("base", null)?.let { Mac(it, prefs.getString("pin", null)) }
        set(value) = prefs.edit {
            if (value?.base != prefs.getString("base", null)) {
                remove("computers")
                remove("running")
                forgetOthers(emptyList())
            }
            putString("base", value?.base)
            putString("pin", value?.pin)
        }

    /** Every computer the page showed last, or just [mac] when it never said. */
    var computers: List<Computer>
        get() {
            val home = mac ?: return emptyList()
            return readComputers(prefs.getString("computers", null), home)?.ifEmpty { null } ?: only(home)
        }
        set(value) {
            val home = mac ?: return
            prefs.edit {
                putString("computers", writeComputers(value, home))
                forgetOthers(value)
            }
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
    fun running(mac: Mac) = prefs.getBoolean(key("running", mac), false)

    fun setRunning(mac: Mac, value: Boolean) = prefs.edit {
        if (value) putBoolean(key("running", mac), true) else remove(key("running", mac))
    }

    fun cookie(mac: Mac): String? =
        CookieManager.getInstance().getCookie(mac.base)?.split("; ")?.firstOrNull { it.startsWith("dive=") }
            ?.takeIf { sha256(it.toByteArray()) != prefs.getString(key("refused", mac), null) }

    /** Keeps the digest of a cookie [mac] no longer accepts, so the service leaves it alone until a new pairing. */
    fun refuse(mac: Mac, cookie: String) = prefs.edit { putString(key("refused", mac), sha256(cookie.toByteArray())) }

    private fun key(name: String, mac: Mac) = if (mac.base == prefs.getString("base", null)) name else "$name ${mac.base}"

    private fun SharedPreferences.Editor.forgetOthers(kept: List<Computer>) = prefs.all.keys
        .filter { ' ' in it && kept.none { one -> one.mac.base == it.substringAfter(' ') } }.forEach(::remove)

    fun notificationsOn() = NotificationManagerCompat.from(context).areNotificationsEnabled()

    /** The computers the service connects to. */
    fun watched(): List<Computer> = if (!(approvals || finished) || !notificationsOn()) emptyList()
    else computers.filter { it.notify && cookie(it.mac) != null }
}

fun sha256(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
