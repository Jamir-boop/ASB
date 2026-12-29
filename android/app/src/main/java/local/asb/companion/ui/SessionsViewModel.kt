package local.asb.companion.ui

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonPrimitive
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Mark
import local.asb.companion.data.Message
import local.asb.companion.data.Palette
import local.asb.companion.data.PhoneAnswer
import local.asb.companion.net.AnswerReply
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError
import local.asb.companion.net.Decision
import local.asb.companion.net.REPLACED_REQUEST
import local.asb.companion.net.DashboardResult
import local.asb.companion.notify.LiveUpdate
import local.asb.companion.notify.ScreenPoll
import local.asb.companion.notify.update as updateBaseline

data class UiState(
    val dashboard: Dashboard? = null,
    val filter: Filter = Filter(),
    val offline: Boolean = false,
    val banner: String? = null,
    val busyIds: Set<String> = emptySet(),
    val lastError: String? = null,
    val revoked: Boolean = false,
    val refreshing: Boolean = false,
    val view: String = "comfortable",
    val pet: String = "off",
    val openingIds: Set<String> = emptySet(),
    val readConfirmedIds: Set<String> = emptySet(),
    /** The last failed action of a row, as the desktop row panel error. */
    val actionErrors: Map<String, String> = emptyMap(),
    /** The kind of endpoint that gave the last dashboard: lan, zerotier, or tailscale. */
    val path: String? = null,
    /** The engine of the dashboard on screen ("" is the paired PC); actions on its rows go to it. */
    val engine: String = "",
    /** The time of the last good dashboard read (0 before the first); the Offline band shows its age. */
    val lastUpdateMs: Long = 0,
    /** The PC switch for message text on the engine on screen; null before a read or from an older PC. */
    val sendText: Boolean? = null,
    val sendTextRead: Boolean = false,
    /** The rows are from an earlier read of the process; no list read of this model has succeeded yet. */
    val seeded: Boolean = false,
)

private const val SEED_MAX_AGE_MS = 120_000L

class SessionsViewModel(
    private val api: AsbApi,
    private val serverName: String,
    initiallyRevoked: Boolean = false,
    private val saveBaseline: (Map<String, Mark>, String) -> Unit = { _, _ -> },
    private val notificationMutex: Mutex = Mutex(),
    private val loadBaseline: (String) -> Map<String, Mark>? = { null },
    initialView: String = "comfortable",
    private val savePalette: (Palette) -> Unit = {},
    private val showLive: (Dashboard, String) -> Unit = { _, _ -> },
    /** Counts the default-network changes (AsbApp.networkChanges). */
    private val networkChanges: StateFlow<Long> = MutableStateFlow(0L),
    initialPet: String = "off",
    /** What this poll does, for the live service (AsbApp.screenPoll). */
    private val screenPoll: MutableStateFlow<ScreenPoll> = MutableStateFlow(ScreenPoll.OFF),
    /** The rows that this process read last (AsbApp.liveUpdates); young ones show until the first read ends. */
    lastRows: LiveUpdate? = null,
) : ViewModel() {
    private val seed = lastRows?.takeIf { System.currentTimeMillis() - it.atMs in 0 until SEED_MAX_AGE_MS }
    // lastUpdateMs is the time of that read, so a notification tap still waits for a newer one. sendTextRead stays false, and
    // the screen asks for the text switch only after the first good read: a failed hello before it must not end the wait of the tap.
    private val mutableState = MutableStateFlow(UiState(revoked = initiallyRevoked, view = initialView, pet = initialPet,
        dashboard = seed?.let { Dashboard(threads = it.threads) }, engine = seed?.engine.orEmpty(), lastUpdateMs = seed?.atMs ?: 0,
        sendText = seed?.let { api.knownHello(it.engine)?.sendText }, seeded = seed != null))
    val state: StateFlow<UiState> = mutableState.asStateFlow()
    // The first rows of the seed came with no messages, so the messages of the first real read count as seen, not as new.
    var seenMessages: Set<Message>? = null
        set(value) { if (!state.value.seeded) field = value }
    /** The first visible session ("" at the top of the list), so a rotation or a return from Settings can show it again. */
    var anchorId: String? = null
    /** The drafts, their sends, and the last turns, which live longer than the chat screen. */
    internal val chats = ChatMemory()
    private val pollMutex = Mutex()
    private var etag: String? = null
    // Only the engine that gave the etag can answer 304 to it.
    private var etagEngine = ""
    private var offlineFailures = 0
    private var seenNetwork = networkChanges.value
    /**
     * At each poll start and after a network change the next good dashboard also reads hello, so new PC addresses
     * (ZeroTier selected later on the PC) and the engines of the machine group reach the phone.
     */
    private var learnAddresses = false
    private val readTimers = mutableMapOf<String, Job>()

    /** The AI accounts with waiting messages, or null when the read failed. */
    suspend fun waitingAccounts(engine: String) = try {
        api.connectorInbox(engine)
    } catch (cause: AsbError) {
        // The optional inbox must not make the session list go offline.
        if (cause === AsbError.NotPaired) showError(cause)
        null
    }

    fun setFilter(filter: Filter) { mutableState.update { it.copy(filter = filter) } }
    fun setPet(pet: String) { mutableState.update { it.copy(pet = pet) } }
    fun setView(view: String) { mutableState.update { it.copy(view = view) } }
    fun dismissBanner() { mutableState.update { it.copy(banner = null) } }
    fun showBanner(message: String) { mutableState.update { it.copy(banner = message) } }
    fun clearError() { mutableState.update { it.copy(lastError = null) } }

    suspend fun poll() {
        if (!pollMutex.tryLock()) return
        learnAddresses = true
        screenPoll.value = ScreenPoll.LIVE
        try {
            while (currentCoroutineContext().isActive && !state.value.revoked) {
                // Also a change while the screen was stopped: the user turns on ZeroTier in its own app.
                if (networkChanges.value != seenNetwork) {
                    seenNetwork = networkChanges.value
                    // A new VPN can need a few seconds, so the first offline retry comes after 3 s.
                    offlineFailures = -1
                    learnAddresses = true
                }
                val archived: Boolean
                val waitMs = notificationMutex.withLock {
                    archived = state.value.filter.archived
                    fetchDashboard(archived = archived)
                }
                if (state.value.revoked) return
                if (learnAddresses && !state.value.offline) {
                    learnAddresses = false
                    try { api.hello() } catch (_: AsbError) {}
                }
                withTimeoutOrNull(waitMs) {
                    combine(networkChanges, state) { network, current ->
                        network != seenNetwork || current.filter.archived != archived
                    }.first { it }
                }
            }
        } finally {
            screenPoll.value = ScreenPoll.OFF
            pollMutex.unlock()
        }
    }

    // The list on screen at the last good read of the message text switch.
    private var sendTextList: UiState? = null

    /** Reads the message text switch when the list on screen needs it (see [sendTextDue]), until it is canceled. */
    suspend fun watchSendText() {
        while (true) {
            val shown = state.first { sendTextDue(it, sendTextList) }
            sendTextList = shown.takeIf { refreshSendText(shown.engine) }
            // After a failure, the next list read tries again.
            if (sendTextList == null) state.first { it.lastUpdateMs != shown.lastUpdateMs }
        }
    }

    /** Reads the message text switch before the cards offer chat for this engine; false when the read failed. */
    private suspend fun refreshSendText(engine: String): Boolean {
        val hello = try { api.hello(engine) } catch (_: AsbError) { null }
        mutableState.update { if (it.engine == engine) it.copy(sendText = hello?.sendText, sendTextRead = true) else it }
        return hello != null
    }

    fun refresh() {
        if (state.value.refreshing || state.value.revoked) return
        mutableState.update { it.copy(refreshing = true) }
        viewModelScope.launch {
            try {
                notificationMutex.withLock { fetchDashboard(force = true) }
            } finally {
                mutableState.update { it.copy(refreshing = false) }
            }
        }
    }

    /** Runs [action] on row [id]; [body] is the JSON body of the request (a mute has its duration). */
    fun action(id: String, action: String, body: String = "{}") {
        if (state.value.revoked || id in state.value.busyIds) return
        val row = state.value.dashboard?.threads?.find { it.id == id } ?: return
        if (action == "open" && !row.canOpen) {
            val name = row.machineName.ifEmpty { "another machine" }
            val banner = when {
                row.remote -> "On $name. Open it on $name."
                row.surface == "cli" -> "Runs in a terminal. ASB does not open CLI sessions."
                else -> "This session has no direct link."
            }
            mutableState.update { it.copy(banner = banner) }
            return
        }
        // The tap decides the engine and, for a pin move, the order that the user saw.
        val engine = state.value.engine
        var apiAction = action
        var payload = body
        if (action == "pin-up" || action == "pin-down") {
            val direction = if (action == "pin-up") "up" else "down"
            val visible = filteredRows(state.value.dashboard?.threads.orEmpty(), state.value.filter)
            payload = pinMoveBody(visible, id, direction) ?: run {
                mutableState.update { it.copy(banner = if (direction == "up") "Already first" else "Already last") }
                return
            }
            apiAction = "move-pin"
        }
        mutableState.update { it.copy(busyIds = it.busyIds + id,
            openingIds = if (action == "open") it.openingIds + id else it.openingIds) }
        if (action == "mark-read") showRead(id)
        viewModelScope.launch {
            try {
                api.awaitAddress(notificationMutex)
                val reply = api.action(id, apiAction, payload, engine)
                currentCoroutineContext().ensureActive()
                if (action == "open") {
                    if (reply["opened"] != JsonPrimitive(true)) {
                        throw AsbError.Server("ASB did not open this session. Try again.")
                    }
                    mutableState.update { it.copy(banner = "Opened on ${api.engineName(engine) ?: serverName}") }
                }
                // The snackbar of the old failure closes with the row's error.
                mutableState.update { it.copy(openingIds = it.openingIds - id, actionErrors = it.actionErrors - id,
                    lastError = it.lastError.takeIf { e -> e != it.actionErrors[id] }) }
                if (action == "mark-read") confirmRead(id)
                readAfterPost()
            } catch (cause: AsbError) {
                currentCoroutineContext().ensureActive()
                if (action == "mark-read") hideRead(id)
                showError(cause)
                cause.message?.let { message -> mutableState.update { it.copy(actionErrors = it.actionErrors + (id to message)) } }
            } finally {
                mutableState.update { it.copy(busyIds = it.busyIds - id, openingIds = it.openingIds - id) }
            }
        }
    }

    /**
     * The list read after a POST. The POST itself does not wait for the lock. The row stays busy until this read ends, so its
     * controls never act on the old row, also when an older read was in flight.
     */
    private suspend fun readAfterPost() = notificationMutex.withLock {
        etag = null
        fetchDashboard()
    }

    /**
     * Sends [answers] to the open question [requestId] of row [id] on the engine on screen. [done] gets the reply before the board
     * refresh. In chat [resultOnCard] selects the card, and [onError] gives it the error text.
     */
    fun answer(id: String, requestId: String, answers: List<PhoneAnswer>, nextStep: Boolean = false,
               resultOnCard: (() -> Boolean)? = null, onError: (String) -> Unit = {}, done: (AnswerReply?) -> Unit) =
        sendAnswer(id, requestId, resultOnCard, onError, done, ::answerBanner) { api.answer(id, requestId, answers, it, nextStep) }

    /** Allows or denies the open approval [requestId] of row [id], as [answer] does for a question; [plan] picks the banner words. */
    fun decide(id: String, requestId: String, decision: Decision, note: String?, plan: Boolean,
               resultOnCard: (() -> Boolean)? = null, onError: (String) -> Unit = {}, done: (AnswerReply?) -> Unit) =
        sendAnswer(id, requestId, resultOnCard, onError, done, { approvalBanner(it, decision, plan) }) { api.decide(id, requestId, decision, note, it) }

    // The answers in flight, request ID -> row ID: a row with two cards sends both answers, each once.
    private val answering = mutableMapOf<String, String>()
    // Row ID -> the lock that sends the answers of one row one after the other.
    private val answerTurns = mutableMapOf<String, Mutex>()

    private fun sendAnswer(id: String, requestId: String, resultOnCard: (() -> Boolean)?, onError: (String) -> Unit,
                           done: (AnswerReply?) -> Unit, banner: (AnswerReply) -> String?,
                           call: suspend (engine: String) -> AnswerReply) {
        // A row action in flight still holds the answers; another answer of the row does not.
        if (state.value.revoked || requestId in answering || (id in state.value.busyIds && id !in answering.values)) { done(null); return }
        answering[requestId] = id
        mutableState.update { it.copy(busyIds = it.busyIds + id) }
        val engine = state.value.engine
        val turn = answerTurns.getOrPut(id) { Mutex() }
        viewModelScope.launch {
            var replied = false
            try {
                turn.withLock {
                    if (state.value.revoked) return@launch
                    api.awaitAddress(notificationMutex)
                    val reply = call(engine)
                    currentCoroutineContext().ensureActive()
                    // The inspector can close after a reply. In chat the result stays on the card instead.
                    if (resultOnCard?.invoke() != true) {
                        val message = banner(reply) ?: if (resultOnCard != null) when (reply) {
                            is AnswerReply.Text -> reply.message
                            AnswerReply.Off -> "The PC does not allow this answer."
                            else -> "The PC did not take this answer."
                        } else null
                        if (message != null) showBanner(message)
                    }
                    mutableState.update { it.copy(actionErrors = it.actionErrors - id,
                        lastError = it.lastError.takeIf { e -> e != it.actionErrors[id] }) }
                    replied = true
                    done(reply)
                }
                readAfterPost()
            } catch (cause: AsbError) {
                currentCoroutineContext().ensureActive()
                if (resultOnCard?.invoke() == true && cause !== AsbError.NotPaired) {
                    onError(cause.message ?: "The PC did not take this answer.")
                } else {
                    showError(cause)
                    cause.message?.let { message -> mutableState.update { it.copy(actionErrors = it.actionErrors + (id to message)) } }
                }
            } finally {
                if (!replied) done(null)
                answering.remove(requestId)
                if (id !in answering.values) {
                    answerTurns.remove(id)
                    mutableState.update { it.copy(busyIds = it.busyIds - id) }
                }
            }
        }
    }

    // The card corner shows a check from the tap on Read until 1.6 s after its success. A refusal puts the old mark back.
    private fun showRead(id: String) {
        readTimers.remove(id)?.cancel()
        mutableState.update { it.copy(readConfirmedIds = it.readConfirmedIds + id) }
    }

    private fun hideRead(id: String) {
        readTimers.remove(id)?.cancel()
        mutableState.update { it.copy(readConfirmedIds = it.readConfirmedIds - id) }
    }

    private fun confirmRead(id: String) {
        showRead(id)
        readTimers[id] = viewModelScope.launch {
            delay(1600)
            hideRead(id)
        }
    }

    private suspend fun fetchDashboard(force: Boolean = false, archived: Boolean = state.value.filter.archived): Long {
        if (state.value.revoked) return 5000L
        return try {
            val result = api.dashboard(if (force) null else etag, force, etagEngine, archived = archived)
            val dashboard = when (result) {
                is DashboardResult.Fetched -> result.dashboard
                DashboardResult.NotModified -> state.value.dashboard
            }
            val engine = if (result is DashboardResult.Fetched) result.engine else state.value.engine
            // The marks of all rows and the palette take some milliseconds, so they stay off the main thread. The caller holds
            // the notification lock, so the marks are saved before the rows show.
            val palette = withContext(Dispatchers.Default) {
                dashboard?.let { saveBaseline(updateBaseline(loadBaseline(engine), it.threads), engine) }
                Palette.parse(dashboard?.palette)
            }
            withContext(Dispatchers.Main.immediate) {
                ensureActive()
                palette?.let(savePalette)
                reportPoll(ScreenPoll.LIVE)
                dashboard?.let { showLive(it, engine) }
                if (result is DashboardResult.Fetched) {
                    etag = result.etag
                    etagEngine = result.engine
                }
                offlineFailures = 0
                val firstRead = state.value.seeded
                mutableState.update { old ->
                    val before = old.dashboard?.threads.orEmpty().associate { it.id to it.state }
                    val now = dashboard?.threads.orEmpty().associate { it.id to it.state }
                    // A row that leaves the board or changes state loses its action error, as on the desktop.
                    val kept = old.actionErrors.filterKeys { id -> id in now && now[id] == before[id] }
                    old.copy(dashboard = dashboard, offline = false, path = api.endpoint?.kind, engine = engine,
                        sendText = old.sendText.takeIf { engine == old.engine },
                        sendTextRead = engine == old.engine && old.sendTextRead,
                        lastUpdateMs = if (dashboard != null) System.currentTimeMillis() else old.lastUpdateMs,
                        // A poll that ends an offline state (a dashboard failure, or an action that could not reach
                        // ASB) clears its stale message; another action error stays for its snackbar until its row error goes.
                        lastError = if (old.offline || old.lastError in (old.actionErrors - kept.keys).values) null else old.lastError,
                        actionErrors = kept, seeded = false)
                }
                if (firstRead) seenMessages = dashboard?.messages?.toSet()
                dashboard?.refreshIntervalMs?.takeIf { it == 2000L || it == 5000L } ?: 5000L
            }
        } catch (cause: AsbError) {
            withContext(Dispatchers.Main.immediate) {
                ensureActive()
                showError(cause, dashboardFailure = true)
                reportPoll(ScreenPoll.OFFLINE)
                if (cause is AsbError.Offline) {
                    // A network change sets -1, a good dashboard 0: both start again at the 3 s step.
                    offlineFailures = offlineFailures.coerceAtLeast(0) + 1
                    when (offlineFailures) { 1 -> 3000L; 2 -> 5000L; 3 -> 10000L; else -> 30000L }
                } else 5000L
            }
        }
    }

    // A read of an action or a pull can end when no poll runs.
    private fun reportPoll(value: ScreenPoll) { screenPoll.update { if (it == ScreenPoll.OFF) it else value } }

    private fun showError(cause: AsbError, dashboardFailure: Boolean = false) {
        mutableState.update {
            it.copy(offline = it.offline || dashboardFailure || cause is AsbError.Offline || cause === AsbError.PinMismatch,
                revoked = it.revoked || cause === AsbError.NotPaired,
                lastError = cause.message)
        }
    }
}

/** The banner after an answer that ends the card: Sent and Closed close the inspector, the others keep it. */
fun answerBanner(reply: AnswerReply): String? = when (reply) {
    AnswerReply.Sent -> "Answer sent"
    AnswerReply.Closed -> "Answered on the PC"
    AnswerReply.Replaced -> REPLACED_REQUEST
    // A next-step refusal stays on its card, in the PC's words, so the user can read it there.
    AnswerReply.Off, AnswerReply.Refused, is AnswerReply.Text -> null
}

/** The banner after a decision that ends the approval card, in the words of its kind. */
fun approvalBanner(reply: AnswerReply, decision: Decision, plan: Boolean): String? = when (reply) {
    AnswerReply.Sent -> when (decision) {
        Decision.Allow, Decision.AllowAlways -> if (plan) "Plan approved" else "Allowed"
        Decision.Deny -> if (plan) "Kept planning" else "Denied"
    }
    else -> answerBanner(reply)
}
