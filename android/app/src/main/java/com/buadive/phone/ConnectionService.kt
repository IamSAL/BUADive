package com.buadive.phone

import android.app.AlarmManager
import android.app.KeyguardManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject
import java.io.IOException
import kotlin.math.max
import kotlin.random.Random

// Each computer pings every 20 seconds.
private const val SILENCE = 50_000L
private const val LOST_AFTER = 120_000L
private const val WAKE_EVERY = 120_000L

/** Keeps a connection to each watched computer open and turns what they report into notifications. */
class ConnectionService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val store by lazy { Store(this) }
    private val notices by lazy { Notices(this) }
    private val alarms by lazy { getSystemService(AlarmManager::class.java) }
    private val networks by lazy { getSystemService(ConnectivityManager::class.java) }
    private val wake by lazy {
        getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "dive:connect")
            .apply { setReferenceCounted(false) }
    }

    private var lines = emptyList<Line>()
    private var shown: String? = null

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            main.post {
                lines.forEach { it.reconnectNow() }
                tick()
            }
        }
    }

    private val lock = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            lines.forEach { it.notices.lockChanged(unlocked = intent.action == Intent.ACTION_USER_PRESENT) }
            // The retries are far apart by now if a computer was off for long.
            if (intent.action == Intent.ACTION_SCREEN_ON) {
                lines.forEach { it.retryNow() }
                tick()
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        // A question left by an ended process may be answered by now. The Mac says whether it still asks.
        notices.clearLeftovers(store.watched().map { tag(it.mac) })
        networks.registerDefaultNetworkCallback(network)
        val changes = IntentFilter(Intent.ACTION_USER_PRESENT)
        changes.addAction(Intent.ACTION_SCREEN_OFF)
        changes.addAction(Intent.ACTION_SCREEN_ON)
        // The lock screen is another app, so an unexported receiver would miss the unlock. Only Android's
        // own apps can send these.
        ContextCompat.registerReceiver(this, lock, changes, ContextCompat.RECEIVER_EXPORTED)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            val title = connection().also { shown = it }
            ServiceCompat.startForeground(
                this, NOTICE, notices.connection(title), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            )
        } catch (_: IllegalStateException) {
            // Android refuses some restarts from the background. Opening the app starts it again.
            stopSelf()
            return START_NOT_STICKY
        }
        if (!refresh()) return START_NOT_STICKY
        val (base, id) = intent?.identifier?.let(::readQuestion) ?: return START_STICKY
        lines.find { it.mac.base == base }?.answer(id, intent.action == ALLOW)
        return START_STICKY
    }

    override fun onDestroy() {
        instance = null
        // Whatever still arrives from other threads finds nothing left to reconnect.
        lines.forEach { it.close() }
        lines = emptyList()
        main.removeCallbacksAndMessages(null)
        networks.unregisterNetworkCallback(network)
        unregisterReceiver(lock)
        alarms.cancel(alarm())
        wake.release()
        super.onDestroy()
    }

    /** Follows the settings and the pairings. False when there is nothing left to do. */
    private fun refresh(): Boolean {
        val watched = store.watched()
        for (gone in lines.filter { line -> watched.none { it.mac == line.mac } }) gone.end()
        if (watched.isEmpty()) {
            stop()
            return false
        }
        val several = store.computers.size > 1
        lines = watched.map { one -> lines.find { it.mac == one.mac } ?: Line(one) }
        lines.zip(watched).forEach { (line, one) -> line.follow(one, several) }
        showConnection()
        tick()
        return true
    }

    private fun stop() {
        lines = emptyList()
        notices.clearAll()
        store.computers.forEach { store.setRunning(it.mac, false) }
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /** Does whatever is due, then plans the next look. */
    private fun tick() {
        if (lines.isEmpty()) return
        val now = SystemClock.elapsedRealtime()
        lines.forEach { it.look(now) }
        main.removeCallbacks(ticker)
        main.postDelayed(ticker, (lines.minOf { it.due() } - now).coerceAtLeast(1_000))
        // The handler stands still while the phone sleeps. Only an alarm wakes it, even in Doze.
        alarms.setAndAllowWhileIdle(AlarmManager.ELAPSED_REALTIME_WAKEUP, lines.minOf { it.wakeAt(now) }, alarm())
    }

    private val ticker = Runnable { tick() }

    private fun alarm() = PendingIntent.getForegroundService(
        this, 0, Intent(this, ConnectionService::class.java), PendingIntent.FLAG_IMMUTABLE,
    )

    private fun tag(mac: Mac) = mac.base.takeIf { mac != store.mac }

    private fun connection(): String {
        val connected = lines.filter { it.connected }
        val names = connected.ifEmpty { lines }.mapNotNull { it.notices.computer?.name }.joinToString(", ")
        return when {
            names.isEmpty() -> getString(if (connected.isEmpty()) R.string.reconnecting else R.string.connected)
            else -> getString(if (connected.isEmpty()) R.string.reconnecting_named else R.string.connected_named, names)
        }
    }

    private fun showConnection() {
        val title = connection()
        if (title != shown) notices.showConnection(title)
        shown = title
    }

    /** The connection to one computer. */
    private inner class Line(private var computer: Computer) {
        val mac = computer.mac
        val notices = Notices(this@ConnectionService, mac.base, tag(mac))
        private val alerts = Alerts(store.running(mac))
        private val client = httpClient(mac)
        private var cookie: String? = null
        private var socket: WebSocket? = null
        private var state: MacState? = null
        private var heardAt = 0L
        private var lostAt = SystemClock.elapsedRealtime()
        private var toldLost = false
        private var attempt = 0
        private var retryAt = 0L
        var connected = false
            private set

        fun follow(now: Computer, several: Boolean) {
            notices.computer = now.takeIf { several }
            val cookie = store.cookie(mac)
            if (cookie != this.cookie || now.events != computer.events) {
                if (cookie != this.cookie) state = null
                this.cookie = cookie
                close()
                attempt = 0
                retryAt = 0
            }
            computer = now
            if (onScreen) {
                notices.clearSeen()
                retryNow()
            }
            state?.let(::notify)
        }

        fun close() {
            val open = socket
            socket = null
            open?.cancel()
        }

        fun end() {
            close()
            notices.clear()
            store.setRunning(mac, false)
        }

        fun look(now: Long) {
            if (socket != null && now - heardAt >= SILENCE) dropped(socket!!)
            if (socket == null && now >= retryAt) connect()
            if (!connected && !toldLost && now - lostAt >= LOST_AFTER) {
                toldLost = true
                notices.lost()
            }
        }

        fun due() = listOfNotNull(
            if (socket == null) retryAt else heardAt + SILENCE,
            if (connected || toldLost) null else lostAt + LOST_AFTER,
        ).min()

        fun wakeAt(now: Long) = max(now + WAKE_EVERY, if (socket == null) retryAt else 0)

        fun retryNow() {
            if (socket == null) retryAt = 0
        }

        fun reconnectNow() {
            // Android also reports the network that was there all along, during the first attempt.
            if (attempt == 0 && !connected && socket != null) return
            // An open socket does not survive a change of network, but nothing reports that.
            socket?.let(::dropped)
            attempt = 0
            retryAt = 0
        }

        fun isConnecting() = socket != null && !connected

        private fun connect() {
            wake.acquire(20_000)
            heardAt = SystemClock.elapsedRealtime()
            socket = client.newWebSocket(request(mac, computer.events, cookie!!).build(), Events())
        }

        private fun dropped(from: WebSocket) {
            if (from !== socket) return
            from.cancel()
            socket = null
            val now = SystemClock.elapsedRealtime()
            if (connected) {
                connected = false
                lostAt = now
                showConnection()
            }
            retryAt = now + retryDelay(attempt++, Random.nextDouble())
        }

        private fun heard(message: String) {
            heardAt = SystemClock.elapsedRealtime()
            if (!connected) {
                connected = true
                attempt = 0
                toldLost = false
                notices.found()
                showConnection()
                if (lines.none { it.isConnecting() }) wake.release()
            }
            readState(message)?.let {
                state = it
                notify(it)
            }
        }

        private fun notify(state: MacState) {
            val changes = alerts.next(state, onScreen, store.approvals, store.finished)
            if (store.running(mac) != alerts.running) store.setRunning(mac, alerts.running)
            for (change in changes) when (change) {
                is Alert.Ask -> notices.ask(change.approval)
                Alert.Unask -> notices.unask()
                is Alert.Finished -> notices.finished(change.turn)
            }
        }

        private fun removed(cookie: String) {
            store.refuse(mac, cookie)
            refresh()
        }

        fun answer(id: String, allow: Boolean) {
            // Android 12 and later ask for the unlock themselves.
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && getSystemService(KeyguardManager::class.java).isDeviceLocked) {
                notices.problem(R.string.locked_title, R.string.locked_text)
                return
            }
            notices.answering()
            wake.acquire(25_000)
            val cookie = cookie!!
            val body = JSONObject().put("id", id).put("allow", allow).toString().toRequestBody("application/json".toMediaType())
            val request = request(mac, "/api/approval", cookie).header("X-Dive", "1").post(body).build()
            client.newCall(request).enqueue(object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    main.post { answered(id, null, cookie) }
                }

                override fun onResponse(call: Call, response: Response) {
                    val status = response.use { it.code }
                    main.post { answered(id, status, cookie) }
                }
            })
        }

        private fun answered(id: String, status: Int?, cookie: String) {
            if (this !in lines) return
            if (status == 401) return removed(cookie)
            if (status == 200 || status == 409) {
                alerts.answered(id)
                notices.unask()
                if (status == 409) notices.problem(R.string.answered_title, R.string.answered_text)
            } else {
                alerts.unanswered()
                notices.unask()
            }
            state?.let(::notify)
            if (status != 200 && status != 409) notices.problem(R.string.unsent_title, R.string.unsent_text)
        }

        private inner class Events : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                main.post { if (webSocket === socket) heard(text) }
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) = lost(webSocket, null)

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = lost(webSocket, response?.code)

            private fun lost(webSocket: WebSocket, status: Int?) {
                main.post {
                    if (webSocket !== socket) return@post
                    if (status == 401) return@post removed(cookie!!)
                    dropped(webSocket)
                    tick()
                }
            }
        }
    }

    companion object {
        const val NOTICE = 1
        const val ALLOW = "allow"
        const val DENY = "deny"

        private var instance: ConnectionService? = null

        /** Whether the user is looking at the app, which then shows everything itself. */
        var onScreen = false
            set(value) {
                field = value
                instance?.refresh()
            }

        /** Starts, updates or stops the service after a change. Main thread only. */
        fun sync(context: Context) {
            val service = instance
            if (service != null) {
                service.refresh()
            } else if (Store(context).watched().isNotEmpty()) {
                context.startForegroundService(Intent(context, ConnectionService::class.java))
            }
        }
    }
}
