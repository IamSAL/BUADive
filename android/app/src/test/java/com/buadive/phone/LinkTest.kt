package com.buadive.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

class LinkTest {
    private val pin = "0123456789abcdef".repeat(4)

    @Test
    fun `opens a handoff from a Mac on Tailscale`() {
        val link = Link(Mac("https://my-mac.tail1234.ts.net:8443", null), "Ab3_-xyz")
        assertEquals(link, readLink("buadive://open?base=https%3A%2F%2Fmy-mac.tail1234.ts.net%3A8443&code=Ab3_-xyz"))
        assertEquals(link, readLink("buadive://open?base=https://MY-mac.tail1234.ts.net:8443/&code=Ab3_-xyz"))
        assertEquals("my-mac.tail1234.ts.net", link.mac.host)
    }

    @Test
    fun `opens a handoff from a Mac on the same Wi-Fi only with a certificate`() {
        val base = "https://192.168.1.20:8789"
        assertEquals(Link(Mac(base, pin), "code"), readLink("buadive://open?base=$base&code=code&pin=$pin"))
        for (bad in listOf("", "&pin=", "&pin=abc", "&pin=${pin.uppercase()}", "&pin=${pin}0")) {
            assertNull(bad, readLink("buadive://open?base=$base&code=code$bad"))
        }
    }

    @Test
    fun `reads the code on the Mac`() {
        assertEquals(Link(Mac("https://mac.ts.net", null), "code"), readLink(" https://mac.ts.net:443/#pair=code\n"))
        assertNull(readLink("https://192.168.1.20:8789/#pair=code"))
        assertTrue(isWifiCode("https://192.168.1.20:8789/#pair=code"))
        assertFalse(isWifiCode("https://mac.ts.net/#pair=code"))
        assertFalse(isWifiCode("https://192.168.1.20:8789/"))
    }

    @Test
    fun `refuses addresses that are not the user's Mac`() {
        val bases = listOf(
            "", "http://mac.ts.net", "https://example.com", "https://mac.ts.net.example.com", "https://ts.net",
            "https://evil-ts.net", "https://.ts.net", "https://user@mac.ts.net", "https://mac.ts.net@example.com",
            "https://mac.ts.net/path", "https://mac.ts.net?x=1", "https://mac.ts.net%23@example.com",
            "https://mac.ts.net%23x", "https://mac.ts.net:0", "https://mac.ts.net:99999", "javascript:alert(1)", "file:///data",
        )
        for (base in bases) assertNull(base, readLink("buadive://open?base=$base&code=code"))
        val hosts = listOf(
            "8.8.8.8", "172.15.0.1", "172.32.0.1", "192.169.0.1", "10.0.0.256", "10.0.0", "010.0.0.1", "0x0a000001",
            "100.64.0.1", "127.0.0.1", "10.0.0.1.example.com", "localhost", "[::1]", "mac.ts.net",
        )
        for (host in hosts) assertNull(host, readLink("buadive://open?base=https://$host&code=code&pin=$pin"))
        for (host in listOf("10.0.0.1", "172.16.0.1", "172.31.255.255", "169.254.1.1")) {
            assertEquals(host, readLink("buadive://open?base=https://$host&code=code&pin=$pin")?.mac?.host)
        }
    }

    @Test
    fun `tells Tailscale addresses from public ones`() {
        fun at(address: String) = isTailscale(InetAddress.getByName(address).address)
        for (own in listOf("100.64.0.1", "100.127.255.254", "fd7a:115c:a1e0::1")) assertTrue(own, at(own))
        for (other in listOf("100.63.0.1", "100.128.0.1", "10.0.0.1", "192.168.1.2", "8.8.8.8", "2606:4700::1111", "fd00::1")) {
            assertFalse(other, at(other))
        }
    }

    @Test
    fun `refuses malformed links`() {
        val base = "base=https://mac.ts.net"
        val links = listOf(
            "", "hello", "buadive://open", "buadive://other?$base&code=code", "buadive://open/x?$base&code=code",
            "buadive:open?$base&code=code", "buadive://open?$base", "buadive://open?$base&code=", "buadive://open?$base&code=a%20bcd",
            "buadive://open?$base&code=code&code=other", "buadive://open?$base&code=co%2", "buadive://open?$base&code=code#x",
            "intent://open?$base&code=code", "https://mac.ts.net/#code", "https://mac.ts.net/#pair=", "https://mac.ts.net/#pair=a/b/c",
        )
        for (link in links) assertNull(link, readLink(link))
    }

    @Test
    fun `compares pages by origin`() {
        assertEquals("https://mac.ts.net", originOf("https://Mac.ts.net:443/a?b#c"))
        assertEquals("https://mac.ts.net:8443", originOf("https://mac.ts.net:8443/"))
        for (page in listOf(null, "about:blank", "http://mac.ts.net", "https://a@mac.ts.net/", "data:text/html,x")) {
            assertNull(page, originOf(page))
        }
    }
}
