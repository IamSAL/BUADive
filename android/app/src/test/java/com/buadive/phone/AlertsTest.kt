package com.buadive.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AlertsTest {
    private val send = Approval("a1", "Clicking \"Send\"", "Mail", "")
    private val turn = Turn("Open Chrome", "Chrome is open.")
    private val idle = MacState(false, null, turn)
    private val busy = MacState(true, null, turn)
    private val asking = MacState(true, send, turn)

    private fun Alerts.see(state: MacState, onScreen: Boolean = false, approvals: Boolean = true, finished: Boolean = true) =
        next(state, onScreen, approvals, finished)

    @Test
    fun `asks once and takes the question back when it is answered anywhere`() {
        val alerts = Alerts(false)
        assertEquals(listOf(Alert.Ask(send)), alerts.see(asking))
        assertEquals(emptyList<Alert>(), alerts.see(asking))
        assertEquals(listOf(Alert.Unask), alerts.see(busy))
        val next = send.copy(id = "a2")
        alerts.see(asking)
        assertEquals(listOf(Alert.Ask(next)), alerts.see(asking.copy(approval = next)))
    }

    @Test
    fun `does not ask again for an answer the Mac already has`() {
        val alerts = Alerts(true)
        alerts.see(asking)
        alerts.answered("a1")
        assertEquals(emptyList<Alert>(), alerts.see(asking))
    }

    @Test
    fun `asks again when the answer never arrived`() {
        val alerts = Alerts(true)
        alerts.see(asking)
        alerts.unanswered()
        assertEquals(listOf(Alert.Ask(send)), alerts.see(asking))
    }

    @Test
    fun `moves a question between the app and the shade`() {
        val alerts = Alerts(true)
        assertEquals(emptyList<Alert>(), alerts.see(asking, onScreen = true))
        assertEquals(listOf(Alert.Ask(send)), alerts.see(asking))
        assertEquals(listOf(Alert.Unask), alerts.see(asking, onScreen = true))
    }

    @Test
    fun `reports the end of a run once`() {
        val alerts = Alerts(false)
        assertEquals(emptyList<Alert>(), alerts.see(idle))
        assertEquals(emptyList<Alert>(), alerts.see(busy))
        assertEquals(listOf(Alert.Finished(turn)), alerts.see(idle))
        assertEquals(emptyList<Alert>(), alerts.see(idle))
        assertEquals(listOf(Alert.Finished(turn)), Alerts(true).see(idle))
    }

    @Test
    fun `stays quiet about a run that ended on screen or when turned off`() {
        assertEquals(emptyList<Alert>(), Alerts(true).see(idle, onScreen = true))
        assertEquals(emptyList<Alert>(), Alerts(true).see(idle, finished = false))
        assertEquals(emptyList<Alert>(), Alerts(true).see(asking, approvals = false))
        val alerts = Alerts(true)
        alerts.see(idle, onScreen = true)
        assertEquals(emptyList<Alert>(), alerts.see(idle))
    }

    @Test
    fun `reads the state the Mac sends`() {
        val state = readState(
            """{"running":true,"approval":{"id":"a1","action":"Clicking \"Send\"","target":"Mail","detail":null},
            "thread":{"id":"t","turns":[{"you":"Hi","dive":"Hello"},{"you":"Open Chrome","dive":null}]}}""",
        )
        assertEquals(MacState(true, send, Turn("Open Chrome", null)), state)
        assertEquals(MacState(false, null, null), readState("""{"running":false,"approval":null,"thread":{"id":null,"turns":[]}}"""))
        for (other in listOf("""{"ping":3}""", "", "[]", """{"running":true,"approval":{}}""")) assertNull(other, readState(other))
    }

    @Test
    fun `waits longer after each failure, up to ten minutes`() {
        assertEquals(listOf(1_000L, 2_000L, 4_000L, 8_000L), (0..3).map { retryDelay(it, 1.0) })
        assertEquals(600_000L, retryDelay(10, 1.0))
        assertEquals(600_000L, retryDelay(1_000, 1.0))
        assertTrue(retryDelay(1_000, 0.0) == 300_000L)
    }
}
