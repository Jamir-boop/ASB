package local.asb.companion

import local.asb.companion.ui.LocalUseCameraArea
import local.asb.companion.ui.SafeTopBarInsets
import local.asb.companion.ui.SafeContentInsets
import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedContentTransitionScope
import androidx.compose.animation.AnimatedContentTransitionScope.SlideDirection
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.updateTransition
import androidx.compose.foundation.background
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.graphics.rememberGraphicsLayer
import androidx.compose.ui.zIndex
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import kotlinx.coroutines.cancel
import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Hello
import local.asb.companion.net.AsbError
import local.asb.companion.net.AsbApi
import local.asb.companion.notify.CheckWorker
import local.asb.companion.notify.LiveService
import local.asb.companion.notify.LiveUpdate
import local.asb.companion.notify.Notifier
import local.asb.companion.ui.AsbTheme
import local.asb.companion.ui.EnterFade
import local.asb.companion.ui.ExitFade
import local.asb.companion.ui.ChatScreen
import local.asb.companion.ui.EndpointList
import local.asb.companion.ui.UsageScreen
import local.asb.companion.ui.PairScreen
import local.asb.companion.ui.PairingViewModel
import local.asb.companion.ui.QuestionTap
import local.asb.companion.ui.SessionDashboardPoll
import local.asb.companion.ui.SessionsScreen
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.SettingsScreen
import local.asb.companion.ui.UiState
import local.asb.companion.ui.answerRowToOpen
import local.asb.companion.ui.opensPhoneChat

/** The asb://pair link that a VIEW intent carries, or null. */
internal fun pairingLink(action: String?, data: String?): String? =
    data?.takeIf { action == Intent.ACTION_VIEW && it.startsWith("asb://pair") }

class MainActivity : ComponentActivity() {
    private var notificationsAllowed by mutableStateOf(false)
    private var pendingPairingLink by mutableStateOf<String?>(null)
    // A notification tap that can open the inspector of a row with an open question.
    private var questionTap by mutableStateOf<QuestionTap?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Dark only: transparent bars with light icons over the palette background.
        val bars = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = bars, navigationBarStyle = bars)
        // Fullscreen: the system bars hide; a swipe from an edge shows them for a moment.
        WindowCompat.getInsetsController(window, window.decorView).run {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
        val app = application as AsbApp
        val tag = app.notifier.opened(intent)
        // A recreate restores the screen, and Recents gives the old intent again: neither reviews the link again or opens the
        // inspector again.
        if (savedInstanceState == null && (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0) {
            openPairingLink(intent)
            tag?.let { questionTap = QuestionTap(it, System.currentTimeMillis()) }
        }
        notificationsAllowed = Notifier.notificationsAllowed(this)
        setContent {
            CompositionLocalProvider(LocalUseCameraArea provides app.useCameraArea) {
                AsbTheme(app.palette) {
                    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
                        notificationsAllowed = Notifier.notificationsAllowed(this)
                    }
                    val requestNotifications = {
                        val asked = app.store.notificationPermissionAsked
                        app.store.notificationPermissionAsked = true
                        if (Build.VERSION.SDK_INT >= 33 &&
                            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
                            (!asked || shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS))) {
                            permission.launch(Manifest.permission.POST_NOTIFICATIONS)
                        } else {
                            startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                                .putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
                        }
                    }
                    val pairingModel = viewModel<PairingViewModel>(factory = remember(app) {
                        viewModelFactory { initializer { PairingViewModel(app.store::save) } }
                    })
                    var paired by remember { mutableStateOf(app.store.paired) }
                    // The link only fills the Check the PC screen; the user still compares and pairs.
                    LaunchedEffect(pendingPairingLink) {
                        pendingPairingLink?.let(pairingModel::review)
                        pendingPairingLink = null
                    }
                    if (paired) PairedApp(app, notificationsAllowed, requestNotifications, questionTap, { questionTap = null }) {
                        LiveService.stop(app)
                        app.liveUpdates.value = null
                        AsbApi.forgetUsage()
                        AsbApi.forgetAddresses()
                        app.notifier.clear()
                        pairingModel.reset()
                        app.store.clear()
                        app.usePalette(null)
                        paired = false
                    }
                    else PairScreen(this, pairingModel) { paired = true }
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        (application as AsbApp).resumed = true
        notificationsAllowed = Notifier.notificationsAllowed(this)
        LiveService.startIfEnabled(this)
    }

    override fun onPause() {
        (application as AsbApp).resumed = false
        super.onPause()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        (application as AsbApp).notifier.opened(intent)?.let { questionTap = QuestionTap(it, System.currentTimeMillis()) }
        openPairingLink(intent)
    }

    private fun openPairingLink(intent: Intent) {
        val link = pairingLink(intent.action, intent.dataString) ?: return
        if ((application as AsbApp).store.paired) {
            Toast.makeText(this, "ASB is already paired. Unpair it in Connection, then open the link again.",
                Toast.LENGTH_LONG).show()
        } else {
            pendingPairingLink = link
        }
    }
}

internal enum class Screen { VERIFY, SESSIONS, CONNECTION, CHAT, USAGE }

internal fun startScreen(hasEndpoint: Boolean, revoked: Boolean) =
    if (hasEndpoint && !revoked) Screen.SESSIONS else Screen.VERIFY

@Composable
private fun PairedApp(
    app: AsbApp,
    notificationsAllowed: Boolean,
    onRequestNotificationPermission: () -> Unit,
    questionTap: QuestionTap?,
    onQuestionTapDone: () -> Unit,
    onUnpair: () -> Unit,
) {
    val store = app.store
    val token = store.token
    val deviceId = store.deviceId
    val api = remember(deviceId, token) { app.api() }
    var screen by rememberSaveable(deviceId) { mutableStateOf(startScreen(store.currentEndpoint != null, store.revoked)) }
    var serverName by rememberSaveable(deviceId) { mutableStateOf(store.serverName) }
    var chatRow by rememberSaveable(deviceId) { mutableStateOf<String?>(null) }
    // The time of the last tap that opened a chat; a new one brings the open chat to its request card.
    var requestTapMs by remember { mutableLongStateOf(0L) }
    if (screen == Screen.VERIFY) {
        ConnectionScreen(app, api, onUnpair = onUnpair, onVerified = {
            serverName = it.serverName
            screen = Screen.SESSIONS
        })
    } else {
        LaunchedEffect(deviceId) {
            // A new pairing reaches this screen without a new onResume.
            LiveService.startIfEnabled(app)
            if (Build.VERSION.SDK_INT >= 33 && !store.notificationPermissionAsked) {
                if (notificationsAllowed) store.notificationPermissionAsked = true
                else onRequestNotificationPermission()
            }
        }
        val sessionsModel = viewModel<SessionsViewModel>(key = "sessions:$deviceId", factory = remember(api, serverName) {
            viewModelFactory {
                initializer {
                    SessionsViewModel(api, serverName, store.revoked,
                        saveBaseline = { baseline, engine ->
                            if (app.resumed) store.saveBaselineIfPaired(token, AsbJson.encodeToString(baseline), engine)
                        },
                        notificationMutex = app.notificationMutex,
                        loadBaseline = { engine -> store.loadBaselineIfPaired(token, engine) },
                        initialView = store.view,
                        initialPet = store.pet,
                        savePalette = app::usePalette,
                        showLive = { dashboard, engine ->
                            app.liveUpdates.value = LiveUpdate(dashboard.threads, System.currentTimeMillis(), engine)
                        },
                        networkChanges = app.networkChanges,
                        screenPoll = app.screenPoll,
                        lastRows = app.liveUpdates.value,
                    )
                }
            }
        })
        val unpair = {
            sessionsModel.viewModelScope.cancel()
            sessionsModel.chats.clear()
            onUnpair()
        }
        // Chat and Usage read from the engine that supplied the dashboard.
        val sessionState = sessionsModel.state.collectAsStateWithLifecycle().value
        val engine = sessionState.engine
        LaunchedEffect(sessionState.revoked) { if (sessionState.revoked) sessionsModel.chats.clear() }
        SessionDashboardPoll(sessionsModel)
        val shown = when {
            sessionState.revoked -> Screen.SESSIONS
            screen == Screen.CHAT && chatRow != null -> Screen.CHAT
            screen == Screen.USAGE || screen == Screen.CONNECTION -> screen
            else -> Screen.SESSIONS
        }
        QuestionTapOverDetail(questionTap.takeIf { shown.isDetail() }, sessionState, onDone = onQuestionTapDone,
            onList = { screen = Screen.SESSIONS }, onChat = { id, atMs ->
                requestTapMs = atMs
                chatRow = id
                screen = Screen.CHAT
            })
        ScreenLayers(shown, sessions = { covered ->
            SessionsScreen(sessionsModel, serverName, cardTextScale = app.textScale, backgroundCounts = app.backgroundCounts,
                covered = covered,
                onSettings = { screen = Screen.CONNECTION },
                onChat = { chatRow = it; screen = Screen.CHAT },
                onUsage = { screen = Screen.USAGE },
                onPairAgain = unpair,
                questionTap = questionTap.takeIf { shown == Screen.SESSIONS },
                onQuestionTapDone = onQuestionTapDone)
        }) { target ->
            when (target) {
                Screen.CHAT -> ChatLayers(engine, chatRow!!) { chatEngine, id ->
                    // The dashboard row gives the composer its canMessage and its state; a row that leaves the board drops the composer.
                    val chatThread = sessionState.dashboard?.threads?.firstOrNull { it.id == id }
                    ChatScreen(api, chatEngine, id, chatThread, sessionState.dashboard?.threads.orEmpty(),
                        onBack = { screen = Screen.SESSIONS }, requestModel = sessionsModel, offline = sessionState.offline,
                        requestTapMs = requestTapMs)
                }
                Screen.USAGE -> UsageScreen(api, engine, onBack = { screen = Screen.SESSIONS })
                Screen.CONNECTION -> SettingsScreen(store, api, notificationsAllowed,
                    onBack = { screen = Screen.SESSIONS },
                    onUnpair = unpair,
                    onRequestNotificationPermission = onRequestNotificationPermission,
                    onCheckNow = { CheckWorker.checkNow(app) },
                    onPersistentUnreadChanged = sessionsModel::refresh,
                    onViewChanged = sessionsModel::setView,
                    onPetChanged = sessionsModel::setPet,
                    onTextScaleChanged = app::useTextScale,
                    backgroundCounts = app.backgroundCounts,
                    onBackgroundCountsChanged = app::useBackgroundCounts,
                    useCameraArea = app.useCameraArea,
                    onUseCameraAreaChanged = app::chooseCameraArea,
                    liveNotification = app.liveNotification,
                    onLiveNotificationChanged = app::useLiveNotification,
                )
                else -> Unit
            }
        }
    }
}

/**
 * A notification tap while a detail screen covers the list: after a fresh list it opens the chat of its row, as the list does. The
 * list itself takes the tap when it must open the inspector or read the text switch first.
 */
@Composable
internal fun QuestionTapOverDetail(tap: QuestionTap?, state: UiState, onDone: () -> Unit, onList: () -> Unit,
    onChat: (String, Long) -> Unit) {
    LaunchedEffect(tap, state.lastUpdateMs) {
        if (tap == null || state.lastUpdateMs <= tap.atMs) return@LaunchedEffect
        val row = answerRowToOpen(tap.tag, state.dashboard?.threads.orEmpty())
        when {
            // The request is over: the app opens as it was.
            row == null -> onDone()
            opensPhoneChat(row, state.sendText) -> { onDone(); onChat(row.id, tap.atMs) }
            else -> onList()
        }
    }
}

/** One chat; another row (a notification tap) or engine fades to a chat of its own, with its own scroll place. */
@Composable
internal fun ChatLayers(engine: String, id: String, chat: @Composable (String, String) -> Unit) {
    val shown = engine to id
    AnimatedContent(shown, transitionSpec = { fadeIn(EnterFade) togetherWith fadeOut(ExitFade) using null }, label = "chat") { target ->
        Box(if (target != shown) Modifier.clearAndSetSemantics {} else Modifier) { chat(target.first, target.second) }
    }
}

@Composable
internal fun ScreenLayers(shown: Screen, sessions: @Composable (Boolean) -> Unit, detail: @Composable (Screen) -> Unit) {
    val transition = updateTransition(shown, label = "screen")
    val popping = !shown.isDetail() && (transition.currentState.isDetail() || transition.isRunning)
    val exit = rememberGraphicsLayer()
    Box(Modifier.fillMaxSize()) {
        // During pop the list is first for hit testing. Draw the outgoing detail above it without moving its bounds.
        Box(if (popping) Modifier.fillMaxSize().pointerInput(Unit) {}.drawWithContent {
            drawContent()
            drawLayer(exit)
        } else Modifier.fillMaxSize()) {
            sessions(shown.isDetail() && transition.currentState == shown && !transition.isRunning)
        }
        // Block touches even in the strip exposed by a sliding detail.
        if (shown.isDetail()) Box(Modifier.fillMaxSize().pointerInput(Unit) {})
        val layer = if (popping) Modifier.zIndex(-1f).drawWithContent {
            exit.record { this@drawWithContent.drawContent() }
        } else Modifier
        transition.AnimatedContent(layer.fillMaxSize(), transitionSpec = { switchScreen() using null }) { target ->
            if (target.isDetail()) Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)
                .then(if (target != shown) Modifier.clearAndSetSemantics {} else Modifier)) {
                detail(target)
            } else Box(Modifier.fillMaxSize())
        }
    }
}

// Material 3 emphasized decelerate and accelerate curves.
private val EnterEase = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)
private val ExitEase = CubicBezierEasing(0.3f, 0f, 0.8f, 0.15f)
private fun Screen.isDetail() = this == Screen.CHAT || this == Screen.USAGE || this == Screen.CONNECTION

private fun AnimatedContentTransitionScope<Screen>.switchScreen(): ContentTransform = when {
    // Push: the detail screen slides in over the list. The list stays opaque and still until the slide ends, so the window
    // background never shows through.
    targetState.isDetail() && !initialState.isDetail() ->
        (slideIntoContainer(SlideDirection.Start, tween(200, easing = EnterEase)) { it / 8 } +
            fadeIn(tween(200, easing = EnterEase))) togetherWith ExitTransition.KeepUntilTransitionsFinished
    // Pop: the detail screen slides out over the list, which is already composed under it.
    !targetState.isDetail() && initialState.isDetail() ->
        ContentTransform(EnterTransition.None,
            slideOutOfContainer(SlideDirection.End, tween(100, easing = ExitEase)) { it / 8 } +
                fadeOut(ExitFade),
            targetContentZIndex = -1f)
    else -> fadeIn(EnterFade) togetherWith fadeOut(ExitFade)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ConnectionScreen(
    app: AsbApp,
    api: AsbApi,
    onUnpair: () -> Unit,
    onBack: (() -> Unit)? = null,
    onVerified: (Hello) -> Unit = {},
) {
    var hello by remember { mutableStateOf<Hello?>(null) }
    var error by remember { mutableStateOf<AsbError?>(null) }
    var busy by remember { mutableStateOf(!app.store.revoked) }
    var attempt by remember { mutableIntStateOf(0) }
    var confirmUnpair by remember { mutableStateOf(false) }
    val currentOnVerified by rememberUpdatedState(onVerified)
    if (onBack != null) BackHandler(onBack = onBack)
    LaunchedEffect(api, attempt) {
        if (app.store.revoked) error = AsbError.NotPaired
        else {
            busy = true
            error = null
            hello = null
            try {
                val reply = api.hello()
                if (reply.deviceId != app.store.deviceId) throw AsbError.Server("ASB sent an invalid response. Try again.")
                hello = reply
                currentOnVerified(reply)
            }
            catch (cause: AsbError) { error = cause }
            finally { busy = false }
        }
    }
    Scaffold(contentWindowInsets = SafeContentInsets, topBar = {
        TopAppBar(title = { Text(if (onBack == null) "ASB" else "Connection") },
            navigationIcon = { onBack?.let { TextButton(onClick = it) { Text("Back") } } }, windowInsets = SafeTopBarInsets)
    }) { padding ->
        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding), contentAlignment = Alignment.TopCenter) {
            Column(
                modifier = Modifier.widthIn(max = 600.dp).fillMaxWidth()
                    .verticalScroll(rememberScrollState()).padding(24.dp),
                verticalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                Text(
                    text = when {
                        busy -> "Checking ASB…"
                        hello != null -> "Connected to ${hello!!.serverName}"
                        else -> "Connection needs attention"
                    },
                    style = MaterialTheme.typography.headlineSmall,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                )
                EndpointList(app.store.endpoints, app.store.currentEndpoint, app.store.port)
                hello?.let { Text("ASB ${it.asbVersion}") }
                error?.let { Text(it.message.orEmpty(), color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
                if (error === AsbError.NotPaired) {
                    Button(onClick = onUnpair, modifier = Modifier.fillMaxWidth()) { Text("Pair again") }
                } else {
                    Button(onClick = { attempt++ }, enabled = !busy, modifier = Modifier.fillMaxWidth()) {
                        Text("Check connection")
                    }
                    OutlinedButton(onClick = { confirmUnpair = true }, modifier = Modifier.fillMaxWidth()) {
                        Text("Unpair this phone")
                    }
                }
            }
        }
    }
    if (confirmUnpair) AlertDialog(
        onDismissRequest = { confirmUnpair = false },
        title = { Text("Unpair this phone?") },
        text = { Text("Also remove this phone in ASB Preferences > Phone on the PC.") },
        confirmButton = { TextButton(onClick = onUnpair) { Text("Unpair") } },
        dismissButton = { TextButton(onClick = { confirmUnpair = false }) { Text("Cancel") } },
    )
}
