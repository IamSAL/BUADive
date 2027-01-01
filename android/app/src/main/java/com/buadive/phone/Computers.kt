package com.buadive.phone

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.net.URLEncoder

private const val MOST = 20
private const val LONGEST_NAME = 40
private const val PORT = ":8443"

/** One computer of the page's list. The service connects to it while [notify] is on. */
data class Computer(val mac: Mac, val name: String, val notify: Boolean, val current: Boolean) {
    /** Only the one in use counts as a phone that is here, which keeps a computer unlocked. */
    val events: String get() = if (current) "/api/events" else "/api/events?watch"
}

/** What the app does without a list: watch the one computer it was connected to. */
fun only(home: Mac) = listOf(Computer(home, "", notify = true, current = true))

/** Whether [base] is another computer of this one's tailnet. Never in same Wi-Fi mode. */
fun Mac.isBeside(base: String?): Boolean {
    val tailnet = host.substringAfter('.')
    if (pin != null || base == null || base == this.base || !TAILSCALE_HOST.matches(tailnet)) return false
    val label = base.removePrefix("https://").removeSuffix(".$tailnet$PORT")
    return base == "https://$label.$tailnet$PORT" && LABEL.matches(label)
}

/** Whether the page may send [address] to another computer: only Dive's own requests, never a page or a script. */
fun Mac.mayReach(address: String): Boolean =
    isBeside(originOf(address)) && parse(address)!!.rawPath.startsWith("/api/")

/** Reads the page's list and leaves out what isn't on the home computer's tailnet. Null when it is no list. */
fun readComputers(text: String?, home: Mac): List<Computer>? = try {
    val list = JSONArray(text.orEmpty())
    val read = (0 until list.length()).mapNotNull(list::optJSONObject).mapNotNull { one ->
        val base = one.optString("base")
        if (base != home.base && !home.isBeside(base)) return@mapNotNull null
        val mac = if (base == home.base) home else Mac(base, null)
        val name = (one.opt("name") as? String).orEmpty().filterNot(Char::isISOControl).trim().take(LONGEST_NAME)
        Computer(mac, name.ifEmpty { mac.host.substringBefore('.') }, one.optBoolean("notify", true), one.optBoolean("current"))
    }.distinctBy { it.mac.base }.take(MOST)
    val current = read.firstOrNull { it.current }
    read.map { it.copy(current = it === current) }
} catch (_: JSONException) {
    null
}

/** Null when it says no more than [only], so a phone with one computer stores nothing new. */
fun writeComputers(list: List<Computer>, home: Mac): String? {
    if (list.isEmpty() || (list.size == 1 && list[0].mac == home && list[0].notify)) return null
    return JSONArray(
        list.map { JSONObject().put("base", it.mac.base).put("name", it.name).put("notify", it.notify).put("current", it.current) },
    ).toString()
}

/** The part of the page's address that opens this computer. */
fun at(base: String) = "#at=" + URLEncoder.encode(base, "UTF-8")

/** Tells the questions of several computers apart. [readQuestion] gives back the computer and the question. */
fun questionId(base: String, id: String) = "$base $id"

fun readQuestion(text: String): Pair<String, String>? =
    if (' ' in text) text.substringBefore(' ') to text.substringAfter(' ') else null

enum class Route { PAIR, REPLACE, PAGE, ASK }

/** Where a scanned or opened link goes. [connected] is whether any computer still lets this phone in. */
fun route(link: Link, home: Mac?, connected: Boolean): Route = when {
    home == link.mac -> Route.PAIR
    // Nothing is lost when this phone was never let in, or was removed.
    home == null || !connected -> Route.REPLACE
    link.mac.pin == null && home.isBeside(link.mac.base) -> Route.PAGE
    else -> Route.ASK
}
