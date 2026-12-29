package local.asb.companion.notify

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.SystemClock
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.dropWhile
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import local.asb.companion.AsbApp
import local.asb.companion.MainActivity
import local.asb.companion.R
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError
import local.asb.companion.net.DashboardResult
import local.asb.companion.ui.Filter
import local.asb.companion.ui.cardTitle
import local.asb.companion.ui.filteredRows
import local.asb.companion.ui.idleAge
import local.asb.companion.ui.limitLeft

/** The last dashboard rows that the screen or the live service read, when, and from which engine ("" is the paired PC). */
data class LiveUpdate(val threads: List<Thread>, val atMs: Long, val engine: String)

/** The dashboard poll of the screens: it does not run, its last read was good, or its last read failed. */
enum class ScreenPoll { OFF, LIVE, OFFLINE }

private const val LIVE_CHANNEL = "asb_live"
private const val LIVE_ID = 1
private const val ACTION_STOP = "local.asb.companion.STOP_LIVE"
private const val MAX_LINES = 6
internal const val DONE_FLASH_MS = 8_000L
// Notification.EXTRA_REQUEST_PROMOTED_ONGOING: compileSdk 36 has no constant or setter for it (API 36.1).
private const val REQUEST_PROMOTED_ONGOING = "android.requestPromotedOngoing"

internal fun liveTitle(threads: List<Thread>): String {
    val rows = threads.filter { !it.archived }
    val pending = rows.count { it.pending }
    val working = rows.count { it.state == "working" }
    // A zero part is left out, except when both are zero.
    if (pending == 0 && working == 0) return "0 pending · 0 working"
    return listOfNotNull("$pending pending".takeIf { pending > 0 }, "$working working".takeIf { working > 0 }).joinToString(" · ")
}

private const val MAX_PENDING = 3

/**
 * At most two group lines: `Pending: ` with up to 3 pending titles in the cards' order and `+N more` for the rest, then
 * `Working: ` with the working titles that the room of [MAX_LINES] titles allows and `+N more`. A group with no rows is left out.
 */
internal fun liveLines(threads: List<Thread>): List<String> {
    val allPending = filteredRows(threads, Filter(pendingOnly = true))
    val pending = allPending.take(MAX_PENDING)
    // A pending row that works is counted once, with the pending rows.
    val working = threads.filter { !it.archived && it.state == "working" && it !in allPending }.map { cardTitle(it) }
    if (pending.isEmpty() && working.isEmpty()) return listOf("No session is working.")
    val head = pending.map { cardTitle(it) } +
        listOfNotNull("+${allPending.size - MAX_PENDING} more".takeIf { allPending.size > MAX_PENDING })
    val room = MAX_LINES - head.size
    val tail = if (working.size <= room) working else working.take(room) + "+${working.size - room} more"
    return listOfNotNull(
        head.takeIf { it.isNotEmpty() }?.joinToString(", ", prefix = "Pending: "),
        tail.takeIf { it.isNotEmpty() }?.joinToString(", ", prefix = "Working: "),
    )
}

/** The collapsed text of the group lines: one line, the groups joined with ` · `. */
internal fun liveText(lines: List<String>): String = lines.joinToString(" · ")

// Offline retries stay slow: each try can wait for every endpoint to time out. The first three pauses are 30 s, so a restart of
// the engine or a short link fault recovers soon; then 1 min, then 2 min ([failures] counts the failed reads in a row). After a
// network change one retry comes after 3 s, because a VPN that the user just turned on can need a few seconds. The failed read
// before that retry does not count.
internal fun liveIntervalMs(
    threads: List<Thread>?, offline: Boolean, afterNetworkChange: Boolean = false, requestAgeMs: Long? = null, failures: Int = 1,
): Long = if (offline && afterNetworkChange) 3_000L
    else if (offline && failures > 3) if (failures == 4) 60_000L else 120_000L
    else if (!offline && (requestAgeMs != null && requestAgeMs < 60_000L ||
        threads.orEmpty().any { !it.archived && it.state == "working" })) 5_000L else 30_000L

internal class LiveRequestWindow {
    private var previousIds = emptySet<String>()
    private var startedAtMs: Long? = null

    fun observe(reply: DashboardResult, elapsedMs: Long) {
        if (reply !is DashboardResult.Fetched) return
        // Both requests of a row with an approval and a question: a new question next to an open approval is new too.
        val ids = reply.dashboard.threads.flatMapTo(mutableSetOf()) { listOfNotNull(it.approval?.requestId, it.question?.requestId) }
        if (ids.any { it !in previousIds }) startedAtMs = elapsedMs
        previousIds = ids
    }

    fun ageMs(elapsedMs: Long): Long? = startedAtMs?.let { elapsedMs - it }
}

internal fun liveOfflineText(lastMs: Long, nowMs: Long): String =
    if (lastMs <= 0) "Offline"
    else "Offline · last update " + idleAge(lastMs, nowMs).replaceFirstChar { it.lowercaseChar() }

/** The small icon of the live notification. Android 16 Live Updates and the HyperOS island show it in the chip. */
internal enum class LiveChip { DONE, INPUT, PENDING, WORKING }

/** The chip: the icon and the short text (a count, or Done). */
internal data class LiveBadge(val chip: LiveChip, val text: String)

/** Done for a short time after a result, then the pending count, then the working count; null when nothing is. */
internal fun liveBadge(threads: List<Thread>, doneFlash: Boolean): LiveBadge? {
    if (doneFlash) return LiveBadge(LiveChip.DONE, "Done")
    val rows = threads.filter { !it.archived }
    val pending = rows.filter { it.pending }
    if (pending.isNotEmpty()) {
        val chip = if (pending.any { bits(it) and BIT_INPUT != 0 }) LiveChip.INPUT else LiveChip.PENDING
        return LiveBadge(chip, "${pending.size}")
    }
    val working = rows.count { it.state == "working" }
    return if (working > 0) LiveBadge(LiveChip.WORKING, "$working") else null
}

/**
 * True when a row has the Done mark now that it did not have in [previous], or has it in both with a newer known
 * completion time. A row that is new in the list does not count.
 * As in [diff], a row with a usage limit now or in [previous] does not count. A change of engine does not count,
 * because the read marks are per engine.
 */
internal fun newlyDone(previous: LiveUpdate?, current: LiveUpdate): Boolean {
    if (previous == null || previous.engine != current.engine) return false
    val before = previous.threads.associateBy { it.key }
    return current.threads.any { row ->
        val old = before[row.key]
        old != null && bits(row) and BIT_DONE != 0 &&
            (bits(old) and BIT_DONE == 0 || old.completionAtMs > 0 && row.completionAtMs > old.completionAtMs) &&
            limitLeft(row, current.atMs) == 0L && limitLeft(old, previous.atMs) == 0L
    }
}

internal data class LiveContent(val title: String, val lines: List<String>, val status: String?, val badge: LiveBadge?)

internal fun liveContent(update: LiveUpdate?, offline: Boolean, doneFlash: Boolean, nowMs: Long) = LiveContent(
    update?.let { liveTitle(it.threads) } ?: "ASB",
    update?.let { liveLines(it.threads) }.orEmpty(),
    if (offline) liveOfflineText(update?.atMs ?: 0, nowMs) else null,
    if (offline || update == null) null else liveBadge(update.threads, doneFlash))

/**
 * Shows the session counts in an ongoing notification. While the session screen polls, this service only
 * shows its dashboards; otherwise the service polls, and in the background it also posts the attention alerts.
 */
class LiveService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var loop: Job? = null
    private var last: LiveUpdate? = null
    private var offline = false
    private var doneUntilMs = 0L // SystemClock.elapsedRealtime() time: a wall clock change has no effect, and deep sleep counts
    private var flash: Job? = null
    private var shown: LiveContent? = null
    private val showing = Mutex()

    companion object {
        /**
         * Starts the service when the pairing is current, the switch is on, and ASB can post notifications;
         * a refused start leaves CheckWorker. onResume starts it again after the user allows notifications.
         */
        fun startIfEnabled(context: Context) {
            val store = (context.applicationContext as AsbApp).store
            if (!store.paired || store.revoked || !store.liveNotification || !Notifier.notificationsAllowed(context)) return
            try {
                ContextCompat.startForegroundService(context, Intent(context, LiveService::class.java))
            } catch (_: IllegalStateException) {
                // ForegroundServiceStartNotAllowedException: Android refused a start from the background.
            } catch (_: SecurityException) {
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, LiveService::class.java))
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as AsbApp
        if (intent?.action == ACTION_STOP) {
            app.useLiveNotification(false)
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            // Each open of the app starts the service again; the content on screen is still the current one.
            val content = shown ?: liveContent(last, offline, doneFlash = false, System.currentTimeMillis())
            val notification = build(content)
            if (Build.VERSION.SDK_INT >= 34) startForeground(LIVE_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
            else startForeground(LIVE_ID, notification)
            shown = content
        } catch (_: IllegalStateException) {
            stopSelf()
            return START_NOT_STICKY
        } catch (_: SecurityException) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (loop == null) loop = scope.launch {
            launch {
                app.liveUpdates.collect { update ->
                    if (update == null) return@collect
                    if (newlyDone(last, update)) {
                        doneUntilMs = SystemClock.elapsedRealtime() + DONE_FLASH_MS
                        flash?.cancel()
                        flash = scope.launch {
                            // 1 ms more: uptime and elapsedRealtime round to ms at different points.
                            delay(DONE_FLASH_MS + 1)
                            show()
                        }
                    }
                    last = update
                    offline = false
                    show()
                }
            }
            run(app)
        }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        getSystemService(NotificationManager::class.java).cancel(LIVE_ID)
        super.onDestroy()
    }

    private suspend fun run(app: AsbApp) {
        var api: AsbApi? = null
        var apiToken = ""
        var etag: String? = null
        // Only the engine that gave the etag can answer 304 to it.
        var etagEngine = ""
        var seenNetwork = app.networkChanges.value
        var afterNetworkChange = false
        val requestWindow = LiveRequestWindow()
        var failures = 0
        // The first good read also reads hello, so new PC addresses reach the phone.
        var learnAddresses = true
        while (scope.isActive) {
            val token = synchronized(app.store) {
                if (!app.store.paired || app.store.revoked || !app.store.liveNotification) null else app.store.token
            }
            if (token == null) { stopSelf(); return }
            val screen = app.screenPoll.value
            if (app.resumed && screen != ScreenPoll.OFF) {
                // The screen polls and retries now, also while the PC does not answer. Its baseline can be newer, so the next own
                // read is a full one.
                etag = null
                failures = 0
                if (screen == ScreenPoll.OFFLINE && !offline) { offline = true; show() }
                delay(1000)
                continue
            }
            // A hidden notification posts no alerts, so the service stops; onResume starts it again.
            if (!Notifier.notificationsAllowed(app)) { stopSelf(); return }
            if (api == null || apiToken != token) { api = app.api(); apiToken = token; etag = null }
            val current = api
            // False when the pairing is gone; null when the app opened, so the screen does not wait for the address walk of this read.
            val paired = untilScreenPolls(app) {
                app.notificationMutex.withLock {
                    try {
                        // Decoding a large dashboard stays off the main thread.
                        val reply = withContext(Dispatchers.Default) { current.dashboard(etag, etagEngine = etagEngine) }
                        requestWindow.observe(reply, SystemClock.elapsedRealtime())
                        val nowMs = System.currentTimeMillis()
                        when (reply) {
                            is DashboardResult.Fetched -> {
                                // A read while the app shows the first connection check must not mark new attention as seen.
                                etag = if (app.resumed) null else reply.etag
                                etagEngine = reply.engine
                                applyDashboardCheck(app, token, reply, post = !app.resumed)
                                app.liveUpdates.value = LiveUpdate(reply.dashboard.threads, nowMs, reply.engine)
                            }
                            DashboardResult.NotModified -> last?.let { app.liveUpdates.value = it.copy(atMs = nowMs) }
                        }
                        failures = 0
                        if (learnAddresses) {
                            learnAddresses = false
                            try { current.hello() } catch (_: AsbError) {}
                        }
                    } catch (cause: AsbError) {
                        if (cause === AsbError.NotPaired && applyDashboardCheck(app, token, null, post = false)) return@withLock false
                        if (!afterNetworkChange) failures++
                        offline = true
                        show()
                    }
                    true
                }
            }
            // The pairing is gone: stop now, so the shade does not also show Offline.
            if (paired == false) { stopSelf(); return }
            val requestAgeMs = requestWindow.ageMs(SystemClock.elapsedRealtime())
            val opened = paired == null ||
                withTimeoutOrNull(liveIntervalMs(last?.threads, offline, afterNetworkChange, requestAgeMs, failures)) {
                    merge(app.networkChanges.filter { it != seenNetwork }.map { false }, screenOpens(app).map { true }).first()
                } == true
            afterNetworkChange = app.networkChanges.value != seenNetwork
            if (afterNetworkChange) {
                seenNetwork = app.networkChanges.value
                learnAddresses = true
                failures = 0
            }
            // The poll starts just before the app counts as resumed.
            if (opened) delay(1000)
        }
    }

    /** Emits when the poll of the screens starts; a poll that already runs does not count. */
    private fun screenOpens(app: AsbApp) = app.screenPoll.dropWhile { it != ScreenPoll.OFF }.filter { it != ScreenPoll.OFF }

    /** Runs [read], but cancels it and gives null when the poll of the screens starts. */
    private suspend fun <T : Any> untilScreenPolls(app: AsbApp, read: suspend () -> T): T? = coroutineScope {
        val result = async { read() }
        val opened = launch { screenOpens(app).first(); result.cancel() }
        try { result.await() } catch (_: CancellationException) { ensureActive(); null } finally { opened.cancel() }
    }

    // Most updates change only the time, so the same content is not posted again. The rows are sorted off the main thread; the
    // lock keeps the order, so an older content never replaces a newer one.
    @SuppressLint("MissingPermission")
    private suspend fun show() = showing.withLock {
        val update = last
        val wasOffline = offline
        val doneFlash = SystemClock.elapsedRealtime() < doneUntilMs
        val content = withContext(Dispatchers.Default) { liveContent(update, wasOffline, doneFlash, System.currentTimeMillis()) }
        if (content == shown) return@withLock
        try {
            getSystemService(NotificationManager::class.java).notify(LIVE_ID, build(content))
            shown = content
        } catch (_: SecurityException) {}
    }

    private fun build(content: LiveContent): Notification {
        val (title, lines, status, badge) = content
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val stop = PendingIntent.getService(this, 0, Intent(this, LiveService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val icon = when (badge?.chip) {
            LiveChip.DONE -> R.drawable.ic_live_done
            LiveChip.INPUT -> R.drawable.ic_live_input
            LiveChip.PENDING -> R.drawable.ic_live_pending
            LiveChip.WORKING -> R.drawable.ic_live_working
            null -> R.drawable.ic_stat_asb
        }
        fun builder() = Notification.Builder(this, LIVE_CHANNEL).setSmallIcon(icon)
            .setContentTitle(title).setOngoing(true).setOnlyAlertOnce(true).setShowWhen(false)
            .setContentIntent(open).setCategory(Notification.CATEGORY_STATUS)
        return builder()
            .setContentText(status ?: liveText(lines).ifEmpty { "Checking ASB…" })
            .apply {
                // BigTextStyle, not InboxStyle: Android 16 Live Updates accept only the standard styles.
                if (lines.isNotEmpty()) setStyle(Notification.BigTextStyle().bigText(lines.joinToString("\n")).also { style ->
                    status?.let { style.setSummaryText(it) }
                })
                if (badge != null && Build.VERSION.SDK_INT >= 36) {
                    setShortCriticalText(badge.text)
                    addExtras(Bundle().apply { putBoolean(REQUEST_PROMOTED_ONGOING, true) })
                }
            }
            .addAction(Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_stat_asb), "Stop", stop).build())
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setPublicVersion(builder().apply { status?.let { setContentText(it) } }.build())
            .build()
    }
}

/** Starts the live notification again after a restart of the phone or an app update. */
class LiveStartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            LiveService.startIfEnabled(context)
        }
    }
}
