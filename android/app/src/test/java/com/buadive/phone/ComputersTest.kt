package com.buadive.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ComputersTest {
    private val home = Mac("https://mac-mini.tail1234.ts.net:8443", null)
    private val office = Mac("https://office-pc.tail1234.ts.net:8443", null)
    private val wifi = Mac("https://192.168.1.20:8789", "0123456789abcdef".repeat(4))

    private fun entry(base: String, more: String = "") = """{"base":"$base","name":"PC"$more}"""

    @Test
    fun `reads the page's list`() {
        val list = readComputers(
            """[{"base":"${home.base}","name":"Mac mini","notify":true,"current":false},
            {"base":"${office.base}","name":" Office\n PC ","notify":false,"current":true}]""",
            home,
        )
        assertEquals(listOf(Computer(home, "Mac mini", true, false), Computer(office, "Office PC", false, true)), list)
        assertEquals(listOf("/api/events?watch", "/api/events"), list!!.map { it.events })
        assertEquals(list, readComputers(writeComputers(list, home), home))
    }

    @Test
    fun `takes only computers of the home computer's own tailnet`() {
        val strangers = listOf(
            "", "https://office-pc.tail9999.ts.net:8443", "https://office-pc.tail1234.ts.net", "https://office-pc.tail1234.ts.net:443",
            "http://office-pc.tail1234.ts.net:8443", "https://office-pc.tail1234.ts.net:8443/", "https://office-pc.tail1234.ts.net:8443/#x",
            "https://a.office-pc.tail1234.ts.net:8443", "https://tail1234.ts.net:8443", "https://.tail1234.ts.net:8443",
            "https://Office-PC.tail1234.ts.net:8443", "https://me@office-pc.tail1234.ts.net:8443", "https://-a.tail1234.ts.net:8443",
            "https://office-pc.tail1234.ts.net.example.com:8443", "https://example.com/.tail1234.ts.net:8443",
            "https://example.com#.tail1234.ts.net:8443", "https://example.com:8443", "https://192.168.1.20:8443", "javascript:alert(1)",
        )
        for (base in strangers) {
            assertFalse(base, home.isBeside(base))
            assertEquals(base, emptyList<Computer>(), readComputers("[${entry(base)}]", home))
        }
        assertTrue(home.isBeside(office.base))
        assertFalse(home.isBeside(home.base))
        assertFalse(home.isBeside(null))
        assertFalse(Mac("https://mac.ts.net:8443", null).isBeside("https://other.ts.net:8443"))
    }

    @Test
    fun `knows no other computers on the same Wi-Fi`() {
        assertFalse(wifi.isBeside(office.base))
        assertFalse(wifi.isBeside("https://192.168.1.21:8789"))
        assertEquals(listOf(wifi), readComputers("[${entry(wifi.base)},${entry(office.base)}]", wifi)!!.map { it.mac })
    }

    @Test
    fun `survives a bad list`() {
        for (bad in listOf(null, "", "null", "{}", "[", "hello", "3")) assertNull(bad, readComputers(bad, home))
        assertEquals(emptyList<Computer>(), readComputers("[]", home))
        val odd = """[null,3,"x",[],{},{"base":null},{"base":7},${entry(office.base, ""","current":true""")},
            ${entry(office.base)},{"base":"${home.base}","name":null,"notify":"maybe","current":true}]"""
        assertEquals(listOf(Computer(office, "PC", true, true), Computer(home, "mac-mini", true, false)), readComputers(odd, home))
        val long = readComputers("""[{"base":"${home.base}","name":"${"x".repeat(900)}"}]""", home)!!
        assertEquals(40, long[0].name.length)
        val many = (1..50).joinToString(",", "[", "]") { entry("https://pc$it.tail1234.ts.net:8443") }
        assertEquals(20, readComputers(many, home)!!.size)
    }

    @Test
    fun `stores nothing for one computer as before`() {
        assertNull(writeComputers(emptyList(), home))
        assertNull(writeComputers(only(home), home))
        assertNull(writeComputers(readComputers("[${entry(home.base, ""","current":true""")}]", home)!!, home))
        assertEquals("/api/events", only(home)[0].events)
        for (kept in listOf(only(home).map { it.copy(notify = false) }, only(office))) {
            assertEquals(kept.map { it.mac to it.notify }, readComputers(writeComputers(kept, home), home)!!.map { it.mac to it.notify })
        }
    }

    @Test
    fun `lets the page reach only Dive on the other computers`() {
        for (path in listOf("/api/hello", "/api/screen.jpg?max=900", "/api/pair/3")) assertTrue(path, home.mayReach(office.base + path))
        for (path in listOf("", "/", "/assets/app.js", "/app.apk", "/apix", "//api/hello", "/#/api/", "?/api/")) {
            assertFalse(path, home.mayReach(office.base + path))
        }
        for (other in listOf("https://example.com/api/hello", "https://pc.tail9999.ts.net:8443/api/hello", "blob:x", "data:,/api/")) {
            assertFalse(other, home.mayReach(other))
        }
        assertFalse(wifi.mayReach("${office.base}/api/hello"))
    }

    @Test
    fun `sends a link to the page only for another computer of a connected phone`() {
        val link = Link(office, "code")
        assertEquals(Route.PAGE, route(link, home, connected = true))
        assertEquals(Route.REPLACE, route(link, home, connected = false))
        assertEquals(Route.REPLACE, route(link, null, connected = false))
        assertEquals(Route.PAIR, route(Link(home, "code"), home, connected = true))
        assertEquals(Route.PAIR, route(Link(home, "code"), home, connected = false))
        for (other in listOf(wifi, Mac("https://pc.tail9999.ts.net:8443", null), Mac("https://office-pc.tail1234.ts.net", null))) {
            assertEquals(Route.ASK, route(Link(other, "code"), home, connected = true))
        }
        assertEquals(Route.ASK, route(link, wifi, connected = true))
        assertEquals(Route.ASK, route(Link(wifi.copy(pin = "f".repeat(64)), "code"), wifi, connected = true))
    }

    @Test
    fun `names the computer in addresses and questions`() {
        assertEquals("#at=https%3A%2F%2Foffice-pc.tail1234.ts.net%3A8443", at(office.base))
        assertEquals(office.base to "a 1", readQuestion(questionId(office.base, "a 1")))
        assertFalse(questionId(office.base, "1") == questionId(home.base, "1"))
        assertNull(readQuestion("a1"))
    }
}
