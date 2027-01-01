package com.buadive.phone

import android.annotation.SuppressLint
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

private const val APPROVAL = 2
private const val FINISHED = 3
private const val LOST = 4
private const val PROBLEM = 5
private const val LONGEST_TITLE = 60

/**
 * What the service shows in the notification shade for one computer. [tag] keeps those of several apart
 * and is null for the first, which is the only one most phones have.
 */
class Notices(private val context: Context, private val base: String = "", private val tag: String? = null) {
    private val manager = NotificationManagerCompat.from(context)
    private val keyguard = context.getSystemService(KeyguardManager::class.java)
    private val power = context.getSystemService(PowerManager::class.java)
    private var approval: Approval? = null
    private var finished: Turn? = null

    /** Set while there are several computers, so each notification says which one it is about. */
    var computer: Computer? = null

    init {
        channel("connection", R.string.channel_connection, R.string.channel_connection_about, NotificationManager.IMPORTANCE_LOW)
        channel("approvals", R.string.channel_approvals, R.string.channel_approvals_about, NotificationManager.IMPORTANCE_HIGH)
        channel("finished", R.string.channel_finished, R.string.channel_finished_about, NotificationManager.IMPORTANCE_DEFAULT)
        channel("lost", R.string.channel_lost, R.string.channel_lost_about, NotificationManager.IMPORTANCE_DEFAULT)
    }

    private fun channel(id: String, name: Int, about: Int, importance: Int) {
        val channel = NotificationChannel(id, context.getString(name), importance)
        channel.description = context.getString(about)
        channel.setShowBadge(id != "connection")
        manager.createNotificationChannel(channel)
    }

    /** The notice Android requires while the connection stays open. */
    fun connection(title: String): Notification =
        build("connection", title, null)
            .setOngoing(true)
            .setSilent(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .build()

    fun showConnection(title: String) = show(ConnectionService.NOTICE, connection(title))

    /** Takes back what an ended process left: questions that may be answered by now, and computers no longer in [tags]. */
    fun clearLeftovers(tags: List<String?>) = manager.activeNotifications
        .filter { it.id == APPROVAL || it.id == PROBLEM || (it.tag != null && it.tag !in tags) }
        .forEach { manager.cancel(it.tag, it.id) }

    fun clearAll() = manager.cancelAll()

    fun ask(approval: Approval) {
        this.approval = approval
        showApproval(silent = false)
    }

    fun unask() {
        approval = null
        manager.cancel(tag, APPROVAL)
        manager.cancel(tag, PROBLEM)
    }

    fun answering() {
        show(APPROVAL, build("approvals", context.getString(R.string.sending), null).setSilent(true).build())
    }

    fun finished(turn: Turn?) {
        finished = turn ?: Turn("", null)
        showFinished(silent = false)
    }

    fun lost() {
        val title = computer?.let { context.getString(R.string.lost_named, it.name) } ?: context.getString(R.string.lost_title)
        show(LOST, build("lost", title, context.getString(R.string.lost_text)).build())
    }

    fun found() = manager.cancel(tag, LOST)

    fun problem(title: Int, text: Int) =
        show(PROBLEM, build("approvals", context.getString(title), context.getString(text)).build())

    /** The app shows all of this itself once it is on screen. */
    fun clearSeen() {
        finished = null
        manager.cancel(tag, FINISHED)
        manager.cancel(tag, PROBLEM)
    }

    fun clear() {
        unask()
        clearSeen()
        found()
    }

    /** Hides or shows private details again. Android announces an unlock before isDeviceLocked knows of it. */
    fun lockChanged(unlocked: Boolean) {
        val hide = !unlocked && isLocked()
        if (isPosted(APPROVAL)) showApproval(silent = true, hide)
        if (isPosted(FINISHED)) showFinished(silent = true, hide)
    }

    private fun showApproval(silent: Boolean, hide: Boolean = isLocked()) {
        val approval = approval ?: return
        val title = context.getString(R.string.approval_title)
        val hidden = hidden("approvals", title, R.string.approval_hidden)
        if (hide) return show(APPROVAL, hidden.setSilent(silent).build())
        val lines = listOf(approval.action, approval.target, approval.detail).filter(String::isNotEmpty)
        show(
            APPROVAL,
            build("approvals", title, lines.take(2).joinToString(" · "))
                .setStyle(NotificationCompat.BigTextStyle().bigText(lines.joinToString("\n")))
                .addAction(answer(approval, true))
                .addAction(answer(approval, false))
                .setPublicVersion(hidden.build())
                .setSilent(silent)
                .build(),
        )
    }

    private fun showFinished(silent: Boolean, hide: Boolean = isLocked()) {
        val turn = finished ?: return
        val title = context.getString(R.string.finished_title)
        val hidden = hidden("finished", title, R.string.finished_hidden)
        if (hide) return show(FINISHED, hidden.setSilent(silent).build())
        val answer = turn.dive ?: title
        val short = answer.length <= LONGEST_TITLE && '\n' !in answer
        val text = if (short) turn.you else answer
        show(
            FINISHED,
            build("finished", if (short) answer else title, text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setPublicVersion(hidden.build())
                .setSilent(silent)
                .build(),
        )
    }

    private fun hidden(channel: String, title: String, text: Int) =
        build(channel, title, context.getString(text)).addAction(
            NotificationCompat.Action.Builder(0, context.getString(R.string.unlock), openApp())
                .setAuthenticationRequired(true).build(),
        )

    /** Some phones show private notifications while locked, so the details are left out until it is unlocked. */
    private fun isLocked() = keyguard.isDeviceSecure && (keyguard.isDeviceLocked || !power.isInteractive)

    private fun answer(approval: Approval, allow: Boolean): NotificationCompat.Action {
        val intent = Intent(context, ConnectionService::class.java)
            .setAction(if (allow) ConnectionService.ALLOW else ConnectionService.DENY)
            // Otherwise every question shares one intent, and a tap on an old one would answer the newest.
            .setIdentifier(questionId(base, approval.id))
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        return NotificationCompat.Action.Builder(
            0,
            context.getString(if (allow) R.string.allow else R.string.deny),
            PendingIntent.getForegroundService(context, 0, intent, flags),
        ).setAuthenticationRequired(true).build()
    }

    private fun build(channel: String, title: String, text: String?) =
        NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_notification)
            .setColor(context.getColor(R.color.blue))
            .setContentTitle(title)
            .setContentText(text?.ifEmpty { null })
            .setSubText(computer?.name)
            .setContentIntent(openApp())
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)

    private fun openApp(): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
        // The extra alone would not tell one computer's intent from another's.
        computer?.let { intent.putExtra(MainActivity.AT, it.mac.base).setIdentifier(it.mac.base) }
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)
    }

    private fun isPosted(id: Int) = manager.activeNotifications.any { it.id == id && it.tag == tag }

    // Without the permission Android drops the notification, which is what the user chose.
    @SuppressLint("MissingPermission")
    private fun show(id: Int, notification: Notification) = manager.notify(tag, id, notification)
}
