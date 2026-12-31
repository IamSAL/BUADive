package com.buadive.phone

import org.json.JSONException
import org.json.JSONObject
import kotlin.math.min

data class Approval(val id: String, val action: String, val target: String, val detail: String)
data class Turn(val you: String, val dive: String?)
data class MacState(val running: Boolean, val approval: Approval?, val turn: Turn?)

/** Reads a message from `/api/events`. Null for a ping or anything that isn't a state. */
fun readState(message: String): MacState? = try {
    val json = JSONObject(message)
    val turns = json.optJSONObject("thread")?.optJSONArray("turns")
    if (!json.has("running")) null else MacState(
        running = json.getBoolean("running"),
        approval = json.optJSONObject("approval")?.let {
            Approval(it.getString("id"), it.text("action").orEmpty(), it.text("target").orEmpty(), it.text("detail").orEmpty())
        },
        turn = turns?.optJSONObject(turns.length() - 1)?.let { Turn(it.text("you").orEmpty(), it.text("dive")) },
    )
} catch (_: JSONException) {
    null
}

private fun JSONObject.text(name: String) = if (isNull(name)) null else getString(name).trim().ifEmpty { null }

sealed interface Alert {
    data class Ask(val approval: Approval) : Alert
    data object Unask : Alert
    data class Finished(val turn: Turn?) : Alert
}

/** Decides what to notify from one state to the next. [running] is what the Mac was last known to do. */
class Alerts(running: Boolean) {
    var running = running
        private set
    private var asking: String? = null
    private var answered: String? = null

    fun next(state: MacState, onScreen: Boolean, approvals: Boolean, finished: Boolean): List<Alert> = buildList {
        val ask = state.approval?.takeIf { approvals && !onScreen && it.id != answered }
        if (ask?.id != asking) {
            asking = ask?.id
            add(if (ask == null) Alert.Unask else Alert.Ask(ask))
        }
        if (running && !state.running && finished && !onScreen) add(Alert.Finished(state.turn))
        running = state.running
    }

    fun answered(id: String) {
        answered = id
        asking = null
    }

    /** Lets [next] ask again, because the answer never reached the Mac. */
    fun unanswered() {
        asking = null
    }
}

private const val LONGEST_WAIT = 600_000L

/**
 * Doubles from one second to ten minutes, because each try keeps the phone awake for up to 20 seconds.
 * [random] is 0 to 1 and spreads the retries.
 */
fun retryDelay(attempt: Int, random: Double): Long =
    (min(LONGEST_WAIT, 1_000L shl min(attempt, 10)) * (0.5 + random / 2)).toLong()
