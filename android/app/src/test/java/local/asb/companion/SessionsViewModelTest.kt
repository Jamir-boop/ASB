package local.asb.companion

import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.viewModelScope
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestCoroutineScheduler
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.ApprovalItem
import local.asb.companion.data.PhoneApproval
import local.asb.companion.net.Decision
import local.asb.companion.data.Palette
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import kotlinx.serialization.json.Json
import local.asb.companion.data.Thread
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Engine
import local.asb.companion.data.Mark
import local.asb.companion.data.Message
import local.asb.companion.ui.newMessages
import local.asb.companion.data.PhoneAnswer
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.QuestionItem
import local.asb.companion.data.QuestionOption
import local.asb.companion.data.Store
import local.asb.companion.net.AnswerReply
import local.asb.companion.net.REPLACED_REQUEST
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryEngines
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.pinnedConnections
import local.asb.companion.net.AsbError
import local.asb.companion.net.sha256Hex
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.BIT_FAILED
import local.asb.companion.notify.LiveUpdate
import local.asb.companion.notify.ScreenPoll
import local.asb.companion.notify.diff
import local.asb.companion.ui.Filter
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.UiState
import local.asb.companion.ui.sendTextDue
import okhttp3.Protocol
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class SessionsViewModelTest {
    private val scheduler = TestCoroutineScheduler()
    private val dispatcher = StandardTestDispatcher(scheduler)
    private val models = ViewModelStore()
    private val modelJobs = mutableListOf<Job>()
    private val polls = mutableListOf<Job>()
    // The model saves the marks off the main thread.
    private val baselines = java.util.Collections.synchronizedList(mutableListOf<Map<String, Mark>>())
    private val palettes = mutableListOf<Palette>()
    private lateinit var fixture: TlsTestServer
    private val server: MockWebServer get() = fixture.server
    private val fingerprint: String get() = fixture.fingerprint
    private val certificates: HandshakeCertificates get() = fixture.tls
    private var revoked = false
    private val networks = MutableStateFlow(0L)
    private val screenPoll = MutableStateFlow(ScreenPoll.OFF)
    private val helloReply = MockResponse().setBody("""{"api":1,"asbVersion":"1.8.1","deviceId":"0123456789ab","serverName":"Test PC"}""")

    @Before fun start() {
        Dispatchers.setMain(dispatcher)
        fixture = TlsTestServer.start("ASB sessions test")
    }

    @After fun stop() = runBlocking {
        try {
            polls.forEach { it.cancel() }
            models.clear()
            // A canceled request on Dispatchers.IO can still dispatch to Main before its job completes.
            await { polls.all { it.isCompleted } && modelJobs.all { it.isCompleted } }
        } finally {
            try { server.shutdown() } finally { Dispatchers.resetMain() }
        }
    }

    private fun model(
        mutex: Mutex = Mutex(),
        initiallyRevoked: Boolean = false,
        loadBaseline: (String) -> Map<String, Mark>? = { baselines.lastOrNull() },
        saveBaseline: (Map<String, Mark>, String) -> Unit = { baseline, _ -> baselines += baseline },
        initialView: String = "comfortable",
        savePalette: (Palette) -> Unit = { palettes += it },
        networks: MutableStateFlow<Long> = this.networks,
        paths: MemoryPaths = MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))),
        engines: MemoryEngines = MemoryEngines(),
        lastRows: LiveUpdate? = null,
    ): SessionsViewModel {
        val api = AsbApi(paths, server.port, fingerprint, "t".repeat(43), engines) { revoked = true }
        return SessionsViewModel(api, "Test PC", initiallyRevoked, saveBaseline, mutex, loadBaseline, initialView, savePalette,
            networkChanges = networks, screenPoll = screenPoll, lastRows = lastRows).also {
                models.put("sessions", it)
                modelJobs += it.viewModelScope.coroutineContext.job
            }
    }

    private fun poll(model: SessionsViewModel): Job = CoroutineScope(dispatcher).launch { model.poll() }
        .also { polls += it }

    private fun response(dashboard: Dashboard, etag: String = "snapshot") = MockResponse()
        .setHeader("ETag", etag).setBody(AsbJson.encodeToString(dashboard))

    // The marks are saved just before the rows show, so a test that then moves the time also waits for the next poll delay.
    private suspend fun await(condition: () -> Boolean) = withTimeout(5000) {
        while (true) {
            scheduler.runCurrent()
            if (condition()) break
            delay(5)
        }
    }

    private fun advance(ms: Long) { scheduler.advanceTimeBy(ms); scheduler.runCurrent() }

    // The poll reads hello once after its first good dashboard; then it waits for a network change or its next read.
    private suspend fun takeHello(flow: MutableStateFlow<Long> = networks) {
        assertEquals("/phone/v1/hello", server.takeRequest().path)
        await { flow.subscriptionCount.value > 0 }
    }

    private suspend fun load(model: SessionsViewModel, dashboard: Dashboard) {
        server.enqueue(response(dashboard))
        model.refresh()
        await { !model.state.value.refreshing }
        assertEquals(dashboard, model.state.value.dashboard)
        server.takeRequest()
    }

    @Test fun includeArchivedWakesPollWithoutAdvancingTime() = runBlocking {
        val model = model()
        server.enqueue(response(Dashboard(1)))
        server.enqueue(helloReply)
        poll(model)
        await { baselines.isNotEmpty() }
        assertEquals("/phone/v1/dashboard", server.takeRequest().path)
        takeHello()
        server.enqueue(response(Dashboard(1), "archived"))
        model.setFilter(Filter(archived = true))
        await { server.requestCount == 3 }
        assertEquals("/phone/v1/dashboard?archived=1", server.takeRequest().path)
    }

    @Test fun pollingRetainsEtagAndDashboardOn304AndUsesOnlyApprovedIntervals() = runBlocking {
        val working = Dashboard(1, refreshIntervalMs = 2000,
            threads = listOf(Thread(id = "one", state = "working", completionAttention = true)))
        val idle = working.copy(generatedAtMs = 2, refreshIntervalMs = 123)
        server.enqueue(response(working, "one"))
        server.enqueue(helloReply)
        server.enqueue(MockResponse().setResponseCode(304))
        server.enqueue(response(idle, "two"))
        server.enqueue(MockResponse().setResponseCode(304))
        val model = model()
        val first = poll(model)
        await { baselines.size == 1 }
        assertNull(server.takeRequest().getHeader("If-None-Match"))
        takeHello()
        assertEquals(mapOf("one" to Mark(1)), baselines.single())
        val dashboard = model.state.value.dashboard
        val duplicate = poll(model)
        scheduler.runCurrent()
        assertTrue(duplicate.isCompleted)

        advance(1999)
        assertEquals(2, server.requestCount)
        advance(1)
        await { baselines.size == 2 && networks.subscriptionCount.value > 0 }
        assertEquals("one", server.takeRequest().getHeader("If-None-Match"))
        assertSame(dashboard, model.state.value.dashboard)
        advance(2000)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals("one", server.takeRequest().getHeader("If-None-Match"))
        advance(4999)
        assertEquals(4, server.requestCount)
        advance(1)
        await { baselines.size == 4 && networks.subscriptionCount.value > 0 }
        assertEquals("two", server.takeRequest().getHeader("If-None-Match"))
        first.cancel()
        scheduler.runCurrent()
        advance(60000)
        assertEquals(5, server.requestCount)
    }

    @Test fun offlineBackoffKeepsCachedDataCapsAt30SecondsAndResetsOnSuccess() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "cached")))
        server.enqueue(response(dashboard))
        server.enqueue(helloReply)
        repeat(4) { server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST)) }
        server.enqueue(response(dashboard.copy(generatedAtMs = 2)))
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST))
        server.enqueue(response(dashboard.copy(generatedAtMs = 3)))
        val model = model()
        poll(model)
        await { model.state.value.dashboard != null }
        server.takeRequest()
        takeHello()

        for ((index, waitMs) in listOf(5000L, 3000L, 5000L, 10000L).withIndex()) {
            model.clearError()
            // A new socket for each failure: a GET that fails on a pooled socket tries once more (ReconnectTest).
            pinnedConnections.evictAll()
            advance(waitMs - 1)
            assertEquals(index + 2, server.requestCount)
            advance(1)
            await { model.state.value.lastError != null }
            assertTrue(model.state.value.offline)
            assertEquals(dashboard, model.state.value.dashboard)
            server.takeRequest()
        }
        advance(29999)
        assertEquals(6, server.requestCount)
        advance(1)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertFalse(model.state.value.offline)
        // The top bar names the path of the last good dashboard.
        assertEquals("lan", model.state.value.path)
        server.takeRequest()
        pinnedConnections.evictAll()
        advance(5000)
        await { model.state.value.offline }
        server.takeRequest()
        advance(2999)
        assertEquals(8, server.requestCount)
        advance(1)
        await { model.state.value.dashboard?.generatedAtMs == 3L }
        assertFalse(model.state.value.offline)
    }

    @Test fun aNetworkChangeWakesTheOfflinePollRetriesAfter3SecondsAndLearnsNewAddresses() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "cached")))
        server.enqueue(response(dashboard))
        server.enqueue(helloReply)
        repeat(6) { server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST)) }
        server.enqueue(response(dashboard.copy(generatedAtMs = 2)))
        val lan = Endpoint("lan", "127.0.0.1")
        val zerotier = Endpoint("zerotier", "127.0.0.3")
        server.enqueue(MockResponse().setBody("""{"api":1,"asbVersion":"1.8.1","deviceId":"0123456789ab","serverName":"Test PC",""" +
            """"addresses":[{"kind":"zerotier","address":"127.0.0.3"},{"kind":"lan","address":"127.0.0.1"}],"port":4630}"""))
        val networks = MutableStateFlow(0L)
        val paths = MemoryPaths(listOf(lan))
        val model = model(networks = networks, paths = paths)
        poll(model)
        await { model.state.value.dashboard != null }
        server.takeRequest()
        takeHello(networks)
        // The normal backoff reaches the 30 s step.
        for ((index, waitMs) in listOf(5000L, 3000L, 5000L, 10000L).withIndex()) {
            model.clearError()
            // A new socket for each failure: a GET that fails on a pooled socket tries once more (ReconnectTest).
            pinnedConnections.evictAll()
            advance(waitMs)
            await { model.state.value.lastError != null }
            assertEquals(index + 3, server.requestCount)
            server.takeRequest()
        }
        // The user turns on ZeroTier: the poll reads now, not after 30 s.
        model.clearError()
        networks.value = 1L
        await { model.state.value.lastError != null }
        assertEquals(7, server.requestCount)
        server.takeRequest()
        model.clearError()
        advance(2999)
        assertEquals(7, server.requestCount)
        advance(1)
        await { model.state.value.lastError != null }
        server.takeRequest()
        advance(4999)
        assertEquals(8, server.requestCount)
        advance(1)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals("/phone/v1/dashboard", server.takeRequest().path)
        // The first good dashboard after the change also reads hello, which adds the new ZeroTier address.
        await { paths.endpoints.size == 2 }
        assertEquals("/phone/v1/hello", server.takeRequest().path)
        assertEquals(listOf(lan, zerotier), paths.endpoints)
    }

    @Test fun theMarksOfAReadAreSavedOffTheMainThreadBeforeTheRowsShow() = runBlocking {
        // The test dispatcher runs Main on this thread.
        val main = java.lang.Thread.currentThread()
        val threads = java.util.Collections.synchronizedList(mutableListOf<java.lang.Thread>())
        lateinit var model: SessionsViewModel
        var shownAtSave: Dashboard? = Dashboard(9)
        model = model(loadBaseline = { threads += java.lang.Thread.currentThread(); null }, saveBaseline = { baseline, _ ->
            threads += java.lang.Thread.currentThread()
            shownAtSave = model.state.value.dashboard
            baselines += baseline
        })
        load(model, Dashboard(1, threads = listOf(Thread(id = "one", completionAttention = true))))
        assertEquals(2, threads.size)
        assertFalse(main in threads)
        assertNull(shownAtSave)
        assertEquals(mapOf("one" to Mark(BIT_DONE)), baselines.single())
    }

    @Test fun aYoungListOfThisProcessShowsUntilTheFirstRead() = runBlocking {
        val rows = listOf(Thread(id = "one", state = "working"), Thread(id = "two"))
        val nowMs = System.currentTimeMillis()
        // An old list, or one from a clock that went back, does not show.
        for (atMs in listOf(nowMs - 121_000, nowMs + 60_000)) {
            assertNull(model(lastRows = LiveUpdate(rows, atMs, "")).state.value.dashboard)
        }
        val model = model(lastRows = LiveUpdate(rows, nowMs - 30_000, ""))
        val seed = model.state.value
        assertEquals(rows, seed.dashboard?.threads)
        // A notification tap after that read still waits for a newer one, and the text switch is read again.
        assertEquals(nowMs - 30_000, seed.lastUpdateMs)
        assertFalse(seed.sendTextRead)
        // The list screen reports the empty messages of the seed; they are not what the phone saw.
        model.seenMessages = emptySet()
        assertNull(model.seenMessages)
        val before = Message("one", "two", nowMs - 5_000)
        load(model, Dashboard(1, threads = rows, messages = listOf(before)))
        fun played(messages: List<Message>) = newMessages(messages, model.seenMessages, setOf("one", "two"), nowMs, 4).first
        assertEquals(emptyList<Message>(), played(listOf(before)))
        val next = Message("two", "one", nowMs)
        assertEquals(listOf(next), played(listOf(before, next)))
        model.seenMessages = setOf(before, next)
        assertEquals(emptyList<Message>(), played(listOf(before, next)))
    }

    @Test fun forcedRefreshAndPollingShareTheWholeFetchAndBaselineLock() = runBlocking {
        val release = CountDownLatch(1)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                if (request.path!!.contains("force=1")) {
                    assertTrue(release.await(5, TimeUnit.SECONDS))
                    return response(Dashboard(1), "old")
                }
                return response(Dashboard(2), "new")
            }
        }
        val mutex = Mutex(locked = true)
        val model = model(mutex)
        model.refresh()
        model.refresh()
        poll(model)
        scheduler.runCurrent()
        assertTrue(model.state.value.refreshing)
        assertEquals(0, server.requestCount)
        mutex.unlock()
        await { server.requestCount == 1 }
        val forced = server.takeRequest()
        assertEquals("/phone/v1/dashboard?force=1", forced.path)
        assertNull(forced.getHeader("If-None-Match"))
        assertTrue(baselines.isEmpty())
        assertEquals(1, server.requestCount)
        release.countDown()
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertFalse(model.state.value.refreshing)
        assertEquals("old", server.takeRequest().getHeader("If-None-Match"))
        assertEquals(2, baselines.size)
    }

    @Test fun foregroundLimitSnapshotsAnd304SaveResultBitsInsideTheTransaction() = runBlocking {
        val nowMs = System.currentTimeMillis()
        // A usage limit no longer hides attention, so the limited rows keep their result marks.
        val limited = Dashboard(1, threads = listOf(
            Thread(id = "done", state = "idle", completionAttention = true, limitResetsAtMs = nowMs + 3600000),
            Thread(id = "failed", state = "idle", failedAttention = true, limitResetsAtMs = nowMs + 3600000),
        ))
        var stored: Map<String, Mark>? = mapOf("done" to Mark(BIT_DONE), "failed" to Mark(BIT_FAILED), "gone" to Mark(BIT_DONE))
        val mutex = Mutex(locked = true)
        var reads = 0
        val model = model(mutex, loadBaseline = {
            assertTrue(mutex.isLocked)
            reads++
            stored
        }, saveBaseline = { baseline, _ ->
            assertTrue(mutex.isLocked)
            stored = baseline
            baselines += baseline
        })
        server.enqueue(response(limited))
        model.refresh()
        scheduler.runCurrent()
        assertEquals(0, reads)
        mutex.unlock()
        await { !model.state.value.refreshing }
        assertEquals(BIT_DONE, stored!!.getValue("done").bits and (BIT_DONE or BIT_FAILED))
        assertEquals(BIT_FAILED, stored!!.getValue("failed").bits and (BIT_DONE or BIT_FAILED))
        // A row missing from the update keeps its bits, so it cannot notify again when it comes back.
        assertEquals(BIT_DONE, stored!!.getValue("gone").bits)
        val afterLimit = stored

        server.enqueue(MockResponse().setResponseCode(304))
        // The poll reads hello after its first good dashboard; answer it before the cancel, or it takes the next reply.
        server.enqueue(helloReply)
        val polling = poll(model)
        await { baselines.size == 2 }
        repeat(2) { server.takeRequest() }
        takeHello()
        polling.cancel()
        scheduler.runCurrent()
        assertEquals(afterLimit, stored)
        val reset = limited.copy(generatedAtMs = 2, threads = listOf(
            Thread(id = "done", state = "idle", completionAttention = true),
            Thread(id = "failed", state = "idle", failedAttention = true),
        ))
        assertTrue(diff(stored, reset.threads).isEmpty())
        server.enqueue(response(reset))
        model.refresh()
        await { !model.state.value.refreshing }
        assertEquals(mapOf("done" to Mark(BIT_DONE), "failed" to Mark(BIT_FAILED), "gone" to Mark(BIT_DONE)), stored)
        assertEquals(3, reads)
    }

    @Test fun serverDashboardFailureKeepsCachedRowsOfflineUntil304AndRetriesAfter5Seconds() = runBlocking {
        val dashboard = Dashboard(1, refreshIntervalMs = 2000, threads = listOf(Thread(id = "cached")))
        server.enqueue(response(dashboard, "cached"))
        server.enqueue(helloReply)
        server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Refresh failed\"}"))
        server.enqueue(MockResponse().setResponseCode(304))
        val model = model()
        poll(model)
        await { model.state.value.dashboard != null }
        server.takeRequest()
        takeHello()
        advance(2000)
        await { model.state.value.lastError == "Refresh failed" }
        assertTrue(model.state.value.offline)
        assertEquals(dashboard, model.state.value.dashboard)
        assertEquals("cached", server.takeRequest().getHeader("If-None-Match"))
        advance(4999)
        assertEquals(3, server.requestCount)
        assertTrue(model.state.value.offline)
        advance(1)
        await { baselines.size == 2 && !model.state.value.offline }
        assertFalse(model.state.value.offline)
        assertNull(model.state.value.lastError)
        assertEquals(dashboard, model.state.value.dashboard)
        assertEquals("cached", server.takeRequest().getHeader("If-None-Match"))
    }

    @Test fun thePollTellsTheLiveServiceThatItRunsAlsoWhileOffline() = runBlocking {
        val model = model()
        // A read with no poll leaves the live service on its own.
        load(model, Dashboard(1))
        assertEquals(ScreenPoll.OFF, screenPoll.value)
        server.enqueue(response(Dashboard(2)))
        server.enqueue(helloReply)
        val polling = poll(model)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals(ScreenPoll.LIVE, screenPoll.value)
        server.takeRequest()
        takeHello()
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        advance(5000)
        await { model.state.value.offline }
        assertEquals(ScreenPoll.OFFLINE, screenPoll.value)
        server.enqueue(MockResponse().setResponseCode(304))
        advance(5000)
        await { !model.state.value.offline }
        assertEquals(ScreenPoll.LIVE, screenPoll.value)
        polling.cancel()
        await { polling.isCompleted }
        assertEquals(ScreenPoll.OFF, screenPoll.value)
    }

    @Test fun changedCertificateKeepsCachedRowsOfflineUntilPinned304Recovery() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "cached")))
        server.protocols = listOf(Protocol.HTTP_1_1)
        server.enqueue(response(dashboard).setHeader("Connection", "close"))
        server.enqueue(helloReply.setHeader("Connection", "close"))
        val model = model()
        poll(model)
        await { model.state.value.dashboard != null }
        server.takeRequest()
        takeHello()
        val other = HeldCertificate.Builder().commonName("Different PC").ecdsa256().build()
        server.useHttps(HandshakeCertificates.Builder().heldCertificate(other).build().sslSocketFactory(), false)
        server.enqueue(MockResponse().setResponseCode(304))
        advance(5000)
        await { model.state.value.lastError == AsbError.PinMismatch.message }
        assertTrue(model.state.value.offline)
        assertEquals(dashboard, model.state.value.dashboard)
        assertEquals(1, baselines.size)

        server.useHttps(certificates.sslSocketFactory(), false)
        advance(4999)
        assertTrue(model.state.value.offline)
        assertEquals(1, baselines.size)
        advance(1)
        await { baselines.size == 2 && !model.state.value.offline }
        assertFalse(model.state.value.offline)
        assertNull(model.state.value.lastError)
        assertEquals(dashboard, model.state.value.dashboard)
    }

    @Test fun cancelingTheScreenPollCannotCommitAnArrivingResponseAndAllowsRestart() = runBlocking {
        server.enqueue(response(Dashboard(1)).throttleBody(1, 1, TimeUnit.SECONDS))
        val model = model()
        val polling = poll(model)
        await { server.requestCount == 1 }
        server.takeRequest()
        polling.cancel()
        await { polling.isCompleted }
        assertNull(model.state.value.dashboard)
        assertTrue(baselines.isEmpty())

        server.enqueue(response(Dashboard(2)))
        poll(model)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals(1, baselines.size)
    }

    @Test fun pinMovesUseVisibleNeighborsAndBoundariesSendNothing() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(
            Thread(id = "first", title = "visible first", state = "idle", pinned = true, pinIndex = 0),
            Thread(id = "hidden", title = "hidden", state = "idle", pinned = true, pinIndex = 1),
            Thread(id = "last", title = "visible last", state = "idle", pinned = true, pinIndex = 2),
        ))
        val model = model()
        load(model, dashboard)
        model.setFilter(Filter(query = "visible"))
        model.action("first", "pin-up")
        await { model.state.value.busyIds.isEmpty() }
        assertEquals("Already first", model.state.value.banner)
        model.action("last", "pin-down")
        await { model.state.value.busyIds.isEmpty() }
        assertEquals("Already last", model.state.value.banner)
        assertEquals(1, server.requestCount)

        server.enqueue(MockResponse().setBody("{}"))
        server.enqueue(response(dashboard.copy(generatedAtMs = 2)))
        model.action("last", "pin-up")
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        val move = server.takeRequest()
        assertEquals("/phone/v1/threads/last/move-pin", move.path)
        assertEquals("{\"targetId\":\"first\",\"placement\":\"before\"}", move.body.readUtf8())
        val refresh = server.takeRequest()
        assertEquals("/phone/v1/dashboard", refresh.path)
        assertNull(refresh.getHeader("If-None-Match"))
    }

    @Test fun duplicateBusyRowActionsAreIgnoredAndOtherRowsKeepTheirOwnBusyState() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(
            Thread(id = "one", canOpen = true), Thread(id = "two", canOpen = true),
        ))
        val model = model()
        load(model, dashboard)
        val release = CountDownLatch(1)
        var generation = 1L
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/phone/v1/threads/one/open" -> {
                    assertTrue(release.await(5, TimeUnit.SECONDS))
                    MockResponse().setBody("{\"opened\":true}")
                }
                "/phone/v1/dashboard" -> response(dashboard.copy(generatedAtMs = ++generation))
                else -> MockResponse().setBody("{}")
            }
        }
        model.action("one", "open")
        model.action("one", "open")
        model.action("two", "mark-read")
        assertEquals(setOf("one", "two"), model.state.value.busyIds)
        // The other row does not wait for the slow action of the first one.
        await { model.state.value.busyIds == setOf("one") }
        assertEquals(4, server.requestCount)
        release.countDown()
        await { model.state.value.busyIds.isEmpty() }
        assertEquals(3L, model.state.value.dashboard?.generatedAtMs)
        assertEquals("Opened on Test PC", model.state.value.banner)
        assertEquals(mapOf("/phone/v1/threads/one/open" to 1, "/phone/v1/threads/two/mark-read" to 1, "/phone/v1/dashboard" to 2),
            List(4) { server.takeRequest().path }.groupingBy { it }.eachCount())
        assertEquals(5, server.requestCount)
    }

    @Test fun actionsAndAnswersGoOutAtOnceWhileAListReadRuns() = runBlocking {
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Pick one?", "", listOf(QuestionOption("A")))))
        val dashboard = Dashboard(1, threads = listOf(
            Thread(id = "first", title = "visible first", state = "idle", pinned = true, pinIndex = 0),
            Thread(id = "last", title = "visible last", state = "idle", pinned = true, pinIndex = 1),
            Thread(id = "asks", question = question),
        ))
        val mutex = Mutex()
        val model = model(mutex)
        load(model, dashboard)
        // A running list read holds the lock.
        assertTrue(mutex.tryLock())
        server.enqueue(MockResponse().setBody("{}"))
        model.action("last", "pin-up")
        // The order of the tap counts, not the filter that comes before the request.
        model.setFilter(Filter(query = "last"))
        await { server.requestCount == 2 }
        val move = server.takeRequest()
        assertEquals("/phone/v1/threads/last/move-pin", move.path)
        assertEquals("{\"targetId\":\"first\",\"placement\":\"before\"}", move.body.readUtf8())
        var reply: AnswerReply? = null
        server.enqueue(MockResponse().setBody("""{"answered":true}"""))
        model.answer("asks", question.requestId, listOf(PhoneAnswer(listOf("A")))) { reply = it }
        await { reply != null }
        assertEquals(AnswerReply.Sent, reply)
        assertEquals("/phone/v1/threads/asks/answer", server.takeRequest().path)
        // Each row stays busy until the list read after its request.
        assertEquals(setOf("last", "asks"), model.state.value.busyIds)
        repeat(2) { server.enqueue(response(dashboard.copy(generatedAtMs = 2))) }
        mutex.unlock()
        await { model.state.value.busyIds.isEmpty() }
        assertEquals(2L, model.state.value.dashboard?.generatedAtMs)
        repeat(2) { assertEquals("/phone/v1/dashboard", server.takeRequest().path) }
    }

    @Test fun anActionAfterANetworkChangeLetsTheRunningReadFindTheAddress() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one")))
        val mutex = Mutex()
        val paths = MemoryPaths(listOf(Endpoint("lan", "127.0.0.2"), Endpoint("zerotier", "127.0.0.1")))
        val model = model(mutex, paths = paths)
        load(model, dashboard)
        paths.current = null
        assertTrue(mutex.tryLock())
        model.action("one", "mark-unread")
        scheduler.runCurrent()
        assertEquals(1, server.requestCount)
        // The running read finds the address; the action goes there and not to the dead home address.
        paths.current = Endpoint("zerotier", "127.0.0.1")
        server.enqueue(MockResponse().setBody("{}"))
        server.enqueue(response(dashboard))
        mutex.unlock()
        await { model.state.value.busyIds.isEmpty() }
        assertEquals("/phone/v1/threads/one/mark-unread", server.takeRequest().path)
        assertEquals(emptyMap<String, String>(), model.state.value.actionErrors)
    }

    @Test fun aRowStaysBusyUntilTheBoardRefreshAfterItsAction() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", canOpen = true)))
        val model = model()
        load(model, dashboard)
        val release = CountDownLatch(1)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/phone/v1/dashboard" -> {
                    assertTrue(release.await(5, TimeUnit.SECONDS))
                    response(dashboard.copy(generatedAtMs = 2))
                }
                else -> MockResponse().setBody("{\"opened\":true}")
            }
        }
        model.action("one", "open")
        assertEquals(setOf("one"), model.state.value.openingIds)
        await { server.requestCount == 3 }
        await { model.state.value.openingIds.isEmpty() }
        assertEquals(setOf("one"), model.state.value.busyIds)
        release.countDown()
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        await { model.state.value.busyIds.isEmpty() }
    }

    @Test fun openNeedsExplicitConfirmationAndActionErrorsLeaveRowsUsable() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", canOpen = true), Thread(id = "no-link")))
        val model = model()
        load(model, dashboard)
        for (body in listOf("{\"opened\":false}", "{}", "{\"opened\":{}}", "{\"opened\":\"true\"}", "{\"opened\":1}")) {
            server.enqueue(MockResponse().setBody(body))
            model.action("one", "open")
            await { model.state.value.busyIds.isEmpty() }
            assertEquals("ASB did not open this session. Try again.", model.state.value.lastError)
            assertFalse(model.state.value.offline)
            assertNull(model.state.value.banner)
            server.takeRequest()
            model.clearError()
        }
        server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Cannot change row\"}"))
        model.action("one", "mark-read")
        await { model.state.value.busyIds.isEmpty() }
        assertEquals("Cannot change row", model.state.value.lastError)
        assertFalse(model.state.value.offline)
        assertEquals(dashboard, model.state.value.dashboard)
        model.clearError()
        assertNull(model.state.value.lastError)
        model.action("no-link", "open")
        assertEquals("This session has no direct link.", model.state.value.banner)
        model.dismissBanner()
        assertNull(model.state.value.banner)
        assertEquals(7, server.requestCount)
    }

    @Test fun actionErrorsSurviveSuccessfulPollsUntilTheRowActsChangesOrLeaves() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", state = "idle"), Thread(id = "two")))
        val model = model()
        load(model, dashboard)
        suspend fun fail() {
            server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Cannot change row\"}"))
            model.action("one", "drawer-in")
            await { model.state.value.busyIds.isEmpty() }
            assertEquals("Cannot change row", model.state.value.lastError)
            assertEquals(mapOf("one" to "Cannot change row"), model.state.value.actionErrors)
        }
        suspend fun refresh(reply: MockResponse) {
            server.enqueue(reply)
            model.refresh()
            await { !model.state.value.refreshing }
        }
        fail()
        for (reply in listOf(response(dashboard.copy(generatedAtMs = 2)), MockResponse().setResponseCode(304))) {
            refresh(reply)
            assertFalse(model.state.value.offline)
            assertEquals("Cannot change row", model.state.value.lastError)
            assertEquals(mapOf("one" to "Cannot change row"), model.state.value.actionErrors)
        }
        // An action that cannot reach ASB sets offline, so the next good poll clears its snackbar but not its row error.
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST))
        model.action("one", "drawer-in")
        await { model.state.value.busyIds.isEmpty() }
        assertTrue(model.state.value.offline)
        val message = model.state.value.lastError!!
        refresh(response(dashboard.copy(generatedAtMs = 2)))
        assertFalse(model.state.value.offline)
        assertNull(model.state.value.lastError)
        assertEquals(mapOf("one" to message), model.state.value.actionErrors)
        fail()
        server.enqueue(MockResponse().setBody("{}"))
        server.enqueue(response(dashboard.copy(generatedAtMs = 3)))
        model.action("one", "drawer-in")
        await { model.state.value.busyIds.isEmpty() }
        assertEquals(emptyMap<String, String>(), model.state.value.actionErrors)
        assertNull(model.state.value.lastError)

        fail()
        refresh(response(dashboard.copy(generatedAtMs = 4, threads = listOf(Thread(id = "one", state = "working")))))
        assertEquals(emptyMap<String, String>(), model.state.value.actionErrors)
        assertNull(model.state.value.lastError)
        fail()
        refresh(response(dashboard.copy(generatedAtMs = 5, threads = listOf(Thread(id = "two")))))
        assertEquals(emptyMap<String, String>(), model.state.value.actionErrors)
    }

    @Test fun rowValidationAndServerErrorsCannotClearAnExistingDashboardFailure() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", canOpen = true)))
        val model = model()
        load(model, dashboard)
        server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Refresh failed\"}"))
        model.refresh()
        await { !model.state.value.refreshing }
        assertTrue(model.state.value.offline)

        server.enqueue(MockResponse().setBody("{\"opened\":false}"))
        model.action("one", "open")
        await { model.state.value.busyIds.isEmpty() }
        assertTrue(model.state.value.offline)
        server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Cannot change row\"}"))
        model.action("one", "mark-read")
        await { model.state.value.busyIds.isEmpty() }
        assertTrue(model.state.value.offline)
        assertEquals("Cannot change row", model.state.value.lastError)
        assertEquals(dashboard, model.state.value.dashboard)
    }

    @Test fun unauthorizedStopsPollingAndRejectsFurtherReadsAndActions() = runBlocking {
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", canOpen = true)))
        val model = model()
        server.enqueue(response(dashboard))
        server.enqueue(helloReply)
        server.enqueue(MockResponse().setResponseCode(401).setBody("{}"))
        val polling = poll(model)
        await { model.state.value.dashboard != null }
        server.takeRequest()
        takeHello()
        advance(5000)
        await { model.state.value.revoked && polling.isCompleted }
        assertTrue(revoked)
        assertEquals(dashboard, model.state.value.dashboard)
        model.refresh()
        model.action("one", "open")
        advance(60000)
        assertEquals(3, server.requestCount)
    }

    @Test fun rotationKeepsFiltersSearchViewAndAnchorInTheRetainedModel() {
        val api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, fingerprint, "t".repeat(43)) {}
        val factory = viewModelFactory { initializer { SessionsViewModel(api, "Test PC", initialView = "compact") } }
        val owner = ViewModelStore()
        val original = ViewModelProvider.create(owner, factory)[SessionsViewModel::class]
        assertEquals("compact", original.state.value.view)
        val filter = Filter(query = "cl: plan", app = "codex", states = setOf("working"), archived = true, drawerOnly = true)
        original.setFilter(filter)
        original.setView("comfortable")
        assertEquals("off", original.state.value.pet)
        original.setPet("cat")
        original.anchorId = "two"

        val recreated = ViewModelProvider.create(owner, factory)[SessionsViewModel::class]
        assertSame(original, recreated)
        assertEquals(filter, recreated.state.value.filter)
        assertEquals("comfortable", recreated.state.value.view)
        assertEquals("cat", recreated.state.value.pet)
        assertEquals("two", recreated.anchorId)
        owner.clear()
    }

    @Test fun dashboardPaletteIsSavedAndAbsentPaletteKeepsTheSavedOne() = runBlocking {
        val model = model()
        load(model, Dashboard(1))
        assertTrue(palettes.isEmpty())
        val colors = """{"mode":"custom","colors":{"background":"#101418","text":"#e8e4dc","accent":"#f0b45a",""" +
            """"muted":"#a8a29a","divider":"#3a3f46","success":"#f0b45a","warning":"#f0b45a"}}"""
        load(model, Dashboard(2, palette = Json.parseToJsonElement(colors)))
        assertEquals(Palette.parse(Json.parseToJsonElement(colors)), palettes.single())
        assertEquals("custom", palettes.single().mode)
    }

    @Test fun readShowsTheCheckAtTheTapAndARefusalPutsTheOldMarkBack() = runBlocking {
        val model = model()
        load(model, Dashboard(1, threads = listOf(Thread(id = "one", state = "idle", unread = true, pinned = true))))
        server.enqueue(MockResponse().setResponseCode(500).setBody("{\"error\":\"Cannot change row\"}"))
        model.action("one", "mark-read")
        // No request ran yet.
        assertEquals(1, server.requestCount)
        assertEquals(setOf("one"), model.state.value.readConfirmedIds)
        await { model.state.value.busyIds.isEmpty() }
        assertTrue(model.state.value.readConfirmedIds.isEmpty())
        assertEquals("Cannot change row", model.state.value.lastError)
        // Another action shows no check.
        server.enqueue(MockResponse().setBody("{}"))
        server.enqueue(response(Dashboard(2)))
        model.action("one", "unpin")
        assertTrue(model.state.value.readConfirmedIds.isEmpty())
        await { model.state.value.busyIds.isEmpty() }
    }

    @Test fun successfulReadShowsTheConfirmationFor1600Ms() = runBlocking {
        val model = model()
        load(model, Dashboard(1, threads = listOf(Thread(id = "one", state = "idle", unread = true))))
        server.enqueue(MockResponse().setBody("{}"))
        server.enqueue(response(Dashboard(2, threads = listOf(Thread(id = "one", state = "idle")))))
        model.action("one", "mark-read")
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals(setOf("one"), model.state.value.readConfirmedIds)
        assertTrue(model.state.value.openingIds.isEmpty())
        advance(1599)
        assertEquals(setOf("one"), model.state.value.readConfirmedIds)
        advance(1)
        assertTrue(model.state.value.readConfirmedIds.isEmpty())
    }

    @Test fun theTextSwitchIsReadAtTheFirstListAndAgainAtTheNextListAfterAFailure() = runBlocking {
        val model = model()
        val watch = CoroutineScope(dispatcher).launch { model.watchSendText() }.also { polls += it }
        scheduler.runCurrent()
        assertEquals(0, server.requestCount)
        server.enqueue(response(Dashboard(1)))
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        model.refresh()
        await { model.state.value.sendTextRead }
        assertNull(model.state.value.sendText)
        repeat(2) { server.takeRequest() }
        scheduler.runCurrent()
        assertEquals(2, server.requestCount)
        // The next list read is a 304: the failed read still runs again.
        val failedAt = model.state.value.lastUpdateMs
        await { System.currentTimeMillis() > failedAt }
        server.enqueue(MockResponse().setResponseCode(304))
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","sendText":true}"""))
        model.refresh()
        await { model.state.value.sendText == true }
        server.takeRequest()
        assertEquals("/phone/v1/hello", server.takeRequest().path)
        // A changed list right after a good read waits.
        server.enqueue(response(Dashboard(2)))
        model.refresh()
        await { model.state.value.dashboard?.generatedAtMs == 2L && !model.state.value.refreshing }
        assertEquals(5, server.requestCount)
        assertTrue(watch.isActive)
    }

    @Test fun aChangedListReadsTheTextSwitchAtMostOnceEach30Seconds() {
        val list = Dashboard(1)
        val read = UiState(dashboard = list, lastUpdateMs = 100_000, sendTextRead = true)
        assertFalse(sendTextDue(UiState(), null))
        assertTrue(sendTextDue(read.copy(sendTextRead = false), null))
        assertTrue(sendTextDue(read, null))
        val changed = read.copy(dashboard = Dashboard(2))
        assertFalse(sendTextDue(changed.copy(lastUpdateMs = 129_999), read))
        assertTrue(sendTextDue(changed.copy(lastUpdateMs = 130_000), read))
        // A clock that goes back does not stop the reads.
        assertTrue(sendTextDue(changed.copy(lastUpdateMs = 50_000), read))
        assertFalse(sendTextDue(read.copy(lastUpdateMs = 500_000), read))
        // A new engine does not wait; an offline or removed phone does not ask.
        assertTrue(sendTextDue(changed.copy(engine = "bbbb", sendTextRead = false, lastUpdateMs = 100_001), read))
        assertFalse(sendTextDue(changed.copy(offline = true, lastUpdateMs = 500_000), read))
        assertFalse(sendTextDue(changed.copy(revoked = true, lastUpdateMs = 500_000), read))
    }

    @Test fun thePollReadsHelloOnceAtItsStart() = runBlocking {
        server.enqueue(response(Dashboard(1)))
        server.enqueue(helloReply)
        server.enqueue(response(Dashboard(2)))
        val model = model()
        poll(model)
        await { model.state.value.dashboard != null }
        assertEquals("/phone/v1/dashboard", server.takeRequest().path)
        takeHello()
        advance(5000)
        await { model.state.value.dashboard?.generatedAtMs == 2L }
        assertEquals("/phone/v1/dashboard", server.takeRequest().path)
        assertEquals(3, server.requestCount)
    }

    @Test fun actionsGoToTheEngineOfTheDashboardOnScreen() = runBlocking {
        val certificate = HeldCertificate.Builder().commonName("ASB workLP").ecdsa256().build()
        val other = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
        try {
            val pin = sha256Hex(certificate.certificate.encoded)
            val engines = MemoryEngines(listOf(Engine(pin.take(16), "workLP", other.port, pin, listOf(Endpoint("lan", "127.0.0.1")))))
            // The paired PC is down, so the other engine gives the dashboard.
            val model = model(paths = MemoryPaths(listOf(Endpoint("lan", "127.0.0.2"))), engines = engines)
            val dashboard = Dashboard(1, threads = listOf(Thread(id = "m:x:one", canOpen = true)))
            other.enqueue(response(dashboard))
            model.refresh()
            await { !model.state.value.refreshing }
            assertEquals(pin.take(16), model.state.value.engine)
            other.takeRequest()
            other.enqueue(MockResponse().setBody("""{"opened":true}"""))
            val refreshed = dashboard.copy(generatedAtMs = 2)
            other.enqueue(response(refreshed))
            model.action("m:x:one", "open")
            await { model.state.value.busyIds.isEmpty() }
            assertEquals("POST", other.takeRequest().method)
            assertEquals("Opened on workLP", model.state.value.banner)
            assertEquals(refreshed, model.state.value.dashboard)
            assertEquals(0, server.requestCount)
        } finally { other.shutdown() }
    }

    @Test fun viewOnlyCardsSayWhereTheSessionRuns() = runBlocking {
        val model = model()
        load(model, Dashboard(1, threads = listOf(Thread(id = "remote", remote = true, machineName = "homeLP"),
            Thread(id = "nameless", remote = true), Thread(id = "cli", surface = "cli"), Thread(id = "app"))))
        for ((id, banner) in listOf("remote" to "On homeLP. Open it on homeLP.", "nameless" to "On another machine. Open it on another machine.",
            "cli" to "Runs in a terminal. ASB does not open CLI sessions.", "app" to "This session has no direct link.")) {
            model.action(id, "open")
            assertEquals(banner, model.state.value.banner)
            model.dismissBanner()
        }
        assertEquals(1, server.requestCount)
    }

    @Test fun muteAndUnmuteSendTheirBodies() = runBlocking {
        val model = model()
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one")))
        load(model, dashboard)
        for ((action, body) in listOf("mute" to """{"durationMs":1800000}""", "mute" to "{}", "unmute" to "{}")) {
            server.enqueue(MockResponse().setBody("{}"))
            server.enqueue(response(dashboard))
            model.action("one", action, body)
            await { "one" !in model.state.value.busyIds }
            val request = server.takeRequest()
            assertEquals("/phone/v1/threads/one/$action", request.path)
            assertEquals(body, request.body.readUtf8())
            server.takeRequest()
        }
    }

    @Test fun anAnswerLeavesNoQuestionOrAnswerTextInTheSavedStore() = runBlocking {
        val questionText = "Which retry order should the checkout keep?"
        val answerText = "Keep the order of the first tap"
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem(questionText, "Retry", listOf(QuestionOption("Oldest first")))))
        val preferences = MemoryPreferences(mutableMapOf("token" to "t".repeat(43), "deviceId" to "0123456789ab"))
        val store = Store(preferences)
        val model = model(saveBaseline = { baseline, engine -> store.saveBaselineIfPaired("t".repeat(43), AsbJson.encodeToString(baseline), engine) })
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", questionAttention = true, questionText = questionText, question = question)))
        load(model, dashboard)
        assertEquals(question, model.state.value.dashboard?.threads?.single()?.question)
        server.enqueue(MockResponse().setBody("""{"answered":true}"""))
        server.enqueue(response(dashboard.copy(threads = listOf(Thread(id = "one")))))
        var reply: AnswerReply? = null
        model.answer("one", question.requestId, listOf(PhoneAnswer(emptyList(), answerText))) { reply = it }
        await { "one" !in model.state.value.busyIds }
        assertEquals(AnswerReply.Sent, reply)
        val request = server.takeRequest()
        assertEquals("/phone/v1/threads/one/answer", request.path)
        assertTrue(request.body.readUtf8().contains(answerText))
        server.takeRequest()
        assertTrue(preferences.values.containsKey("baseline"))
        for (value in preferences.values.values) {
            assertFalse(value.toString().contains(questionText))
            assertFalse(value.toString().contains(answerText))
            assertFalse(value.toString().contains("Oldest first"))
        }
    }

    @Test fun anAnswerThatEndsTheCardLeavesABanner() = runBlocking {
        val question = PhoneQuestion("b".repeat(32), listOf(QuestionItem("Pick one?", "", listOf(QuestionOption("A")))))
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", question = question)))
        val cases = listOf(
            MockResponse().setBody("""{"answered":true}""") to "Answer sent",
            MockResponse().setResponseCode(409).setBody("""{"error":"This question is closed."}""") to "Answered on the PC",
            MockResponse().setResponseCode(404).setBody("""{"error":"Route is not available."}""") to null,
            MockResponse().setResponseCode(400).setBody("""{"error":"Invalid answer."}""") to null,
            MockResponse().setResponseCode(500).setBody("""{"error":"Made-up failure."}""") to null,
        )
        for ((reply, banner) in cases) {
            val model = model()
            load(model, dashboard)
            model.dismissBanner()
            server.enqueue(reply)
            // A mapped reply reads the dashboard again; a 500 is an error and reads nothing.
            val refetch = reply.status.split(" ")[1] != "500"
            if (refetch) server.enqueue(response(dashboard))
            model.answer("one", question.requestId, listOf(PhoneAnswer(listOf("A")))) { }
            await { "one" !in model.state.value.busyIds }
            assertEquals(banner, model.state.value.banner?.takeIf { it == "Answer sent" || it == "Answered on the PC" })
            server.takeRequest()
            if (refetch) server.takeRequest()
        }
    }

    @Test fun aRowWithTwoCardsSendsBothAnswersEachOnceByItsRequestId() = runBlocking {
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Pick one?", "", listOf(QuestionOption("A")))))
        val approval = PhoneApproval("c".repeat(32), "tool", "Run a command?", listOf(ApprovalItem("Command", "echo made-up", mono = true)))
        val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", question = question, approval = approval)))
        val model = model()
        load(model, dashboard)
        val release = CountDownLatch(1)
        val answers = java.util.Collections.synchronizedList(mutableListOf<String>())
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/phone/v1/threads/one/answer" -> {
                    val body = request.body.readUtf8()
                    answers += body
                    // The question answer is still in flight when the approval answer comes.
                    if (body.contains(question.requestId)) assertTrue(release.await(5, TimeUnit.SECONDS))
                    if (body.contains(approval.requestId) && answers.count { it.contains(approval.requestId) } > 1) {
                        MockResponse().setResponseCode(409).setBody("""{"error":"$REPLACED_REQUEST"}""")
                    } else MockResponse().setBody("""{"answered":true}""")
                }
                else -> response(dashboard)
            }
        }
        val replies = java.util.Collections.synchronizedList(mutableListOf<Pair<String, AnswerReply?>>())
        model.answer("one", question.requestId, listOf(PhoneAnswer(listOf("A")))) { replies += "question" to it }
        await { answers.size == 1 }
        // The same request again while it is in flight: refused here, never sent twice.
        model.answer("one", question.requestId, listOf(PhoneAnswer(listOf("A")))) { replies += "again" to it }
        // The other card of the row is not refused or swallowed: it waits for the first answer and then goes out.
        model.decide("one", approval.requestId, Decision.Allow, null, false) { replies += "approval" to it }
        assertEquals(listOf<Pair<String, AnswerReply?>>("again" to null), replies.toList())
        assertEquals(setOf("one"), model.state.value.busyIds)
        release.countDown()
        await { replies.size == 3 && model.state.value.busyIds.isEmpty() }
        assertEquals(listOf("again" to null, "question" to AnswerReply.Sent, "approval" to AnswerReply.Sent), replies.toList())
        assertEquals(2, answers.size)
        assertTrue(answers[0].contains(question.requestId) && answers[1].contains(approval.requestId))
        assertEquals("Allowed", model.state.value.banner)
        // A replaced request gets its own words, not Answered on the PC.
        model.decide("one", approval.requestId, Decision.Allow, null, false) { replies += "replaced" to it }
        await { replies.size == 4 && model.state.value.busyIds.isEmpty() }
        assertEquals("replaced" to AnswerReply.Replaced, replies.last())
        assertEquals(REPLACED_REQUEST, model.state.value.banner)
    }

    @Test fun aDecisionLeavesItsBannerAndNoApprovalTextInTheSavedStore() = runBlocking {
        val command = "rm -rf build/made-up-output"
        val noteText = "Use the clean task instead"
        val banners = setOf("Allowed", "Denied", "Plan approved", "Kept planning", "Answered on the PC")
        val cases = listOf(
            Triple("tool", Decision.Allow, MockResponse().setBody("""{"answered":true}""")) to "Allowed",
            Triple("tool", Decision.Deny, MockResponse().setBody("""{"answered":true}""")) to "Denied",
            Triple("plan", Decision.Allow, MockResponse().setBody("""{"answered":true}""")) to "Plan approved",
            Triple("plan", Decision.Deny, MockResponse().setBody("""{"answered":true}""")) to "Kept planning",
            Triple("tool", Decision.Allow,
                MockResponse().setResponseCode(409).setBody("""{"error":"This request is closed."}""")) to "Answered on the PC",
            Triple("tool", Decision.Allow,
                MockResponse().setResponseCode(404).setBody("""{"error":"Route is not available."}""")) to null,
            Triple("tool", Decision.Deny,
                MockResponse().setResponseCode(400).setBody("""{"error":"Invalid decision."}""")) to null,
        )
        for ((case, banner) in cases) {
            val (kind, decision, reply) = case
            val approval = PhoneApproval("c".repeat(32), kind, "Run a command?",
                listOf(ApprovalItem("Command", command, mono = true)), note = true)
            val preferences = MemoryPreferences(mutableMapOf("token" to "t".repeat(43), "deviceId" to "0123456789ab"))
            val store = Store(preferences)
            val model = model(saveBaseline = { baseline, engine -> store.saveBaselineIfPaired("t".repeat(43), AsbJson.encodeToString(baseline), engine) })
            val dashboard = Dashboard(1, threads = listOf(Thread(id = "one", questionAttention = true, approval = approval)))
            load(model, dashboard)
            assertEquals(approval, model.state.value.dashboard?.threads?.single()?.approval)
            model.dismissBanner()
            server.enqueue(reply)
            server.enqueue(response(dashboard.copy(threads = listOf(Thread(id = "one")))))
            var got: AnswerReply? = AnswerReply.Refused
            model.decide("one", approval.requestId, decision, noteText, kind == "plan") { got = it }
            await { "one" !in model.state.value.busyIds }
            assertTrue(got != null)
            assertEquals(banner, model.state.value.banner?.takeIf { it in banners })
            val request = server.takeRequest()
            assertEquals("/phone/v1/threads/one/answer", request.path)
            server.takeRequest()
            for (value in preferences.values.values) {
                assertFalse(value.toString().contains(command))
                assertFalse(value.toString().contains(noteText))
                assertFalse(value.toString().contains("Run a command"))
            }
        }
    }
}
