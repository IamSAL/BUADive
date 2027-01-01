package com.buadive.phone

import java.net.URI
import java.net.URISyntaxException
import java.net.URLDecoder

/** The Mac this phone uses. [pin] is its certificate's SHA-256, only set in same Wi-Fi mode. */
data class Mac(val base: String, val pin: String?) {
    val host: String get() = URI(base).host
}

data class Link(val mac: Mac, val code: String)

val LABEL = Regex("""[a-z0-9]([a-z0-9-]*[a-z0-9])?""")
val TAILSCALE_HOST = Regex("""($LABEL\.)+ts\.net""")
private val NUMBER = Regex("""0|[1-9]\d{0,2}""")
private val PIN = Regex("""[0-9a-f]{64}""")
private val CODE = Regex("""[A-Za-z0-9_-]{4,128}""")

/** Reads `buadive://open?base=…&code=…&pin=…` or `{base}/#pair={code}`. Null unless it is safe to open. */
fun readLink(text: String): Link? {
    val uri = parse(text) ?: return null
    if (!uri.scheme.equals("buadive", ignoreCase = true)) {
        val base = readBase(uri) ?: return null
        return link(base, codeIn(uri), null)
    }
    if (uri.rawAuthority != "open" || uri.rawPath !in listOf("", "/") || uri.rawFragment != null) return null
    val values = uri.rawQuery.orEmpty().split('&').map { it.substringBefore('=') to it.substringAfter('=', "") }
    if (values.distinctBy { it.first }.size != values.size) return null
    val query = values.toMap().mapValues { decode(it.value) ?: return null }
    val base = parse(query["base"].orEmpty())?.takeIf { it.rawFragment == null }?.let(::readBase) ?: return null
    return link(base, query["code"], query["pin"])
}

/** A same Wi-Fi code carries no certificate, so only a browser can use it. */
fun isWifiCode(text: String): Boolean {
    val uri = parse(text) ?: return false
    return readBase(uri) != null && codeIn(uri) != null && isPrivate(uri.host)
}

/** `https://host[:port]` of a page address, or null when it isn't https. */
fun originOf(address: String?): String? {
    val uri = parse(address.orEmpty()) ?: return null
    if (!uri.scheme.equals("https", ignoreCase = true) || uri.host == null || uri.rawUserInfo != null) return null
    val port = if (uri.port == -1 || uri.port == 443) "" else ":${uri.port}"
    return "https://${uri.host.lowercase()}$port"
}

private fun link(base: URI, code: String?, pin: String?): Link? {
    if (code == null || !CODE.matches(code)) return null
    val trusted = if (isPrivate(base.host)) pin != null && PIN.matches(pin)
    else pin == null && TAILSCALE_HOST.matches(base.host.lowercase())
    return if (trusted) Link(Mac(originOf(base.toString())!!, pin), code) else null
}

private fun readBase(uri: URI): URI? = uri.takeIf {
    originOf(it.toString()) != null && it.rawPath in listOf("", "/") && it.rawQuery == null &&
        (it.port == -1 || it.port in 1..65535)
}

private fun codeIn(uri: URI) = uri.rawFragment?.takeIf { it.startsWith("pair=") }?.removePrefix("pair=")

private fun isPrivate(host: String): Boolean {
    val parts = host.split('.')
    if (parts.size != 4 || !parts.all(NUMBER::matches)) return false
    val (a, b, c, d) = parts.map(String::toInt)
    if (maxOf(a, b, c, d) > 255) return false
    return a == 10 || (a == 172 && b in 16..31) || (a == 192 && b == 168) || (a == 169 && b == 254)
}

/** 100.64.0.0/10 or fd7a:115c:a1e0::/48, which Tailscale gives to the devices of a network. */
fun isTailscale(address: ByteArray): Boolean {
    val bytes = address.map { it.toInt() and 0xff }
    return if (bytes.size == 4) bytes[0] == 100 && bytes[1] in 64..127
    else bytes.take(6) == listOf(0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0)
}

fun parse(text: String): URI? = try {
    URI(text.trim())
} catch (_: URISyntaxException) {
    null
}

private fun decode(value: String): String? = try {
    URLDecoder.decode(value, "UTF-8")
} catch (_: IllegalArgumentException) {
    null
}
