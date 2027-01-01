package com.buadive.phone

import android.annotation.SuppressLint
import okhttp3.Dns
import okhttp3.OkHttpClient
import okhttp3.Request
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager

fun httpClient(mac: Mac): OkHttpClient {
    val builder = OkHttpClient.Builder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .callTimeout(20, TimeUnit.SECONDS)
        .followRedirects(false)
    mac.pin?.let { pin ->
        val trust = PinnedTrust(pin)
        val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
        builder.sslSocketFactory(tls.socketFactory, trust)
            .hostnameVerifier { _, session -> (session.peerCertificates[0] as X509Certificate).matches(pin) }
    } ?: builder.dns { host -> Dns.SYSTEM.lookup(host).filter { isTailscale(it.address) } }
    return builder.build()
}

fun request(mac: Mac, path: String, cookie: String): Request.Builder =
    Request.Builder().url(mac.base + path).header("Origin", mac.base).header("Cookie", cookie)

fun X509Certificate.matches(pin: String) = sha256(encoded) == pin

/** Trusts exactly one certificate: the one Dive made on the user's Mac. */
@SuppressLint("CustomX509TrustManager")
private class PinnedTrust(private val pin: String) : X509TrustManager {
    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
        if (!chain[0].matches(pin)) throw CertificateException("Not the certificate of the paired Mac")
    }

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) =
        throw CertificateException("Not a server")

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}
