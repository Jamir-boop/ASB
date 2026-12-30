package local.asb.companion.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.Typeface
import android.os.SystemClock
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.ReportDrawnWhen
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Image
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.VisibilityThreshold
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.IndicationNodeFactory
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.lazy.LazyItemScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.runtime.key
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.drawscope.ContentDrawScope
import androidx.compose.ui.node.DelegatableNode
import androidx.compose.ui.node.DrawModifierNode
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import kotlinx.coroutines.launch
import local.asb.companion.data.Palette
import local.asb.companion.data.displaySourceColor
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListLayoutInfo
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.material3.pulltorefresh.rememberPullToRefreshState
import androidx.compose.runtime.rememberCoroutineScope
import kotlinx.coroutines.flow.first
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.toSize
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ripple
import androidx.compose.foundation.indication
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.RadioButton
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.PhoneApproval
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SheetValue
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import local.asb.companion.R
import local.asb.companion.data.Message
import local.asb.companion.data.Provider
import local.asb.companion.data.Store
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import local.asb.companion.data.Thread
import local.asb.companion.data.endpointLabel
import kotlin.math.pow
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.material3.Switch
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.ButtonDefaults
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import local.asb.companion.data.edgeColor
import local.asb.companion.data.mixColor
import local.asb.companion.data.luminance
import local.asb.companion.data.readableColor
import kotlin.math.roundToInt

/** Keep the same dashboard read alive when the list opens or closes a chat. */
@Composable
internal fun SessionDashboardPoll(viewModel: SessionsViewModel) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(viewModel, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { viewModel.poll() }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionsScreen(
    viewModel: SessionsViewModel,
    serverName: String,
    cardTextScale: Float,
    backgroundCounts: Boolean,
    onSettings: () -> Unit,
    onChat: (String) -> Unit,
    onUsage: () -> Unit,
    onPairAgain: () -> Unit,
    covered: Boolean = false,
    questionTap: QuestionTap? = null,
    onQuestionTapDone: () -> Unit = {},
) = BoxWithConstraints(if (covered) Modifier.drawWithContent {}.clearAndSetSemantics {} else Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    // The list is drawn once it shows rows or the Offline state; `Fully drawn` in logcat then gives the time to content.
    ReportDrawnWhen { state.dashboard != null || state.offline }
    val lifecycleOwner = LocalLifecycleOwner.current
    val context = LocalContext.current
    val phoneDensity = LocalDensity.current
    val density = phoneDensity.density
    val store = remember(context) { Store(context) }
    // The pinch zoom of the cards, saved in the store; it is a factor on the Card text size.
    var zoom by remember(store) { mutableIntStateOf(store.cardZoom) }
    val cardScale = cardFontScale(phoneDensity.fontScale, cardTextScale, zoom)
    // Only the session cards get this density; the rest of the screen keeps the phone font size.
    val cardDensity = remember(density, cardScale) { Density(density, cardScale) }
    val snackbar = remember { SnackbarHostState() }
    val keyboard = LocalSoftwareKeyboardController.current
    // Landscape and other wide windows use the desktop Column Flow.
    val flow = maxWidth >= 600.dp
    var searchOpened by rememberSaveable { mutableStateOf(false) }
    var focusSearch by remember { mutableStateOf(false) }
    val searching = searchOpen(searchOpened, state.filter.query)
    val searchFocus = remember { FocusRequester() }
    var discMenu by remember(covered) { mutableStateOf(false) }
    val comfortable = state.view != "compact"
    val rowGap = if (comfortable) COMFORTABLE_CARD_GAP else 0
    val rowHeight = if (comfortable) comfortableCardHeight(cardScale) else compactRowHeight(cardScale)
    var showFilters by rememberSaveable(covered) { mutableStateOf(false) }
    // The top bar height in px with its inset, the band, and the chip row: the message pill shows under it.
    var topBarHeight by remember { mutableIntStateOf(0) }
    val pullState = rememberPullToRefreshState()
    val scope = rememberCoroutineScope()
    // The inspector row ID and the long-press point in window pixels. A rotation closes it.
    var inspector by remember(covered) { mutableStateOf<Pair<String, Offset>?>(null) }
    var dismissedWarnings by remember { mutableStateOf(store.dismissedWarnings) }
    fun dismissWarning(provider: Provider) {
        dismissedWarnings = dismissedWarnings + (provider.id to provider.message)
        store.dismissedWarnings = dismissedWarnings
    }
    var initialError by rememberSaveable { mutableStateOf<String?>(null) }
    var nowMs by remember { mutableLongStateOf(System.currentTimeMillis()) }
    // The placed marks and cards. Only a message in flight reads their places, so a scroll writes nothing here.
    val placedMarks = remember { mutableMapOf<String, LayoutCoordinates>() }
    val placedCards = remember { mutableMapOf<String, LayoutCoordinates>() }
    val pets by rememberPets()
    val delivery = remember { DeliveryMotion() }
    var petFlights by delivery.pets
    var listOrigin by remember { mutableStateOf(Offset.Zero) }
    var listSize by remember { mutableStateOf(IntSize.Zero) }
    var flights by delivery.lights
    var highlights by delivery.highlights
    var frameNanos by remember { mutableLongStateOf(System.nanoTime()) }
    var motionGeneration by remember { mutableLongStateOf(0L) }
    val threads = state.dashboard?.threads.orEmpty()
    val allRows = remember(threads, state.filter) { filteredRows(threads, state.filter) }
    // A new search or filter starts again at the first page.
    var shown by remember(state.filter) { mutableIntStateOf(ROW_PAGE) }
    // The column flow does not scroll down, so only the one-column list pages its rows.
    val rows = remember(allRows, shown, flow, state.filter.query) { if (flow) allRows else pageRows(allRows, shown, state.filter.query) }
    val hiddenRows = allRows.size - rows.size
    val rowsById = remember(rows) { rows.associateBy { it.id } }
    val rowIndexes = remember(rows) { rows.indices.associateBy { rows[it].id } }
    val currentRowIndexes by rememberUpdatedState(rowIndexes)
    val currentDensity by rememberUpdatedState(density)
    val providers = state.dashboard?.providers.orEmpty()
    val warnings = remember(providers, dismissedWarnings) {
        providers.filter { it.status == "warning" && it.message.isNotBlank() && dismissedWarnings[it.id] != it.message }
    }
    // Only the column flow reads the list size here: the one-column list does not run this body again when its size changes.
    val flowSize = if (flow) listSize else IntSize.Zero
    val packing = remember(rows, flowSize, rowHeight, rowGap, density) {
        packColumns(rows, (flowSize.width / density).toInt(), (flowSize.height / density).toInt(), rowHeight = rowHeight,
            minGap = minOf(rowGap, COMFORTABLE_MIN_CARD_GAP).toFloat(), maxGap = rowGap.toFloat())
    }
    val currentPacking by rememberUpdatedState(packing)
    // A new list state per layout: a view change or a repack shows the new layout at once, with no card motion.
    // It starts at the first session that was visible before, so rotation keeps that session in view.
    // A list that was at the top (anchor "") or a missing anchor starts at the top, so warnings and moved rows stay in view.
    // The number of one-column items before the first row: the warnings and the "empty" item.
    val lead = warnings.size + (if (rows.isEmpty()) 1 else 0)
    val listState = remember(flow, state.view, if (flow) packing.columns to packing.capacity else null) {
        LazyListState(startIndex(rows.indexOfFirst { it.id == viewModel.anchorId }, flow, packing.capacity, lead))
    }
    // The keys of the one-column list, in the same order as its items.
    val listKeys = remember(warnings, rows, hiddenRows) {
        buildList<Any> {
            warnings.forEach { add("warning:${it.id}") }
            if (rows.isEmpty()) add("empty")
            rows.forEach { add(it.id) }
            if (hiddenRows > 0) add("show-more")
            add("bottom-space")
        }
    }
    // An empty list goes to the top, so a warning that may explain it shows.
    if (!flow) KeepPositionOnChange(listState, listKeys, top = rows.isEmpty(), lead = lead)
    LaunchedEffect(listState, flow) {
        snapshotFlow {
            if (listState.firstVisibleItemIndex == 0 && listState.firstVisibleItemScrollOffset == 0) ""
            else if (flow) currentPacking.parts.getOrNull(listState.firstVisibleItemIndex)?.firstOrNull()?.id
            else listState.layoutInfo.visibleItemsInfo.firstOrNull { it.key in currentRowIndexes }?.key as? String
        }.collect { id -> if (id != null) viewModel.anchorId = id }
    }
    // Not read in this body: each card that scrolls in or out changes it. The body reads only the two answers below.
    val visibleRows = remember(rowsById, listState, flow, packing) {
        derivedStateOf {
            if (flow) listState.layoutInfo.visibleItemsInfo.flatMap { packing.parts.getOrNull(it.index).orEmpty() }
            else listState.layoutInfo.visibleItemsInfo.mapNotNull { rowsById[it.key] }
        }
    }
    val inspectorRow = inspector?.let { (id, _) -> rowsById[id] }
    // The inspector shows its row's timer even when the row is off screen.
    val clockRows = remember(visibleRows, inspectorRow) { { visibleRows.value + listOfNotNull(inspectorRow) } }
    val clockIntervalMs by remember(clockRows) {
        derivedStateOf { clockRows().let { if (it.isEmpty()) 0L else clockInterval(it, nowMs) * 1000 } }
    }
    val anyWorking by remember(visibleRows) { derivedStateOf { visibleRows.value.any { it.state == "working" } } }
    val workingOnly = state.filter.states == setOf("working")
    // The counts read only Include archived, so a search or another filter does not count again.
    val counts = remember(threads, state.filter.archived) { pillCounts(threads, state.filter) }
    // The place in the list box now; ask only for a row on screen, as the list uses the nodes of a scrolled-out card again.
    fun place(placed: LayoutCoordinates?) = placed?.takeIf { it.isAttached }
        ?.let { androidx.compose.ui.geometry.Rect(it.positionInRoot() - listOrigin, it.size.toSize()) }

    fun markCenter(id: String) = place(placedMarks[id])?.center

    fun endpoint(id: String) = if (flow) flowEndpoint(
        id, ::markCenter, listSize, listState.layoutInfo, currentRowIndexes, currentPacking.capacity,
        rowHeight * currentDensity, currentPacking.gap * currentDensity, currentDensity,
    ) else messageEndpoint(
        id, ::markCenter, listSize, listState.layoutInfo, currentRowIndexes, currentDensity,
    )

    fun petPoint(id: String): PetPoint? {
        val center = markCenter(id) ?: return null
        val floor = place(placedCards[id])?.bottom ?: return null
        return PetPoint((center.x / density).toDouble(), (center.y / density).toDouble(), (floor / density).toDouble())
    }

    val animationsOff = rememberReducedMotion()
    val reducedMotion by rememberUpdatedState(animationsOff)
    val workingStep = rememberWorkingStep(animationsOff, !covered && !state.offline && anyWorking)
    // While Offline, a Working time stays at the last good dashboard and does not count up.
    val workingNowMs = workingClockMs(nowMs, state.offline, state.lastUpdateMs)
    LaunchedEffect(viewModel, lifecycleOwner, state.revoked, covered) {
        if (!covered && !state.revoked) lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            try {
                awaitCancellation()
            } finally {
                motionGeneration++
                flights = emptyList()
                petFlights = emptyList()
                highlights = emptyMap()
                delivery.static.clear()
            }
        }
    }
    // Read at each tick, not a key: a row that scrolls in must not restart the clock.
    val currentClockRows by rememberUpdatedState(clockRows)
    LaunchedEffect(lifecycleOwner, clockIntervalMs, state.revoked, covered) {
        if (!covered && !state.revoked && clockIntervalMs > 0) {
            lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (isActive) {
                    nowMs = System.currentTimeMillis()
                    val resetDelay = currentClockRows().map { it.limitResetsAtMs }.filter { it > nowMs }.minOrNull()?.minus(nowMs)
                    delay(minOf(clockIntervalMs, resetDelay ?: clockIntervalMs))
                }
            }
        }
    }
    LaunchedEffect(lifecycleOwner, state.offline, covered) {
        if (!covered && state.offline) lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (isActive) {
                nowMs = System.currentTimeMillis()
                delay(60_000)
            }
        }
    }
    LaunchedEffect(rowsById) {
        flights = flights.filter { it.message.from in rowsById && it.message.to in rowsById }
        petFlights = petFlights.filter { it.message.from in rowsById && it.message.to in rowsById }
        highlights = highlights.filterKeys { it in rowsById }
        placedCards.keys.retainAll(rowsById.keys)
        placedMarks.keys.retainAll(rowsById.keys)
    }
    LaunchedEffect(viewModel, state.dashboard?.messages, rowsById, state.revoked, covered) {
        if (state.revoked) return@LaunchedEffect
        val messages = state.dashboard?.messages ?: return@LaunchedEffect
        val (play, seen) = newMessages(messages, viewModel.seenMessages, rowsById.keys,
            System.currentTimeMillis(), MESSAGE_FLIGHT_LIMIT - flights.size - petFlights.size)
        viewModel.seenMessages = seen
        if (covered || play.isEmpty()) return@LaunchedEffect
        val generation = motionGeneration
        // New rows need one layout before their provider centers are available.
        withFrameNanos { }
        if (generation != motionGeneration ||
            !lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) || state.revoked) return@LaunchedEffect
        val startedAt = System.nanoTime()
        val now = SystemClock.uptimeMillis()
        val added = mutableListOf<MessageFlight>()
        val addedPets = mutableListOf<PetFlight>()
        val lit = highlights.toMutableMap()
        for (message in play) {
            val start = endpoint(message.from) ?: continue
            val end = endpoint(message.to) ?: continue
            if (start.outside && end.outside) continue
            if (reducedMotion) {
                delivery.show(message, now, rowsById)
                continue
            }
            val pet = pets?.pets?.get(state.pet)
            val sender = petPoint(message.from)
            val receiver = petPoint(message.to)
            if (messagePlay(state.pet, pet != null, reducedMotion, start.outside, end.outside) == MessagePlay.PET &&
                sender != null && receiver != null && pet != null &&
                flights.size + petFlights.size + added.size + addedPets.size < MESSAGE_FLIGHT_LIMIT) {
                val scale = if (comfortable) 2.0 else 1.0
                addedPets += PetFlight(message, startedAt, pet, scale, petPlan(pet, scale, sender, receiver))
                lit[message.from] = SystemClock.uptimeMillis() + 400
                continue
            }
            lit[message.from] = now + 160
            if (flights.size + petFlights.size + added.size + addedPets.size < MESSAGE_FLIGHT_LIMIT) added += MessageFlight(
                message, startedAt, messageDuration(((end.point - start.point).getDistance() / density).toDouble()),
                start.outside,
            )
        }
        if (!reducedMotion) highlights = lit
        if (added.isNotEmpty() || addedPets.isNotEmpty()) {
            frameNanos = startedAt
            flights = flights + added
            petFlights = petFlights + addedPets
        }
    }
    LaunchedEffect(highlights, delivery.static.size) {
        val next = (highlights.values + delivery.static.values.map { it.until }).minOrNull() ?: return@LaunchedEffect
        delay((next - SystemClock.uptimeMillis()).coerceAtLeast(1))
        val now = SystemClock.uptimeMillis()
        delivery.static.entries.removeAll { it.value.until <= now }
        highlights = highlights.filterValues { it > now }
    }
    LaunchedEffect(covered, animationsOff, flights.isNotEmpty() || petFlights.isNotEmpty()) {
        if (covered) return@LaunchedEffect
        if (animationsOff) {
            delivery.stop(SystemClock.uptimeMillis(), rowsById)
            return@LaunchedEffect
        }
        while (flights.isNotEmpty() || petFlights.isNotEmpty()) {
            withFrameNanos { frameNanos = it }
            val visible = visibleRows.value.map { it.id }.toSet()
            petFlights = petFlights.mapNotNull { flight ->
                if (flight.message.from !in visible || flight.message.to !in visible) null
                else {
                    if (!flight.arrived && flight.elapsedMs(frameNanos) >= flight.plan.ta) {
                        highlights = highlights + (flight.message.to to (SystemClock.uptimeMillis() + 360))
                        flight.copy(arrived = true)
                    } else flight
                }
            }.filter { it.elapsedMs(frameNanos) < it.plan.end }
            flights = flights.map { flight ->
                if (flight.receiverOutside == null && flight.elapsedMs(frameNanos) >= flight.durationMs) {
                    flight.copy(receiverOutside = endpoint(flight.message.to)?.outside ?: true)
                } else flight
            }.filter { it.elapsedMs(frameNanos) < it.durationMs + if (it.receiverOutside == true) 720 else 420 }
        }
    }
    LaunchedEffect(focusSearch) {
        if (focusSearch) {
            searchFocus.requestFocus()
            keyboard?.show()
            focusSearch = false
        }
    }
    fun closeSearch() {
        keyboard?.hide()
        searchOpened = false
        // As the board Esc and ×: the search and all filters clear.
        viewModel.setFilter(Filter())
    }
    BackHandler(enabled = !covered && !state.revoked && (searching || state.filter != Filter())) { closeSearch() }
    LaunchedEffect(inspector, inspectorRow) {
        if (inspector != null && inspectorRow == null) inspector = null
    }
    LaunchedEffect(viewModel, lifecycleOwner, covered) {
        if (!covered) lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { viewModel.watchSendText() }
    }
    // A notification tap uses the same destination as a card tap, after a fresh list and its engine's text switch.
    LaunchedEffect(questionTap, state.lastUpdateMs, state.sendTextRead) {
        val tap = questionTap ?: return@LaunchedEffect
        if (state.lastUpdateMs <= tap.atMs) return@LaunchedEffect
        val row = answerRowToOpen(tap.tag, threads)
        if (row != null && opensPhoneChat(row, true) && !state.sendTextRead) return@LaunchedEffect
        onQuestionTapDone()
        if (row != null) {
            keyboard?.hide()
            if (opensPhoneChat(row, state.sendText)) onChat(row.id) else inspector = row.id to Offset.Zero
        }
    }
    LaunchedEffect(state.lastError) {
        state.lastError?.let { message ->
            if (state.dashboard == null) initialError = message
            // The Offline band is the message while it shows, so the pill does not say the same error again.
            if (!state.offline) snackbar.showSnackbar(message)
            if (viewModel.state.value.lastError == message) viewModel.clearError()
        }
    }
    LaunchedEffect(state.dashboard) {
        if (state.dashboard != null) initialError = null
    }
    LaunchedEffect(state.banner) {
        state.banner?.let { message ->
            snackbar.showSnackbar(message)
            if (viewModel.state.value.banner == message) viewModel.dismissBanner()
        }
    }

    // The card reads its font scale from LocalDensity for its text and minimum height, so it matches rowHeight.
    @Composable
    fun card(row: Thread, modifier: Modifier) = CompositionLocalProvider(LocalDensity provides cardDensity) {
        SessionCard(
            row = row,
            comfortable = comfortable,
            showBackground = backgroundCounts,
            drawerView = state.filter.drawerOnly,
            busy = row.id in state.busyIds,
            opening = row.id in state.openingIds,
            confirmed = row.id in state.readConfirmedIds,
            nowMs = nowMs,
            workingNowMs = workingNowMs,
            offline = state.offline,
            messageLit = row.id in highlights,
            roles = delivery.roles(row.id),
            onMarkPlaced = { placedMarks[row.id] = it },
            onCardPlaced = { placedCards[row.id] = it },
            workingStep = workingStep,
            sendText = state.sendText,
            onChat = { keyboard?.hide(); onChat(row.id) },
            onActions = { point -> keyboard?.hide(); inspector = row.id to point },
            onCorner = { action -> viewModel.action(row.id, action) },
            folder = pathMatch(row, state.filter.query),
            modifier = modifier,
        )
    }

    @Composable
    fun emptyState(modifier: Modifier) = if (state.dashboard == null && !state.offline && initialError == null &&
        state.lastError == null) Box(modifier.padding(24.dp), contentAlignment = Alignment.Center) {
        if (animationsOff) StaticLoading() else Column(horizontalAlignment = Alignment.CenterHorizontally) {
            CircularProgressIndicator(Modifier.semantics {
                contentDescription = "Loading sessions"
            })
            Spacer(Modifier.height(16.dp))
            Text("Loading sessions…")
        }
    } else Box(modifier) {
        // The shared empty layout of Sessions, Messages, and Usage: top-aligned, 24 dp from the top bar and the sides; a
        // titleMedium line, 8 dp, one bodyMedium sentence in the caption color, 16 dp, and at most one tonal action.
        val (title, sentence) = when {
            state.dashboard == null -> "Could not load sessions" to
                (initialError ?: state.lastError ?: "Check the PC and Wi-Fi, then refresh.")
            threads.isEmpty() -> "No sessions on ${serverName.ifBlank { "the PC" }}" to
                "Chats from Claude, Codex, and OpenCode on the PC show here."
            else -> "No matching sessions" to "Change the search or filters."
        }
        Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, top = 24.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium, color = hexColor(LocalPalette.current.text))
            Spacer(Modifier.height(8.dp))
            Text(sentence, style = MaterialTheme.typography.bodyMedium, color = hexColor(LocalPalette.current.muted))
            Spacer(Modifier.height(16.dp))
            when (emptyStateAction(state.dashboard != null, threads.isNotEmpty(), state.offline)) {
                EmptyAction.CLEAR -> FilledTonalButton(onClick = { closeSearch() }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Text("Clear search and filters")
                }
                EmptyAction.REFRESH -> FilledTonalButton(onClick = viewModel::refresh, enabled = !state.refreshing,
                    modifier = Modifier.heightIn(min = 48.dp)) { Text("Refresh") }
                EmptyAction.NONE -> {}
            }
        }
    }

    @Composable
    fun searchField(modifier: Modifier, height: Dp, placeholder: String) {
        val palette = LocalPalette.current
        val muted = hexColor(palette.muted)
        BasicTextField(
            value = state.filter.query,
            onValueChange = { viewModel.setFilter(state.filter.copy(query = it)) },
            singleLine = true,
            textStyle = MaterialTheme.typography.bodyMedium.copy(color = hexColor(palette.text)),
            cursorBrush = SolidColor(hexColor(palette.accent)),
            keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Search),
            keyboardActions = KeyboardActions(onSearch = { keyboard?.hide() }),
            modifier = modifier.heightIn(min = height).focusRequester(searchFocus)
                .semantics { contentDescription = "Search sessions" },
        ) { inner ->
            Row(
                // A minimum height, so large text makes the field taller and does not clip.
                modifier = Modifier.fillMaxWidth().heightIn(min = height)
                    .border(1.dp, hexColor(controlOutline(palette)), CircleShape)
                    .padding(start = 12.dp, end = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(Icons.Default.Search, contentDescription = null, tint = muted, modifier = Modifier.size(18.dp))
                Box(Modifier.weight(1f)) {
                    if (state.filter.query.isEmpty()) Text(placeholder, style = MaterialTheme.typography.bodyMedium,
                        color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    inner()
                }
                // Portrait closes search mode; the always-visible Column Flow field only clears its query.
                if (!flow || state.filter.query.isNotEmpty()) Box(
                    Modifier.size(height - 4.dp).wrapContentSize(unbounded = true).size(48.dp).clip(CircleShape)
                        .clickable(role = Role.Button) {
                            closeSearch()
                        }.semantics { contentDescription = if (flow) "Clear search" else "Close search" },
                    contentAlignment = Alignment.Center,
                ) { Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(20.dp)) }
            }
        }
    }

    @Composable
    fun pills(modifier: Modifier) {
        val scroll = rememberScrollState()
        Row(
            // The row fades out over 22 dp at its end while more pills are past that edge.
            modifier = modifier.graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen).drawWithContent {
                drawContent()
                if (scroll.canScrollForward) drawRect(
                    Brush.horizontalGradient(listOf(Color.Black, Color.Transparent), size.width - 22.dp.toPx(), size.width),
                    topLeft = Offset(size.width - 22.dp.toPx(), 0f),
                    blendMode = BlendMode.DstIn,
                )
            }.horizontalScroll(scroll).padding(end = 18.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // While Offline the counts are the last known ones, so they show in the muted caption color.
            SessionChip(if (counts.pending > 0) "Pending ${counts.pending}" else "Pending", state.filter.pendingOnly, dimCount = state.offline,
                description = pillDescription("Pending", counts.pending), onClick = {
                val selected = !state.filter.pendingOnly
                viewModel.setFilter(state.filter.copy(
                    pendingOnly = selected,
                    drawerOnly = if (selected) false else state.filter.drawerOnly,
                ))
            })
            SessionChip(if (counts.working > 0) "Working ${counts.working}" else "Working", workingOnly, dimCount = state.offline,
                description = pillDescription("Working", counts.working), onClick = {
                viewModel.setFilter(state.filter.copy(
                    states = if (workingOnly) STATES.toSet() else setOf("working"),
                ))
            })
            SessionChip(
                if (counts.drawer > 0) "Drawer ${counts.drawer}" else "Drawer", state.filter.drawerOnly, dimCount = state.offline,
                description = pillDescription("Drawer", counts.drawer),
                onClick = {
                    val selected = !state.filter.drawerOnly
                    viewModel.setFilter(state.filter.copy(
                        drawerOnly = selected,
                        pendingOnly = if (selected) false else state.filter.pendingOnly,
                    ))
                },
            )
            SessionChip(
                "Filters", activeFilterChips(state.filter).isNotEmpty(),
                description = filtersDescription(state.filter),
                icon = FiltersIcon,
                onClick = { keyboard?.hide(); showFilters = true },
            )
        }
    }

    @Composable
    fun disc(connection: String) = Box {
        val palette = LocalPalette.current
        // The disc is 24 dp in the row; its touch area is 48 dp around it, as the card corner controls.
        Box(
            Modifier.size(24.dp).wrapContentSize(unbounded = true).size(48.dp).clip(CircleShape)
                .combinedClickable(
                    role = Role.Button,
                    onClickLabel = "Show connection",
                    onLongClickLabel = "Show connection",
                    onLongClick = { discMenu = true },
                    onClick = { discMenu = true },
                ).semantics { contentDescription = "ASB connection: $connection" },
            contentAlignment = Alignment.Center,
        ) {
            Box(Modifier.size(24.dp)) {
                Image(painterResource(R.drawable.ic_launcher_disc), contentDescription = null, modifier = Modifier.fillMaxSize())
                // A 9 dp status dot with a 2 dp ring in the background color, 1 dp past the disc corner.
                // Live is a filled dot and Offline a hollow ring, so the state does not depend on color only.
                Box(
                    Modifier.align(Alignment.BottomEnd).offset(3.dp, 3.dp).size(13.dp)
                        .background(hexColor(palette.background), CircleShape).padding(2.dp)
                        .then(if (state.offline) Modifier.border(2.dp, hexColor(palette.muted), CircleShape)
                            else Modifier.background(hexColor(palette.success), CircleShape)),
                )
            }
        }
        DropdownMenu(expanded = discMenu, onDismissRequest = { discMenu = false }) {
            Text(connection, style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp).widthIn(max = 280.dp))
            lastUpdateText(state.lastUpdateMs, nowMs).takeIf { it.isNotEmpty() }?.let {
                Text(it, fontSize = 11.sp, color = hexColor(palette.muted),
                    modifier = Modifier.padding(start = 12.dp, end = 12.dp, bottom = 8.dp).widthIn(max = 280.dp))
            }
            DropdownMenuItem(
                text = { Text(if (state.offline) "Retry" else "Refresh") },
                leadingIcon = { Icon(Icons.Default.Refresh, contentDescription = null) },
                enabled = !state.refreshing,
                onClick = { discMenu = false; viewModel.refresh() },
            )
        }
    }

    // The card that was at the top of the one-column list stays at the top; Column Flow starts at the anchor row.
    fun setZoom(value: Int) {
        if (value == zoom) return
        if (!flow && (listState.firstVisibleItemIndex > 0 || listState.firstVisibleItemScrollOffset > 0)) {
            listState.requestScrollToItem(listState.firstVisibleItemIndex)
        }
        zoom = value
        store.cardZoom = value
    }
    val currentSetZoom by rememberUpdatedState(::setZoom)

    // Shown only off 100%, as the board zoom badge; a tap resets the zoom.
    @Composable
    fun zoomBadge() {
        val palette = LocalPalette.current
        Box(
            Modifier.heightIn(min = 48.dp).widthIn(min = 48.dp).clip(CircleShape)
                .clickable(role = Role.Button, onClickLabel = "Reset zoom") { setZoom(100) }
                .semantics { contentDescription = zoomBadgeDescription(zoom) },
            contentAlignment = Alignment.Center,
        ) {
            Text(
                zoomBadgeText(zoom), fontSize = 12.sp, color = hexColor(palette.text), maxLines = 1,
                modifier = Modifier.clearAndSetSemantics { }
                    .border(1.dp, hexColor(controlOutline(palette)), CircleShape)
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            )
        }
    }

    @Composable
    fun topBar() {
        val palette = LocalPalette.current
        val connection = connectionText(serverName, state.offline, state.path?.let(::endpointLabel))
        val inbox: @Composable () -> Unit = {
            if (!state.offline && state.dashboard != null) {
                InboxButton(viewModel, state.engine, state.lastUpdateMs, covered)
            }
        }
        val settings: @Composable () -> Unit = {
            var mainMenu by remember(covered) { mutableStateOf(false) }
            Box {
                IconButton(onClick = { mainMenu = true }) { Icon(Icons.Default.MoreVert, contentDescription = "Main menu") }
                DropdownMenu(expanded = mainMenu, onDismissRequest = { mainMenu = false }) {
                    DropdownMenuItem(text = { Text("Usage") }, onClick = { mainMenu = false; onUsage() })
                    HorizontalDivider()
                    DropdownMenuItem(text = { Text("Settings") }, onClick = { mainMenu = false; onSettings() })
                }
            }
        }
        Column(Modifier.fillMaxWidth().onSizeChanged { topBarHeight = it.height }.background(hexColor(palette.background))
            .windowInsetsPadding(SafeTopBarInsets)) {
            // The connection words beside the disc; the disc says them to TalkBack.
            @Composable
            fun connectionLabel(modifier: Modifier) {
                val word = if (state.offline) "Offline" else "Live"
                val start = connection.indexOf(word, serverName.length)
                Text(
                    buildAnnotatedString {
                        append(connection)
                        if (start >= 0) addStyle(SpanStyle(color = hexColor(palette.text)), start, start + word.length)
                    },
                    color = hexColor(palette.muted), fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    modifier = modifier.clearAndSetSemantics { },
                )
            }
            if (flow) Row(
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = 12.dp, end = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                disc(connection)
                connectionLabel(Modifier.widthIn(max = 160.dp))
                searchField(Modifier.width(150.dp), 36.dp, "Search")
                pills(Modifier.weight(1f))
                inbox()
                if (zoom != 100) zoomBadge()
                settings()
            } else {
                Row(
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = 12.dp, end = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (searching) searchField(Modifier.weight(1f), 40.dp, "Search, or cl: / cx:")
                    else {
                        disc(connection)
                        Spacer(Modifier.width(6.dp))
                        connectionLabel(Modifier.weight(1f))
                    }
                    inbox()
                    if (!searching) {
                        IconButton(onClick = { searchOpened = true; focusSearch = true }) {
                            Icon(Icons.Default.Search, contentDescription = "Search")
                        }
                    }
                    if (zoom != 100) zoomBadge()
                    settings()
                }
                // The pills have a row of their own, so all four show in full on a narrow phone with two-digit counts.
                pills(Modifier.fillMaxWidth().padding(start = 8.dp, end = 4.dp))
            }
            val chips = activeFilterChips(state.filter)
            if (chips.isNotEmpty()) Row(
                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                chips.forEach { (key, name) ->
                    SessionChip(name, selected = true, icon = Icons.Default.Close, iconAfter = true, button = true,
                        description = "Remove filter: $name",
                        onClick = { viewModel.setFilter(removeFilter(state.filter, key)) })
                }
                SessionChip("Clear filters", selected = false, description = "Clear filters", button = true,
                    onClick = { viewModel.setFilter(Filter(query = state.filter.query)) })
            }
            HorizontalDivider(thickness = 1.dp, color = hexColor(palette.divider))
            OfflineBand(state.offline, animationsOff, offlineBandAge(state.lastUpdateMs, nowMs), !state.refreshing, viewModel::refresh)
        }
    }

    // As in ChatScreen, the keyboard comes in with imePadding below, which reads it in layout.
    Scaffold(
        contentWindowInsets = SafeContentInsetsNoIme,
        topBar = { if (!state.revoked) topBar() },
    ) { padding ->
        Box(
            modifier = Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding),
            contentAlignment = Alignment.TopCenter,
        ) {
            if (state.revoked) {
                Column(
                    modifier = Modifier.widthIn(max = 600.dp).fillMaxSize().padding(24.dp),
                    verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    Text(
                        if (serverName.isBlank()) "This phone was removed from ASB. Pair again." else "$serverName removed this phone.",
                        style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center,
                        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    )
                    Spacer(Modifier.height(8.dp))
                    Text("On the PC, open ASB Preferences > Phone to make a new pairing link.", fontSize = 11.sp,
                        color = hexColor(LocalPalette.current.muted), textAlign = TextAlign.Center)
                    Spacer(Modifier.height(24.dp))
                    Button(onClick = onPairAgain) { Text("Pair again") }
                }
            // Under a chat, the keyboard of the chat does not change the hidden list.
            } else Column(Modifier.then(if (flow) Modifier else Modifier.widthIn(max = 840.dp)).fillMaxSize()
                .then(if (covered) Modifier else Modifier.imePadding())) {
                if (flow) warnings.forEach { provider ->
                    ProviderWarning(provider) { dismissWarning(provider) }
                }
                PullToRefreshBox(
                    isRefreshing = state.refreshing,
                    state = pullState,
                    onRefresh = {
                        // The box hides its indicator only when isRefreshing changes; a refresh that fails or ends within one
                        // frame (or that does not start) never shows a change, so the indicator hides when refreshing is false.
                        viewModel.refresh()
                        scope.launch {
                            viewModel.state.first { !it.refreshing }
                            pullState.animateToHidden()
                        }
                    },
                    modifier = Modifier.fillMaxWidth().weight(1f).onGloballyPositioned {
                        listOrigin = it.positionInRoot()
                        listSize = it.size
                    }.pointerInput(Unit) {
                        // A two-finger pinch zooms the cards one level at a time. It takes the gesture in the
                        // Initial pass until all fingers are up, so the list does not scroll and no card opens.
                        awaitEachGesture {
                            awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                            var factor = 1f
                            var pinching = false
                            do {
                                val event = awaitPointerEvent(PointerEventPass.Initial)
                                if (event.changes.count { it.pressed } >= 2) pinching = true
                                if (pinching) {
                                    val (steps, rest) = pinchStep(factor, event.calculateZoom())
                                    factor = rest
                                    if (steps != 0) currentSetZoom(zoomStep(zoom, steps))
                                    event.changes.forEach { it.consume() }
                                }
                            } while (event.changes.any { it.pressed })
                        }
                    },
                ) {
                    // One rule: the pet, its letter, and its tint draw under all list content. This canvas is the first child of
                    // the box, so the list after it (card text, app glyphs, corner controls and marks, section headers) draws
                    // above. In the canvas, bottom to top: the message flights, the pet tint (the card background of a sender or
                    // receiver, as the cards have no fill), then the pet sprites and letter.
                    val messageColor = MaterialTheme.colorScheme.primary
                    Canvas(Modifier.matchParentSize().clipToBounds()) {
                        // Nothing flies most of the time: read no other state then, so a scroll does not redraw this canvas.
                        if (animationsOff || (flights.isEmpty() && petFlights.isEmpty())) return@Canvas
                        for (flight in flights) {
                            val start = endpoint(flight.message.from) ?: continue
                            val end = endpoint(flight.message.to) ?: continue
                            if (!start.outside || !end.outside) drawMessage(flight, frameNanos, start, end, messageColor, flow)
                        }
                        val visible = visibleRows.value.map { it.id }.toSet()
                        for (id in petFlights.flatMap { listOf(it.message.from, it.message.to) }.toSet()) {
                            val bounds = place(placedCards[id].takeIf { id in visible }) ?: continue
                            val alpha = petFlights.maxOfOrNull { flight ->
                                val index = when (id) { flight.message.from -> 0; flight.message.to -> 1; else -> -1 }
                                petTints(flight.plan, flight.elapsedMs(frameNanos))[index] ?: 0.0
                            }?.toFloat() ?: 0f
                            if (alpha > 0) drawRoundRect(messageColor.copy(alpha = .15f * alpha),
                                topLeft = bounds.topLeft, size = bounds.size,
                                cornerRadius = CornerRadius(3.dp.toPx()))
                        }
                        pets?.let { sprites ->
                            for (flight in petFlights) {
                                if (flight.message.from !in visible || flight.message.to !in visible) continue
                                val sender = petPoint(flight.message.from) ?: continue
                                val receiver = petPoint(flight.message.to) ?: continue
                                drawPetFlight(sprites, flight.pet, flight.scale, flight.plan, flight.elapsedMs(frameNanos), sender, receiver, messageColor)
                            }
                        }
                    }
                    key(listState) { if (flow) {
                        val divider = MaterialTheme.colorScheme.outline
                        if (rows.isEmpty()) emptyState(Modifier.fillMaxSize())
                        else if (listSize.height > 0) LazyRow(state = listState, modifier = Modifier.fillMaxSize()) {
                            itemsIndexed(packing.parts, key = { index, _ -> index }) { index, part ->
                                // Columns never scroll, so each column always shows its first card.
                                val columnState = rememberLazyListState()
                                KeepPositionOnChange(columnState, remember(part) { part.map { it.id } }, top = true)
                                val moves = rememberCardMoves(remember(part) { part.indices.associateBy { part[it].id } },
                                    state.filter, animationsOff)
                                // Columns share the visible width equally; a 1 dp divider in the palette color separates them.
                                LazyColumn(
                                    state = columnState,
                                    userScrollEnabled = false,
                                    verticalArrangement = Arrangement.spacedBy(packing.gap.dp),
                                    modifier = Modifier.fillParentMaxWidth(1f / packing.columns).fillParentMaxHeight()
                                        .drawBehind {
                                            if (index > 0) drawLine(divider, Offset.Zero, Offset(0f, size.height), 1.dp.toPx())
                                        }.cardLayer(moves),
                                ) {
                                    items(part, key = { it.id }) { row -> card(row, cardMotion(moves, row.id)) }
                                }
                            }
                        }
                    } else {
                        val moves = rememberCardMoves(rowIndexes, state.filter, animationsOff)
                        LazyColumn(state = listState, modifier = Modifier.fillMaxSize().cardLayer(moves),
                            verticalArrangement = Arrangement.spacedBy(rowGap.dp)) {
                            warnings.forEach { provider ->
                                item(key = "warning:${provider.id}") {
                                    ProviderWarning(provider) { dismissWarning(provider) }
                                }
                            }
                            if (rows.isEmpty()) item(key = "empty") { emptyState(Modifier.fillParentMaxSize()) }
                            itemsIndexed(rows, key = { _, row -> row.id }) { index, row ->
                                Column(cardMotion(moves, row.id)) {
                                    // The Pending rows sort first after the pins; a small header leads them (the pill has the count).
                                    if (pendingHeader(rows, index)) Text(PENDING_HEADER, fontSize = 11.sp,
                                        lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(LocalPalette.current.muted),
                                        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = if (index > 0) 12.dp else 4.dp,
                                            bottom = 4.dp).semantics { heading() })
                                    else if (index > 0 && rows[index - 1].pinned && !row.pinned) {
                                        HorizontalDivider(Modifier.padding(horizontal = 16.dp, vertical = 8.dp))
                                    }
                                    card(row, Modifier.padding(horizontal = 8.dp))
                                }
                            }
                            if (hiddenRows > 0) item(key = "show-more") {
                                Box(Modifier.fillMaxWidth().padding(vertical = 8.dp), contentAlignment = Alignment.Center) {
                                    TextButton(onClick = { shown += ROW_PAGE }) { Text("Show more (${showMoreCount(hiddenRows)})") }
                                }
                            }
                            item(key = "bottom-space") { Spacer(Modifier.height(16.dp)) }
                        }
                    } }
                }
            }
        }
    }
    val inspectorOpen = inspectorRow != null && !state.revoked
    // The panel with its last row and point; it stays for the 100 ms exit fade.
    var lastPanel by remember(covered) { mutableStateOf<Pair<Thread, Offset>?>(null) }
    val panel = if (inspectorOpen) inspectorRow to (inspector?.second ?: Offset.Zero)
        else lastPanel.takeUnless { animationsOff || state.revoked }
    SideEffect { lastPanel = panel }
    val panelFade = remember { Animatable(0f) }
    val panelScale = remember { Animatable(INSPECTOR_SCALE) }
    LaunchedEffect(inspectorOpen, animationsOff) {
        if (inspectorOpen) {
            launch { panelScale.animateTo(1f, EnterFade) }
            panelFade.animateTo(1f, EnterFade)
        } else {
            panelFade.animateTo(0f, ExitFade)
            panelScale.snapTo(INSPECTOR_SCALE)
            lastPanel = null
        }
    }
    val panelAlpha = { if (animationsOff) 1f else panelFade.value }
    // The pill shows 8 dp under the top bar, its band, and its chip row, so it never covers them. The SnackbarHost gives each
    // message a polite live region, so TalkBack reads it.
    val topBarDp = with(phoneDensity) { topBarHeight.toDp() }
    val pillModifier = Modifier.then(if (state.revoked || topBarHeight == 0) Modifier
        else Modifier.padding(top = topBarDp).consumeWindowInsets(SafeTopBarInsets))
    val pillToolbar = if (state.revoked || topBarHeight == 0) 56.dp else 52.dp
    // The scrim dims the list behind the inspector; a tap outside the panel closes it, as before.
    if (panel != null) {
        val scrim = MaterialTheme.colorScheme.scrim
        Box(Modifier.fillMaxSize().drawBehind { drawRect(scrim, alpha = .5f * panelAlpha()) })
    }
    // While the inspector is open, the same pill shows in a popup over the panel (for example an error); this one stays composed
    // and hidden, so its message still times out.
    AsbMessagePill(snackbar, pillToolbar, Modifier.align(Alignment.TopCenter).then(pillModifier)
        .then(if (inspectorOpen) Modifier.alpha(0f).clearAndSetSemantics { } else Modifier))
    if (showFilters && !state.revoked) FilterSheet(
        filter = state.filter,
        onChange = viewModel::setFilter,
        onDismiss = { showFilters = false },
    )
    // A new long press during the exit fade starts a new panel.
    if (panel != null) key(panel.first.id, panel.second) { SessionInspector(
        row = panel.first,
        showRequests = !opensPhoneChat(panel.first, state.sendText),
        point = panel.second,
        busy = panel.first.id in state.busyIds,
        error = state.actionErrors[panel.first.id],
        offline = state.offline,
        nowMs = nowMs,
        workingNowMs = workingNowMs,
        serverName = serverName,
        viewModel = viewModel,
        windowSize = IntSize(constraints.maxWidth, constraints.maxHeight),
        leaving = !inspectorOpen,
        animationsOff = animationsOff,
        fade = panelAlpha,
        scale = { if (animationsOff) 1f else panelScale.value },
        onOpen = { inspector = null; viewModel.action(panel.first.id, "open") },
        onDismiss = { inspector = null },
    ) }
    // Created after the inspector popup, so its window is above the panel; only while a message shows, so it takes no taps.
    if (inspectorOpen && snackbar.currentSnackbarData != null) Popup(
        popupPositionProvider = remember { TopLeftPosition },
        properties = PopupProperties(focusable = false),
    ) {
        Box(Modifier.width(maxWidth), contentAlignment = Alignment.TopCenter) {
            AsbMessagePill(snackbar, pillToolbar, pillModifier)
        }
    }
}

// The message pill popup covers the window from its top left corner, as the pill of the screen.
private val TopLeftPosition = object : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize,
    ): IntOffset = IntOffset.Zero
}

@Composable
internal fun rememberWorkingStep(animationsOff: Boolean, anyWorking: Boolean): () -> Int? {
    // One step for every Working sign and multi-agent line on screen: a timed step every 200 ms, not a frame at each vsync. It
    // runs only while this list is shown, the app is in view, and the phone is Live (an Offline row has no sign), and stays still
    // with Android animations off.
    var workingStep by remember { mutableIntStateOf(0) }
    val lifecycleOwner = LocalLifecycleOwner.current
    LaunchedEffect(lifecycleOwner, anyWorking, animationsOff) {
        if (anyWorking) lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            workingStep = 0
            if (!animationsOff) while (isActive) {
                delay(WORKING_PULSE_STEP_MS)
                workingStep = (workingStep + 1) % WORKING_STEPS
            }
        }
    }
    return { if (animationsOff) null else workingStep }
}

internal fun cornerStartAlpha(kind: String, settled: Boolean) = if (settled && kind != "question") 0f else 1f

internal data class StaticDelivery(val sender: String, val receiver: String, val until: Long)

internal data class DeliveryRoles(val sentTo: String = "", val receivedFrom: String = "") {
    val description = listOfNotNull(
        sentTo.takeIf { it.isNotEmpty() }?.let { "Sent a message to $it" },
        receivedFrom.takeIf { it.isNotEmpty() }?.let { "Got a message from $it" },
    ).joinToString(". ")
}

internal class DeliveryMotion {
    val lights = mutableStateOf(emptyList<MessageFlight>())
    val pets = mutableStateOf(emptyList<PetFlight>())
    val highlights = mutableStateOf(emptyMap<String, Long>())
    val static = mutableStateMapOf<Message, StaticDelivery>()

    fun roles(id: String): DeliveryRoles? {
        if (static.isEmpty()) return null
        val sent = static.mapNotNull { (message, item) -> item.receiver.takeIf { message.from == id } }.joinToString()
        val received = static.mapNotNull { (message, item) -> item.sender.takeIf { message.to == id } }.joinToString()
        return if (sent.isEmpty() && received.isEmpty()) null else DeliveryRoles(sent, received)
    }

    fun show(message: Message, now: Long, rows: Map<String, Thread>) {
        val until = now + 2000
        val sender = rows[message.from] ?: return
        val receiver = rows[message.to] ?: return
        static[message] = StaticDelivery(cardTitle(sender), cardTitle(receiver), until)
        highlights.value += mapOf(message.from to until, message.to to until)
    }

    fun stop(now: Long, rows: Map<String, Thread>) {
        val active = lights.value.map { it.message } + pets.value.map { it.message }
        active.forEach { show(it, now, rows) }
        lights.value = emptyList()
        pets.value = emptyList()
    }
}

/**
 * How the cards of one list take a change of its order. A card in [snapped] shows at its new place at once, for one layout.
 * A card in [raised] also stays over the sliding cards until they stop, with its height among the raised cards.
 */
internal class CardMoves(val snapped: Set<String>, val raised: Map<String, Float>)

/** The card motion for [places] (row ID to index). A change of [filter] and [still] (Android animations off) show at once. */
@Composable
internal fun rememberCardMoves(places: Map<String, Int>, filter: Filter, still: Boolean): CardMoves {
    var shown by remember { mutableStateOf(places to filter) }
    var raised by remember { mutableStateOf(emptyMap<String, Float>()) }
    val moves = remember(shown, raised, places, filter, still) {
        if (still || filter != shown.second) CardMoves(places.keys, emptyMap())
        else {
            val moved = movedRows(shown.first, places.keys)
            // A later mover is over an earlier one, which can slide now.
            val height = (raised.values.maxOrNull() ?: 0f) + 1f
            CardMoves(moved, raised + moved.associateWith { height })
        }
    }
    SideEffect {
        shown = places to filter
        raised = moves.raised
    }
    LaunchedEffect(places) {
        if (moves.raised.isEmpty()) return@LaunchedEffect
        // The spring of the cards over a longer way than any card slides, so it ends after them.
        Animatable(0f).animateTo(10_000f, spring(CARD_DAMPING, CARD_STIFFNESS, visibilityThreshold = 1f))
        raised = emptyMap()
    }
    return moves
}

// A snapped card drops the whole item modifier. A fade-only modifier retains the previous placement for a frame.
// A raised card clears what slides under it: the cards have no fill, so two texts would cross. With [cardLayer] this shows
// the screen background and the message lights and pets, which draw under the list.
internal fun LazyItemScope.cardMotion(moves: CardMoves, id: String): Modifier {
    val motion = if (id in moves.snapped) Modifier
        else Modifier.animateItem(fadeInSpec = null, placementSpec = CardPlacement, fadeOutSpec = null)
    val height = moves.raised[id] ?: return motion
    return motion.zIndex(height).drawBehind { drawRect(Color.Black, blendMode = BlendMode.Clear) }
}

/** The list draws in a layer of its own while a card is raised, so the card clears only other cards. */
internal fun Modifier.cardLayer(moves: CardMoves) =
    if (moves.raised.isEmpty()) this else graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)

private const val CARD_DAMPING = 1f
private const val CARD_STIFFNESS = 360f
private val CardPlacement = spring(CARD_DAMPING, CARD_STIFFNESS, visibilityThreshold = IntOffset.VisibilityThreshold)

/**
 * When the keys change, keep the list at the same row slot (or at its first item with [top]), as the desktop keeps
 * its scroll offset. A lazy list alone follows its first visible key, so rows that move above it go off screen.
 * [lead] is the number of items before the first row, so a warning that comes or goes does not shift the rows.
 * The request runs after the composition and before the next measure, so that measure uses the index.
 */
@Composable
private fun KeepPositionOnChange(state: LazyListState, keys: List<Any>, top: Boolean = false, lead: Int = 0) {
    val last = remember(state) { arrayOfNulls<List<Any>>(1) }
    val lastLead = remember(state) { intArrayOf(lead) }
    SideEffect {
        val previous = last[0]
        if (previous === keys) return@SideEffect
        last[0] = keys
        val oldLead = lastLead[0]
        lastLead[0] = lead
        if (!keepIndexOnChange(previous, keys, state.isScrollInProgress)) return@SideEffect
        if (top) {
            state.requestScrollToItem(0)
        } else {
            val first = state.firstVisibleItemIndex
            val offset = state.firstVisibleItemScrollOffset
            val keptIndex = keys.indexOf(previous?.getOrNull(first))
            val (index, keptOffset) = keptPosition(first, offset, oldLead, lead, keptIndex)
            state.requestScrollToItem(index, keptOffset)
        }
    }
}

@Composable
private fun SessionChip(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    /** The icon follows the label (a Remove filter chip); else an icon pill shows only its icon. */
    iconAfter: Boolean = false,
    description: String = label,
    /** A chip of the filter chip row acts and speaks as a button; a top bar pill is a toggle. */
    button: Boolean = false,
    /** The count after the last space of [label] shows in the dimmed muted color (the last known count while Offline); a selected pill keeps the label color, as on the PC. */
    dimCount: Boolean = false,
) {
    val palette = LocalPalette.current
    val content = if (selected) MaterialTheme.colorScheme.onSecondaryContainer else MaterialTheme.colorScheme.onSurfaceVariant
    val interaction = remember { MutableInteractionSource() }
    // Desktop pill: small and round, accent background when selected, 10 dp at each side so the four pills fit a
    // 384 dp phone with two-digit counts. The touch area is 48 dp high.
    Box(
        modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            // A button chip is one TalkBack node: its words, its role, and its click, set here over the clickable's own.
            .then(if (button) Modifier.clearAndSetSemantics {
                contentDescription = description
                role = Role.Button
                this.onClick { onClick(); true }
            }.clickable(interactionSource = interaction, indication = null, onClick = onClick)
            else Modifier.toggleable(value = selected, interactionSource = interaction, indication = null, role = Role.Checkbox,
                onValueChange = { onClick() }).semantics { contentDescription = description }),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            Modifier.heightIn(min = 30.dp).clip(CircleShape)
                .then(if (selected) Modifier.background(MaterialTheme.colorScheme.secondaryContainer)
                    else Modifier.border(1.dp, hexColor(controlOutline(palette)), CircleShape))
                .indication(interaction, ripple()).padding(horizontal = 10.dp).clearAndSetSemantics { },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (icon != null && !iconAfter) Icon(icon, contentDescription = null, tint = content, modifier = Modifier.size(14.dp))
            else Text(buildAnnotatedString {
                append(label)
                val count = label.lastIndexOf(' ') + 1
                if (dimCount && !selected && count > 0) addStyle(SpanStyle(color = hexColor(palette.muted).copy(alpha = OFFLINE_COUNT_ALPHA)), count, label.length)
            }, fontSize = 12.sp, color = content, maxLines = 1)
            if (icon != null && iconAfter) Icon(icon, contentDescription = null, tint = content, modifier = Modifier.size(14.dp))
        }
    }
}

/** The Offline band under the top bar: the age of the saved list, that alerts wait, and Retry (the disc Refresh). */
@Composable
internal fun OfflineBand(visible: Boolean, reduced: Boolean, age: String, canRetry: Boolean, onRetry: () -> Unit) {
    if (reduced) {
        if (visible) OfflineBandContent(age, canRetry, onRetry)
        return
    }
    AnimatedVisibility(visible,
        enter = fadeIn(EnterFade),
        exit = fadeOut(ExitFade)) {
        OfflineBandContent(age, canRetry, onRetry)
    }
}

@Composable
private fun OfflineBandContent(age: String, canRetry: Boolean, onRetry: () -> Unit) {
    val palette = LocalPalette.current
    Row(
        Modifier.fillMaxWidth().background(hexColor(mixColor(palette.background, palette.text, .06)))
            .padding(start = 16.dp, end = 4.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Row {
                // Only words that do not change with time are in the live region, so it speaks once when the band shows.
                Text("Offline", style = MaterialTheme.typography.bodyMedium, color = hexColor(palette.text),
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite; contentDescription = OFFLINE_BAND_LIVE })
                // The age is a plain node: TalkBack reads it on focus, not each minute.
                if (age.isNotEmpty()) Text(" · $age", style = MaterialTheme.typography.bodyMedium, color = hexColor(palette.text))
            }
            Text("No alerts until the PC answers.", fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                color = hexColor(palette.muted), modifier = Modifier.clearAndSetSemantics { })
        }
        TextButton(onClick = onRetry, enabled = canRetry) { Text("Retry") }
    }
}

@Composable
private fun ProviderWarning(provider: Provider, onDismiss: () -> Unit) {
    Surface(
        color = MaterialTheme.colorScheme.errorContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)
            .semantics { liveRegion = LiveRegionMode.Polite },
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(start = 16.dp, end = 4.dp)) {
            Text(
                "Warning: ${provider.message}",
                color = MaterialTheme.colorScheme.onErrorContainer,
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.weight(1f).padding(vertical = 12.dp),
            )
            IconButton(onClick = onDismiss) {
                Icon(Icons.Default.Close, "Dismiss warning from ${provider.label.ifEmpty { provider.id }}")
            }
        }
    }
}

/** The accessible words of the card mark [indicator]. */
internal fun indicatorMeaning(row: Thread, indicator: String): String = when (indicator) {
    "question" -> if (showsAction(row) || row.drawer && row.actionRequired) "Action required on the PC" else "Question needs attention"
    "alert" -> if (row.processEnded) "Process ended during a task, unread"
        else if (row.lastOutcome == "failed") "Failed task, unread" else "Usage limit stopped the task, unread"
    "dot" -> when {
        row.failedAttention -> if (row.processEnded) "Process ended during a task, unread" else "Failed task, unread"
        row.completionAttention -> "Completed task, unread"
        else -> "Unread"
    }
    "discard" -> "No dot when this task ends"
    "stop" -> "Task stopped"
    else -> ""
}

// Glyphs follow the card font scale directly: Android converts 24 sp to only 36 dp at 200%.
@Composable
internal fun cardDp(value: Float): Dp = (value * LocalDensity.current.fontScale).dp

@Composable
internal fun SessionCard(
    row: Thread, comfortable: Boolean, showBackground: Boolean, drawerView: Boolean, busy: Boolean, opening: Boolean, confirmed: Boolean,
    nowMs: Long, messageLit: Boolean, onMarkPlaced: (LayoutCoordinates) -> Unit, sendText: Boolean?, onChat: () -> Unit,
    onActions: (Offset) -> Unit, onCorner: (String) -> Unit, onCardPlaced: (LayoutCoordinates) -> Unit, workingStep: () -> Int?,
    modifier: Modifier = Modifier,
    /** The time a Working duration counts to (see [workingClockMs]); [nowMs] while Live. */
    workingNowMs: Long = nowMs,
    /** While Offline a Working row has no pulse dot, and its Working word has the caption tone. */
    offline: Boolean = false,
    /** The folder path that the search matched, shown instead of the project name (see [pathMatch]). */
    folder: String = "",
    roles: DeliveryRoles? = null,
) {
    val palette = LocalPalette.current
    val interaction = remember { MutableInteractionSource() }
    val pressed by interaction.collectIsPressedAsState()
    // With no touch point (for example, TalkBack), the inspector opens at the card center.
    val coordinates = remember { mutableStateOf<LayoutCoordinates?>(null) }
    val press = remember { mutableStateOf<Offset?>(null) }
    LaunchedEffect(interaction) {
        interaction.interactions.collect {
            if (it is PressInteraction.Press) press.value = it.pressPosition
            if (it is PressInteraction.Cancel) press.value = null
        }
    }
    fun openInspector() {
        coordinates.value?.takeIf { it.isAttached }?.let { placed ->
            onActions(placed.localToWindow(press.value ?: Offset(placed.size.width / 2f, placed.size.height / 2f)))
        }
        press.value = null
    }
    val chat = chatOffered(row, sendText)
    val message = messageOffered(row, sendText)
    val tones = cardTones(palette, row, comfortable, drawerView, pressed, nowMs, offline)
    val left = limitLeft(row, nowMs)
    val limited = left > 0
    val countdown = if (limited) limitText(left) else ""
    val indicator = cardIndicator(row, drawerView, nowMs)
    val state = cardStateLabel(row)
    val stateWeight = if (indicator == "question") MaterialTheme.typography.labelMediumEmphasized.fontWeight else null
    val working = if (row.state == "working") workingDuration(row.workingSinceMs, workingNowMs) else ""
    val viewOnly = isViewOnly(row)
    val (whereGlyph, where) = rowWhere(row)
    val drawerTime = drawerFlagText(row, nowMs)
    val cardName = cardTitle(row)
    val workingSign = row.state == "working" && !limited && !offline
    val threaded = workingSign && row.multiAgentModeIsOn
    val description = listOf(
        cardName, folder.ifEmpty { row.projectName }, state,
        // As the board tooltip: an Unknown row says why, for example that its machine is not reachable.
        if (row.state == "unknown") row.reason else "",
        backgroundSentence(row, showBackground),
        if (threaded) "Multi-agent mode is on" else "",
        if (limited) "Usage limit. Resets in ${spokenLimit(left)}" else working.ifEmpty { idleAge(row.updatedAtMs, nowMs) },
        indicatorMeaning(row, indicator),
        muteFlagText(row, nowMs),
        if (row.pinned) "Pinned" else "",
        if (drawerActive(row, nowMs)) "In the drawer" else "",
        drawerTime,
        row.sourceLabel.ifEmpty { row.providerLabel },
        if (!row.canOpen && !viewOnly) "No direct link" else "",
        // As the board label: On homeLP. CLI session. View only.
        if (row.remote) "On ${row.machineName.ifEmpty { "another machine" }}" else "",
        if (row.surface == "cli" || row.inTerminal) "CLI session" else "",
        if (viewOnly) "View only" else "",
        if (opening) "Opening" else "",
    ).filter { it.isNotBlank() }.joinToString(". ") { it.removeSuffix(".") }
    val title = if (opening) "Opening…" else cardName
    val muted = muteActive(row, nowMs)
    val muteText = muteFlagText(row, nowMs)
    val density = LocalDensity.current
    val fontScale = density.fontScale
    val card = modifier.fillMaxWidth().onPlaced { coordinates.value = it; onCardPlaced(it) }
        .heightIn(min = (if (comfortable) comfortableCardHeight(fontScale) else compactRowHeight(fontScale)).dp)
        .then(if (roles == null) Modifier else Modifier.semantics { stateDescription = roles.description })
        .combinedClickable(
            interactionSource = interaction,
            indication = remember(palette.highlight) { HighlightIndication(hexColor(palette.highlight)) },
            enabled = !busy,
            role = Role.Button,
            onClickLabel = when {
                chat -> "Open chat"
                message -> "Message"
                else -> "Open session menu"
            },
            onLongClickLabel = "Open session inspector",
            onLongClick = ::openInspector,
            onClick = {
                if (opensPhoneChat(row, sendText)) { press.value = null; onChat() }
                else openInspector()
            },
        )
    val mark: @Composable () -> Unit = {
        ProviderMark(row, limited, messageLit, palette, Modifier.onPlaced(onMarkPlaced),
            quiet = tones.caption == palette.quietCaption, roles = roles)
    }
    if (!comfortable) Row(
        modifier = card.semantics(mergeDescendants = true) { contentDescription = description }.padding(horizontal = 5.dp),
        horizontalArrangement = Arrangement.spacedBy(cardDp(6f)),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(Modifier.clearAndSetSemantics { }) { mark() }
        Text(title, fontSize = 13.sp, lineHeight = 16.sp, color = hexColor(tones.title), maxLines = 1,
            overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f).clearAndSetSemantics { })
        if (drawerActive(row, nowMs)) DrawerGlyph(hexColor(tones.caption), hexColor(palette.background))
        if (muted) MutedGlyph(tones.caption)
        // The card description says the mark's meaning, so the glyph text is not read after it.
        if (indicator.isNotEmpty()) Box(Modifier.clearAndSetSemantics { }) {
            IndicatorMark(indicator, palette, compactMarkStyle(row, palette, drawerView, nowMs), limit = alertIsLimit(row))
        } else if (row.pinned) {
            Icon(PinIcon, contentDescription = null, tint = hexColor(tones.caption), modifier = Modifier.size(cardDp(12f)))
        }
        if (limited) LimitClock(tones.state)
        if (workingSign) WorkingDot(tones.state, workingStep)
        val compactState = compactStateText(row, if (limited) nowMs else workingNowMs)
        Text(buildAnnotatedString {
            append(compactState)
            if (!limited && compactState.length > state.length) {
                addStyle(SpanStyle(color = hexColor(tones.caption)), state.length, compactState.length)
            }
        },
            fontSize = 11.sp, lineHeight = 14.sp, color = hexColor(tones.state), fontWeight = stateWeight, maxLines = 1,
            modifier = Modifier.clearAndSetSemantics { })
        BackgroundCounts(row, tones.caption, comfortable = false, shown = showBackground)
        if (where.isNotEmpty()) Text("· $where", fontSize = 11.sp, lineHeight = 14.sp, color = hexColor(tones.caption), maxLines = 1,
            overflow = TextOverflow.Ellipsis, modifier = Modifier.widthIn(max = with(density) { 66.sp.toDp() }).clearAndSetSemantics { })
    } else Box(card.semantics { contentDescription = description }) {
        val slots = cornerSlots(cornerControls(row, drawerView, confirmed, nowMs))
        // The title and folder lines end before the corner controls; the column has 8 dp of its own.
        val slotWidth = cornerSlotWidth(fontScale).dp
        val reserve = (cornerReserve(slots, fontScale) - 8).coerceAtLeast(0f).dp
        Box(Modifier.fillMaxWidth().align(Alignment.CenterStart)) {
            Column(
                modifier = Modifier.fillMaxWidth()
                    .padding(start = 8.dp, end = 8.dp, top = COMFORTABLE_PADDING.dp, bottom = COMFORTABLE_PADDING.dp),
                verticalArrangement = Arrangement.spacedBy(COMFORTABLE_SPACING.dp),
            ) {
                Row(Modifier.padding(end = reserve).clearAndSetSemantics { }, horizontalArrangement = Arrangement.spacedBy(cardDp(7f)),
                    verticalAlignment = Alignment.CenterVertically) {
                    mark()
                    Text(folder.ifEmpty { row.projectName.ifEmpty { "No project" } }, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                        color = hexColor(tones.caption), maxLines = 1,
                        overflow = if (folder.isEmpty()) TextOverflow.Ellipsis else TextOverflow.MiddleEllipsis,
                        modifier = Modifier.weight(1f, fill = false))
                }
                CardTitle(title, hexColor(tones.title), reserve, Modifier.padding(start = cardDp(21f)).clearAndSetSemantics { })
                Row(Modifier.padding(start = cardDp(21f)).clearAndSetSemantics { }, horizontalArrangement = Arrangement.spacedBy(cardDp(6f)),
                    verticalAlignment = Alignment.CenterVertically) {
                    // The left part takes only the width that the where part and the age leave, so the age ends at the same x on
                    // every card; the mute text ellipsizes in what is left.
                    Row(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(cardDp(6f)),
                        verticalAlignment = Alignment.CenterVertically) {
                        if (limited) LimitClock(tones.state)
                        if (workingSign) WorkingDot(tones.state, workingStep)
                        Text(if (limited) "Resets in $countdown" else state, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                            color = hexColor(tones.state), fontWeight = stateWeight, maxLines = 1)
                        // Always already has the drawer button in the corner.
                        if (drawerTime.isNotEmpty()) {
                            DrawerGlyph(hexColor(tones.caption), hexColor(palette.background))
                            Text(drawerTime, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(tones.caption), maxLines = 1)
                        }
                        // As the board asb-mute-glyph, with the end of the mute beside the bell: Muted until 22:41, or Muted.
                        if (muted) {
                            MutedGlyph(tones.caption)
                            Text(muteText, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(tones.caption),
                                maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                        }
                        BackgroundCounts(row, tones.caption, comfortable = true, shown = showBackground)
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.End),
                        verticalAlignment = Alignment.CenterVertically) {
                        if (whereGlyph != null) Icon(painterResource(whereGlyph), contentDescription = null, tint = hexColor(tones.caption),
                            modifier = Modifier.size(cardDp(11f)))
                        // About 12 characters of the 11 sp caption; the machine name ellipsizes before the age.
                        if (where.isNotEmpty()) Text(if (limited) where else "$where ·", fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(tones.caption),
                            maxLines = 1, overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.widthIn(max = with(density) { 80.sp.toDp() }))
                        // While the countdown runs, the bottom line has one phrase at the left and no age at the right.
                        if (!limited) Text(working.ifEmpty { idleAge(row.updatedAtMs, nowMs) }, fontSize = 11.sp,
                            lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(tones.caption), maxLines = 1, overflow = TextOverflow.Ellipsis,
                            textAlign = TextAlign.End)
                    }
                }
            }
            if (threaded) {
                val captionLine = with(density) { CAPTION_LINE_HEIGHT.sp.toDp() }
                val icon = cardDp(PROVIDER_MARK_SIZE.toFloat())
                MultiAgentThread(tones.caption, tones.state, workingStep, Modifier.matchParentSize()
                    .padding(start = 8.dp + icon / 2 - .5.dp, top = COMFORTABLE_PADDING.dp + maxOf(icon, captionLine) + cardDp(4f),
                        bottom = COMFORTABLE_PADDING.dp + captionLine / 2)
                    .wrapContentWidth(Alignment.Start))
            }
        }
        // A mark that comes in on a card that is on screen fades in; the marks of a card that scrolls in show at once.
        val settled = remember { booleanArrayOf(false) }
        SideEffect { settled[0] = true }
        // Each slot is at least 48 dp inside the card; the read and pin slots keep their places, as on the desktop.
        slots.forEachIndexed { index, control ->
            if (control != null) key(control.kind) {
                val fade = remember { Animatable(cornerStartAlpha(control.kind, settled[0])) }
                LaunchedEffect(Unit) { if (fade.value < 1f) fade.animateTo(1f, EnterFade) }
                Box(Modifier.align(Alignment.TopEnd).offset(x = slotWidth - cornerSlotEnd(slots, index, fontScale).dp)
                    .size(slotWidth).graphicsLayer { alpha = fade.value }) {
                    CornerButton(control, cornerDescription(row, control), alertIsLimit(row), busy, palette, onCorner)
                }
            }
        }
    }
}

/**
 * The Comfortable title, as the board CardTitle: line 1 keeps the corner [reserve] and breaks at a word; line 2 has the full
 * width, so it ends at the right edge of the age, with an ellipsis. A one-line title is one line.
 */
@Composable
private fun CardTitle(title: String, color: Color, reserve: Dp, modifier: Modifier) = BoxWithConstraints(modifier) {
    val style = LocalTextStyle.current.merge(TextStyle(fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp))
    val measurer = rememberTextMeasurer()
    val first = with(LocalDensity.current) { (constraints.maxWidth - reserve.roundToPx()).coerceAtLeast(1) }
    val layout = remember(title, style, first) { measurer.measure(title, style, constraints = Constraints(maxWidth = first)) }
    val (line1, line2) = titleLines(title, if (layout.lineCount > 1) layout.getLineEnd(0) else title.length)
    Column {
        Text(line1, style = style, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(end = reserve))
        if (line2.isNotEmpty()) Text(line2, style = style, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun BoxScope.DeliveryMark(roles: DeliveryRoles) {
    val color = MaterialTheme.colorScheme.primary
    Canvas(Modifier.matchParentSize()) {
        fun arrow(x: Float, direction: Float) {
            val y = center.y + direction * size.height * .36f
            val tip = Offset(x, y)
            val stroke = size.width * .11f
            drawLine(color, Offset(x, size.height - y), tip, stroke, StrokeCap.Round)
            for (side in listOf(-1, 1)) drawLine(color, tip, tip + Offset(side * size.width * .18f,
                -direction * size.height * .2f), stroke, StrokeCap.Round)
        }
        val both = roles.sentTo.isNotEmpty() && roles.receivedFrom.isNotEmpty()
        if (roles.sentTo.isNotEmpty()) arrow(if (both) size.width * .25f else center.x, -1f)
        if (roles.receivedFrom.isNotEmpty()) arrow(if (both) size.width * .75f else center.x, 1f)
    }
}

@Composable
internal fun ProviderMark(
    row: Thread, limited: Boolean, messageLit: Boolean, palette: Palette, modifier: Modifier, dot: Boolean = true,
    quiet: Boolean = false, roles: DeliveryRoles? = null,
) {
    val marker = remember(row.sourceColor, row.sourceCount, row.sourceShowMarker, palette) {
        if (!row.sourceShowMarker || row.sourceCount <= 1 || !row.sourceColor.matches(Regex("#[0-9a-fA-F]{6}"))) ""
        else displaySourceColor(row.sourceColor.lowercase(), listOf(palette.background, palette.highlight))
    }
    Box(modifier.size(cardDp(PROVIDER_MARK_SIZE.toFloat()))) {
        // A static delivery takes the mark's place for its 2000 ms, so no text moves and no fill hides the card color.
        if (roles != null) {
            DeliveryMark(roles)
            return@Box
        }
        Icon(
            painterResource(providerIcon(row.provider)),
            contentDescription = null,
            tint = providerMarkTint(palette, limited, messageLit, quiet),
            modifier = Modifier.fillMaxSize(),
        )
        // The Soft dot: a 6 dp fill with a 1 dp background rim at the lower left of the mark.
        if (dot && marker.isNotEmpty()) Box(
            Modifier.align(Alignment.BottomStart).size(cardDp(8f)).background(hexColor(palette.background), CircleShape)
                .padding(cardDp(1f)).background(hexColor(marker), CircleShape),
        )
    }
}

// Each kind of running background work: its 11 dp glyph and count in the caption tone, as the where glyph.
// The line already gives 6 dp after the state; the padding makes up the rest of the state gap.
@Composable
private fun BackgroundCounts(row: Thread, color: String, comfortable: Boolean, shown: Boolean) {
    val counts = backgroundCounts(row, shown)
    if (counts.isEmpty()) return
    val (state, kinds, glyph) = backgroundGaps(comfortable)
    Row(Modifier.padding(start = cardDp((state - 6).toFloat())).clearAndSetSemantics { }, horizontalArrangement = Arrangement.spacedBy(cardDp(kinds.toFloat())),
        verticalAlignment = Alignment.CenterVertically) {
        for ((icon, count) in counts) Row(horizontalArrangement = Arrangement.spacedBy(cardDp(glyph.toFloat())),
            verticalAlignment = Alignment.CenterVertically) {
            Icon(painterResource(icon), contentDescription = null, tint = hexColor(color), modifier = Modifier.size(cardDp(11f)))
            Text("$count", fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = hexColor(color), maxLines = 1)
        }
    }
}

@Composable
private fun LimitClock(color: String) = Icon(painterResource(R.drawable.ic_schedule), contentDescription = null,
    tint = hexColor(color), modifier = Modifier.size(cardDp(LIMIT_CLOCK_SIZE.toFloat())))

@Composable
internal fun MutedGlyph(color: String) = Icon(painterResource(R.drawable.ic_muted), contentDescription = null,
    tint = hexColor(color), modifier = Modifier.size(cardDp(12f)))

// The usage limit corner mark: the accent disc of "!" with a clock in the background color.
@Composable
private fun LimitDisc(disc: Float, clock: Float, palette: Palette) = Box(
    Modifier.size(cardDp(disc)).background(hexColor(palette.accent), CircleShape), contentAlignment = Alignment.Center,
) {
    Icon(painterResource(R.drawable.ic_schedule), contentDescription = null, tint = hexColor(palette.background),
        modifier = Modifier.size(cardDp(clock)))
}

// The Working sign: a 6 dp dot in the Working color. The alpha is read in the layer, so a pulse frame only redraws the dot.
@Composable
private fun WorkingDot(color: String, step: () -> Int?) = Box(
    Modifier.size(cardDp(6f)).testTag("working-dot").graphicsLayer { alpha = workingSignAlpha(step()) }.background(hexColor(color), CircleShape),
)

// The multi-agent line under the app icon. The step is read in the draw of its own layer, so a step redraws only the line.
@Composable
private fun MultiAgentThread(caption: String, working: String, step: () -> Int?, modifier: Modifier) {
    val line = hexColor(caption).copy(alpha = .3f)
    val light = hexColor(working)
    Spacer(modifier.width(1.dp).testTag("multi-agent-thread").graphicsLayer().drawBehind {
        val now = step()
        if (now == null) return@drawBehind drawRect(light.copy(alpha = .5f))
        drawRect(line)
        val (top, bottom) = threadLight(now, size.height)
        val clear = light.copy(alpha = 0f)
        drawRect(Brush.verticalGradient(listOf(clear, light, clear), startY = top, endY = bottom))
    })
}

@Composable
private fun IndicatorMark(indicator: String, palette: Palette, style: CompactMarkStyle? = null, limit: Boolean = false) {
    when (indicator) {
        "question", "alert" -> if (style != null) {
            val glyph = if (indicator == "alert") "!" else "?"
            // A usage limit stop has a clock, so "!" means only a failure.
            if (indicator == "alert" && limit) {
                if (style.discSize > 0) LimitDisc(style.discSize.toFloat(), (style.discSize - 2).toFloat(), palette) else LimitClock(style.color)
            } else if (style.discSize > 0) InkCenteredGlyph(glyph, hexColor(style.color), style.fontSize.sp, style.fontSize.sp,
                Modifier.size(cardDp(style.discSize.toFloat())).background(hexColor(palette.accent), CircleShape))
            else Text(glyph, color = hexColor(style.color), fontSize = style.fontSize.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                fontWeight = FontWeight.ExtraBold, textAlign = TextAlign.Center)
        }
        "dot" -> Box(Modifier.size(cardDp(7f)).background(hexColor(palette.accent), CircleShape))
        "discard" -> Box(Modifier.size(cardDp(9f)).border(cardDp(1.5f), hexColor(palette.quietCaption), CircleShape))
        "stop" -> Box(Modifier.size(cardDp(7f)).background(hexColor(palette.quietCaption), RoundedCornerShape(cardDp(1f))))
    }
}

// A ? or ! placed so that its ink, not its line box, is centered in the box of the modifier, at a whole pixel.
// The ink is the glyph outline from a Paint with the typeface and size of the Text (ExtraBold is weight 800).
@Composable
private fun InkCenteredGlyph(glyph: String, color: Color, fontSize: TextUnit, lineHeight: TextUnit, modifier: Modifier) {
    val textSize = with(LocalDensity.current) { fontSize.toPx() }
    val ink = remember(glyph, textSize) {
        val paint = Paint().apply {
            typeface = Typeface.create(Typeface.DEFAULT, 800, false)
            isAntiAlias = true
            this.textSize = textSize
        }
        val bounds = RectF()
        Path().also { paint.getTextPath(glyph, 0, glyph.length, 0f, 0f, it) }.computeBounds(bounds, true)
        if (bounds.isEmpty) Rect().also { paint.getTextBounds(glyph, 0, glyph.length, it) }.let { bounds.set(it) }
        bounds.takeUnless { it.isEmpty }
    }
    val result = remember { arrayOfNulls<TextLayoutResult>(1) }
    Layout({
        Text(glyph, color = color, fontSize = fontSize, lineHeight = lineHeight, fontWeight = FontWeight.ExtraBold,
            onTextLayout = { result[0] = it })
    }, modifier) { measurables, constraints ->
        val text = measurables.single().measure(Constraints())
        layout(constraints.maxWidth, constraints.maxHeight) {
            val layout = result[0]
            val (x, y) = if (ink == null || layout == null) {
                plainCenteredPlace(constraints.maxWidth - text.width) to plainCenteredPlace(constraints.maxHeight - text.height)
            } else {
                // The Paint bounds are relative to the pen start on the baseline.
                val left = layout.getLineLeft(0)
                val baseline = layout.firstBaseline
                inkCenteredPlace(constraints.maxWidth, constraints.maxHeight, text.width, text.height,
                    left + ink.left, baseline + ink.top, left + ink.right, baseline + ink.bottom)
            }
            text.place(x, y)
        }
    }
}

@Composable
private fun CornerButton(
    control: CornerControl, description: String, limit: Boolean, busy: Boolean, palette: Palette, onCorner: (String) -> Unit,
) {
    // The circle and its top inset scale with the card; the touch area is the whole slot. The glyph has no
    // semantics of its own, so TalkBack reads the meaning once and not the "?" or "!" after it.
    val interaction = remember { MutableInteractionSource() }
    Box(
        Modifier.fillMaxSize()
            .then(if (control.action == null) Modifier.semantics { contentDescription = description }
            else Modifier.clickable(
                interactionSource = interaction,
                indication = null,
                enabled = !busy,
                role = Role.Button,
                onClickLabel = control.label,
            ) { onCorner(control.action) }.semantics {
                contentDescription = description
                if (busy) stateDescription = "Busy"
            }),
        contentAlignment = Alignment.TopCenter,
    ) {
        // The circle has the press highlight of the card, and it is dim while an action of the row runs.
        CornerGlyph(control, limit, palette, Modifier.padding(top = cardDp(2f)).testTag("corner-circle").clearAndSetSemantics { }
            .alpha(if (busy && control.action != null) .5f else 1f).clip(CircleShape)
            .indication(interaction, remember(palette.highlight) { HighlightIndication(hexColor(palette.highlight)) }))
    }
}

/** The corner mark of [control] in its 24 dp circle, the same drawing on the card and in the Settings legend. */
@Composable
internal fun CornerGlyph(control: CornerControl, limit: Boolean, palette: Palette, modifier: Modifier = Modifier) {
    // One chrome for every corner control: a 24 dp circle in the text color at 8 percent.
    val background = hexColor(palette.text).copy(alpha = .08f)
    Box(modifier.size(cardDp(24f)).background(background, CircleShape), contentAlignment = Alignment.Center) {
        when (control.kind) {
            "confirmed" -> Icon(Icons.Default.Check, contentDescription = null, tint = hexColor(palette.success),
                modifier = Modifier.size(cardDp(12f)))
            "pin" -> Icon(PinIcon, contentDescription = null, tint = hexColor(palette.quietCaption), modifier = Modifier.size(cardDp(12f)))
            // An unread ? or ! is a 16 dp accent disc with the glyph in the background color. A usage limit stop has a
            // clock in the disc, so "!" means only a failure (the PC shows "!" for both).
            "alert" -> if (limit) LimitDisc(16f, 12f, palette)
            else InkCenteredGlyph("!", hexColor(palette.background), 11.sp, 11.sp,
                Modifier.size(cardDp(16f)).background(hexColor(palette.accent), CircleShape))
            // A read permission wait is a bare quiet glyph.
            "question" -> if (control.action != null) InkCenteredGlyph(
                "?", hexColor(palette.background), 11.sp, 11.sp,
                Modifier.size(cardDp(16f)).background(hexColor(palette.accent), CircleShape),
            ) else InkCenteredGlyph("?", hexColor(palette.quietCaption), 11.sp, 14.sp, Modifier.size(cardDp(24f)))
            "drawer" -> DrawerGlyph(hexColor(palette.accent), hexColor(palette.background))
            else -> IndicatorMark(control.kind, palette)
        }
    }
}

// The filled drawer glyph of set_palette: a 9x5 dp rounded box with a 3x1 dp handle in the background color.
@Composable
private fun DrawerGlyph(color: Color, handle: Color) {
    val radius = cardDp(2f)
    val handleWidth = cardDp(3f)
    val handleHeight = cardDp(1f)
    Canvas(Modifier.size(cardDp(9f), cardDp(5f))) {
        val handleSize = Size(handleWidth.toPx(), handleHeight.toPx())
        drawRoundRect(color, cornerRadius = CornerRadius(radius.toPx()))
        drawRect(handle, topLeft = Offset((size.width - handleSize.width) / 2, (size.height - handleSize.height) / 2),
            size = handleSize)
    }
}

// The pressed highlight: the palette highlight behind the card, rounded 3 dp, fading in and out in 100 ms.
private class HighlightIndication(private val color: Color) : IndicationNodeFactory {
    override fun create(interactionSource: InteractionSource): DelegatableNode = HighlightNode(interactionSource, color)
    override fun equals(other: Any?) = other is HighlightIndication && other.color == color
    override fun hashCode() = color.hashCode()
}

private class HighlightNode(private val source: InteractionSource, private val color: Color) :
    Modifier.Node(), DrawModifierNode {
    private val alpha = Animatable(0f)

    override fun onAttach() {
        coroutineScope.launch {
            val presses = mutableSetOf<PressInteraction.Press>()
            source.interactions.collect { interaction ->
                when (interaction) {
                    is PressInteraction.Press -> presses += interaction
                    is PressInteraction.Release -> presses -= interaction.press
                    is PressInteraction.Cancel -> presses -= interaction.press
                }
                val target = if (presses.isEmpty()) 0f else 1f
                launch { alpha.animateTo(target, tween(100)) }
            }
        }
    }

    override fun ContentDrawScope.draw() {
        if (alpha.value > 0f) drawRoundRect(color.copy(alpha = color.alpha * alpha.value),
            cornerRadius = CornerRadius(3.dp.toPx()))
        drawContent()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FilterSheet(filter: Filter, onChange: (Filter) -> Unit, onDismiss: () -> Unit) {
    val sheetState = rememberBottomSheetState(
        initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded),
    )
    val scope = rememberCoroutineScope()
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = sheetState) {
        Column(
            modifier = Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp)
                .padding(bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text("Filters", style = MaterialTheme.typography.headlineSmall)
            Spacer(Modifier.height(8.dp))
            Text("App", style = MaterialTheme.typography.titleMedium)
            APP_FILTERS.forEach { (app, label) ->
                Row(
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                        .selectable(selected = filter.app == app, role = Role.RadioButton,
                            onClick = { onChange(filter.copy(app = app)) }),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    RadioButton(selected = filter.app == app, onClick = null)
                    Text(label, style = MaterialTheme.typography.bodyLarge)
                }
            }
            Spacer(Modifier.height(8.dp))
            Text("States", style = MaterialTheme.typography.titleMedium)
            STATES.forEach { state ->
                FilterCheckbox(stateLabel(state), state in filter.states) { checked ->
                    onChange(filter.copy(states = if (checked) filter.states + state else filter.states - state))
                }
            }
            Spacer(Modifier.height(8.dp))
            FilterCheckbox("Include archived", filter.archived) { onChange(filter.copy(archived = it)) }
            // As a swipe down: the sheet slides away. A drag that keeps the sheet open cancels it.
            Button(onClick = { scope.launch { sheetState.hide(); onDismiss() } }, modifier = Modifier.fillMaxWidth()) { Text("Done") }
        }
    }
}

@Composable
private fun FilterCheckbox(label: String, checked: Boolean, onChecked: (Boolean) -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
            .toggleable(value = checked, role = Role.Checkbox, onValueChange = onChecked),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Checkbox(checked = checked, onCheckedChange = null)
        Text(label, style = MaterialTheme.typography.bodyLarge)
    }
}

// The inspector shadow needs room inside the popup window; the panel keeps 16 dp from the safe area edges.
private val INSPECTOR_SHADOW_ROOM = 8.dp
private val INSPECTOR_MARGIN = 16.dp
private const val INSPECTOR_SCALE = .94f

/**
 * The inspector is a focusable popup at the touch point. A dismissal returns from Mute or closes the main page.
 * Actions keep the inspector open on the current row. It comes in with [fade] and [scale] from the touch point; while
 * [leaving] it only fades, and the list has the touches and the focus.
 */
@Composable
private fun SessionInspector(
    row: Thread, showRequests: Boolean, point: Offset, busy: Boolean, error: String?, offline: Boolean, nowMs: Long, workingNowMs: Long,
    serverName: String, viewModel: SessionsViewModel,
    windowSize: IntSize, leaving: Boolean, animationsOff: Boolean, fade: () -> Float, scale: () -> Float, onOpen: () -> Unit,
    onDismiss: () -> Unit,
) {
    val density = LocalDensity.current
    val context = LocalContext.current
    val direction = LocalLayoutDirection.current
    val insets = WindowInsets.safeDrawing
    val margin = with(density) { (INSPECTOR_MARGIN - INSPECTOR_SHADOW_ROOM).roundToPx() }
    val room = with(density) { INSPECTOR_SHADOW_ROOM.roundToPx() }
    val safe = IntRect(
        insets.getLeft(density, direction) + margin, insets.getTop(density) + margin,
        windowSize.width - insets.getRight(density, direction) - margin, windowSize.height - insets.getBottom(density) - margin,
    )
    // A phone window is filled to its 16 dp margins, the inset of the card text, so no list text shows beside the panel.
    val width = with(density) {
        if (windowSize.width.toDp() < 600.dp) maxOf(0, safe.width - 2 * room).toDp() else 300.dp
    }
    val maxHeight = with(density) { maxOf(0, safe.height - 2 * room).toDp() }
    // A change keeps its chosen state while its action and the board refresh after it are pending.
    val chosen = remember(row.id) { mutableStateMapOf<String, Boolean>() }
    // A control is disabled while its action runs, so it gets the focus back after.
    val focusers = remember(row.id) { mutableMapOf<String, FocusRequester>() }
    var focused by remember(row.id) { mutableStateOf<String?>(null) }
    var refocus by remember(row.id) { mutableStateOf<String?>(null) }
    var timePage by remember(row.id) { mutableStateOf<String?>(null) }
    // Only a change of page fades: the first page comes in with the panel.
    var pageChanged by remember(row.id) { mutableStateOf(false) }
    val pageFade = remember(timePage) { Animatable(if (pageChanged || timePage != null) 0f else 1f) }
    LaunchedEffect(pageFade) { if (pageFade.value < 1f) pageFade.animateTo(1f, EnterFade) }
    SideEffect { if (timePage != null) pageChanged = true }
    val page = Modifier.graphicsLayer { alpha = if (animationsOff) 1f else pageFade.value }
    val inspectorScroll = rememberScrollState()
    fun closeTimePage() { refocus = timePage; timePage = null }
    fun focusable(key: String) = Modifier.focusRequester(focusers.getOrPut(key) { FocusRequester() })
        .onFocusChanged { if (it.isFocused) focused = key else if (focused == key) focused = null }
    fun started(key: String): Boolean {
        val pending = row.id in viewModel.state.value.busyIds
        if (pending && focused == key) refocus = key
        return pending
    }
    var kept by remember(row.id, showRequests) { mutableStateOf<PhoneQuestion?>(null) }
    val questionCard = keptQuestion(kept, row.question)
    SideEffect { if (showRequests) row.question?.let { kept = it } }
    var keptRequest by remember(row.id, showRequests) { mutableStateOf<PhoneApproval?>(null) }
    val approvalCard = keptApproval(keptRequest, row.approval)
    SideEffect { if (showRequests) row.approval?.let { keptRequest = it } }
    // Keep request drafts while a time page replaces the main inspector content.
    val questionDraft = remember(row.id, questionCard.question?.requestId) {
        questionCard.question?.let { mutableStateOf(QuestionCard(it)) }
    }
    val approvalDraft = remember(row.id, approvalCard.approval?.requestId) {
        approvalCard.approval?.let { mutableStateOf(ApprovalCard(it)) }
    }
    val controls = rowPanelControls(row)
    LaunchedEffect(row, busy, refocus, timePage) {
        if (!busy) {
            chosen.clear()
            val key = panelFocusReturn(refocus, controls)
            refocus = null
            if (timePage == null && key != null) focusers[key]?.requestFocus()
        }
    }
    fun change(key: String, value: Boolean, action: String?) {
        if (action == null) return
        if (action == "drawer-in") {
            timePage = "drawer"
            return
        }
        viewModel.action(row.id, action)
        // An action that sends nothing leaves the row idle, so the control returns to the row state.
        if (started(key)) chosen[key] = value
    }
    val palette = LocalPalette.current
    val surface = mixColor(palette.background, palette.text, .06)
    val group = mixColor(surface, palette.text, .06)
    val move = mixColor(group, palette.text, .1)
    val ring = edgeColor(surface, palette.accent, .7, listOf(palette.background, surface))
    val text = hexColor(palette.text)
    val muted = hexColor(readableColor(palette.muted, palette.text, listOf(surface, group)))
    val stateColor = when {
        row.state == "working" -> hexColor(readableColor(palette.success, palette.text, listOf(surface)))
        controls.getValue("unread").on -> text
        else -> muted
    }
    val time = (if (row.state == "working") workingDuration(row.workingSinceMs, workingNowMs) else "")
        .ifEmpty { idleAge(row.updatedAtMs, nowMs) }
    val title = cardTitle(row)
    val app = row.providerLabel +
        if (row.sourceLabel.isNotEmpty() && row.sourceLabel != row.providerLabel) " · ${row.sourceLabel}" else ""
    val shape = RoundedCornerShape(12.dp)
    val position = remember(point, safe) { InspectorPosition(point, safe) }
    Popup(
        popupPositionProvider = position,
        onDismissRequest = { if (timePage != null) closeTimePage() else onDismiss() },
        properties = if (leaving) LeavingPopup else PopupProperties(focusable = true),
        content = {
            Column(
                Modifier.graphicsLayer {
                    alpha = fade()
                    scaleX = scale()
                    scaleY = scale()
                    transformOrigin = position.origin(size)
                }.then(if (leaving) Modifier.clearAndSetSemantics { } else Modifier)
                    .padding(INSPECTOR_SHADOW_ROOM).width(width).heightIn(max = maxHeight)
                    .shadow(12.dp, shape, ambientColor = Color.Black, spotColor = Color.Black)
                    .background(hexColor(surface), shape).border(1.dp, hexColor(ring), shape)
                    .semantics { paneTitle = title },
            ) {
                if (timePage != null) {
                    val drawerPage = timePage == "drawer"
                    Row(page.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        IconButton(onClick = ::closeTimePage) {
                            Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = text)
                        }
                        Text(if (drawerPage) "Put in drawer" else "Mute", style = MaterialTheme.typography.titleMedium, color = text, modifier = Modifier.semantics { heading() })
                    }
                    Column(
                        page.weight(1f, fill = false).verticalScroll(rememberScrollState())
                            .padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        for (choices in (if (drawerPage) DRAWER_CHOICES else MUTE_CHOICES).chunked(3)) {
                            Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                for ((words, duration) in choices) {
                                    val description = if (drawerPage && duration == null) "Always, until you take it out"
                                        else muteChoiceDescription(words, duration, nowMs)
                                    TimeChip(muteChoiceLines(words, duration, nowMs), description,
                                        hexColor(move), text, !busy, Modifier.weight(1f).fillMaxHeight()) {
                                        if (drawerPage) viewModel.action(row.id, "drawer-in", drawerBody(duration))
                                        else viewModel.action(row.id, "mute", muteBody(duration))
                                        closeTimePage()
                                    }
                                }
                                repeat(3 - choices.size) { Spacer(Modifier.weight(1f)) }
                            }
                        }
                        if (!drawerPage && muteActive(row, nowMs)) OutlinedButton(onClick = {
                            viewModel.action(row.id, "unmute")
                            closeTimePage()
                        }, enabled = !busy, shape = RoundedCornerShape(8.dp),
                            border = androidx.compose.foundation.BorderStroke(1.dp, hexColor(palette.divider)),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = hexColor(palette.accent)),
                            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                            Text("Unmute", fontSize = 13.sp, fontWeight = FontWeight.Bold)
                        }
                    }
                } else Column(page.weight(1f, fill = false).verticalScroll(inspectorScroll).padding(12.dp)) {
                    if (showRequests) InspectorRequestCards(row, approvalCard, questionCard, offline, viewModel, text, muted, hexColor(group),
                        approvalDraft, questionDraft, onDismiss)
                    Column(
                        Modifier.padding(start = 2.dp, end = 2.dp, bottom = 12.dp).semantics(mergeDescendants = true) { },
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Row(horizontalArrangement = Arrangement.spacedBy(7.dp), verticalAlignment = Alignment.CenterVertically) {
                            ProviderMark(row, limited = false, messageLit = false, palette = palette, modifier = Modifier, dot = false)
                            // The API sends no PC home folder, so the path has no ~ prefix.
                            Text(row.cwd.ifEmpty { row.projectName }.ifEmpty { "No project" }, fontSize = 11.sp,
                                lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted, maxLines = 1, overflow = TextOverflow.StartEllipsis)
                        }
                        Text(title, fontSize = 13.sp, lineHeight = 17.sp, fontWeight = FontWeight.Bold, color = text,
                            maxLines = 2, overflow = TextOverflow.Ellipsis)
                        Text(cardStateLabel(row) + if (time.isNotEmpty()) " · $time" else "", fontSize = 11.sp,
                            lineHeight = CAPTION_LINE_HEIGHT.sp, color = stateColor)
                        // The meaning of the card's Pending corner mark, in the words its corner says to TalkBack.
                        inspectorReason(row, nowMs).takeIf { it.isNotEmpty() }?.let {
                            Text(it, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = text)
                        }
                        // As the board row panel: an Unknown row says why.
                        if (row.state == "unknown" && row.reason.isNotBlank()) Text(row.reason, fontSize = 11.sp,
                            lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
                    }
                    val canOpen = row.canOpen && !busy
                    // As the board Open button, but it names the machine; the app is the second line. Neither line is cut.
                    // It is the one filled primary button; the other buttons are tonal or outlined.
                    val buttonShape = RoundedCornerShape(8.dp)
                    val openWords = openLabel(row, serverName)
                    PanelDisabled(canOpen, openWords + if (app.isNotEmpty()) ". $app" else "") {
                        Button(onClick = onOpen, enabled = canOpen, shape = buttonShape,
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                                Text(openWords, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp,
                                    fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
                                if (app.isNotEmpty()) Text(app, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                                    textAlign = TextAlign.Center)
                            }
                        }
                    }
                    openReason(row).takeIf { it.isNotEmpty() }?.let {
                        Text(it, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted,
                            modifier = Modifier.padding(start = 2.dp, end = 2.dp, top = 4.dp))
                    }
                    Spacer(Modifier.height(8.dp))
                    // As the board Copy Absolute: the asb:1/ reference of the row, or a disabled button with the reason.
                    val (reference, copyReason) = copyReference(row)
                    // As the board copy control: the button says Copied for a moment (no pill over the panel); each tap restarts it.
                    var copiedAt by remember(row.id) { mutableStateOf<Long?>(null) }
                    LaunchedEffect(copiedAt) { if (copiedAt != null) { delay(COPIED_MS); copiedAt = null } }
                    PanelDisabled(reference != null, "Copy reference") {
                        OutlinedButton(
                            onClick = {
                                if (reference != null) {
                                    context.getSystemService(ClipboardManager::class.java)
                                        ?.setPrimaryClip(ClipData.newPlainText("ASB reference", reference))
                                    copiedAt = SystemClock.uptimeMillis()
                                }
                            },
                            enabled = reference != null, shape = buttonShape,
                            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                                // Live only while it says Copied, so TalkBack reads Copied and not the return to Copy reference.
                                .then(if (copiedAt != null) Modifier.semantics { liveRegion = LiveRegionMode.Polite } else Modifier),
                        ) {
                            if (copiedAt != null) Icon(Icons.Default.Check, contentDescription = null,
                                tint = hexColor(palette.accent), modifier = Modifier.padding(end = 6.dp).size(16.dp))
                            Text(if (copiedAt != null) "Copied" else "Copy reference", fontSize = 13.sp, fontWeight = FontWeight.Bold,
                                maxLines = 1, overflow = TextOverflow.Ellipsis,
                                color = if (copiedAt != null) hexColor(palette.accent) else Color.Unspecified)
                        }
                    }
                    if (copyReason.isNotEmpty()) Text(copyReason, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted,
                        modifier = Modifier.padding(start = 2.dp, end = 2.dp, top = 4.dp))
                    Spacer(Modifier.height(12.dp))
                    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(hexColor(group))) {
                        val rule = hexColor(palette.divider)
                        var first = true
                        @Composable
                        fun item(content: @Composable () -> Unit) {
                            if (!first) HorizontalDivider(thickness = 1.dp, color = rule)
                            first = false
                            content()
                        }
                        @Composable
                        fun switch(key: String, label: String, note: String = "") {
                            val control = controls[key] ?: return
                            // A dimmed switch says why under its label.
                            val reason = panelReason(row, key, controls)
                            val caption = if (reason.isEmpty()) note else "$note. $reason"
                            val description = if (key == "drawer") Modifier.semantics { contentDescription = "$label, $caption" } else Modifier
                            item {
                                PanelSwitch(label, caption, chosen[key] ?: control.on, control.action != null && !busy, text, muted,
                                    palette, group, focusable(key).then(description)) { change(key, it, control.action) }
                            }
                        }
                        switch("unread", "Unread", rowPanelNote(row))
                        item {
                            val muteState = timeState(muteActive(row, nowMs), row.mutedUntilMs, nowMs)
                            Row(
                                Modifier.fillMaxWidth().heightIn(min = 48.dp).then(focusable("mute"))
                                    .clickable(role = Role.Button) { timePage = "mute" }
                                    .semantics { contentDescription = "Mute, $muteState" }
                                    .padding(horizontal = 12.dp, vertical = 4.dp),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("Mute", fontSize = 13.sp, color = text, modifier = Modifier.weight(1f).clearAndSetSemantics { })
                                Text(muteState, fontSize = 13.sp, color = muted, textAlign = TextAlign.End,
                                    modifier = Modifier.clearAndSetSemantics { })
                                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null, tint = muted,
                                    modifier = Modifier.size(20.dp))
                            }
                        }
                        switch("pinned", "Pinned")
                        switch("drawer", "In the drawer", timeState(drawerActive(row, nowMs), row.drawerUntilMs, nowMs))
                        if ("order" in controls) item {
                            Row(
                                // The same end inset as the switches, so the buttons end at the switch column.
                                Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 12.dp),
                                horizontalArrangement = Arrangement.spacedBy(1.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("Pin order", fontSize = 13.sp, color = text, modifier = Modifier.weight(1f).padding(end = 9.dp))
                                PanelButton("Earlier", "Move pin earlier", RoundedCornerShape(6.dp, 0.dp, 0.dp, 6.dp),
                                    hexColor(move), text, !busy, focusable("earlier")) { viewModel.action(row.id, "pin-up"); started("earlier") }
                                PanelButton("Later", "Move pin later", RoundedCornerShape(0.dp, 6.dp, 6.dp, 0.dp),
                                    hexColor(move), text, !busy, focusable("later")) { viewModel.action(row.id, "pin-down"); started("later") }
                            }
                        }
                        switch("discard", "Mark read when done", "No dot when this task ends.")
                    }
                }
                // Desktop asb-panel-error: the last failed action of this row, in the Adwaita error color made readable.
                // It is outside the scroll area, so it stays in view when the panel content is taller than the panel.
                if (error != null) Text(error, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                    color = hexColor(readableColor(if (luminance(palette.background) < .5) "#ff7b63" else "#c01c28",
                        palette.text, listOf(surface))),
                    modifier = Modifier.padding(start = 14.dp, end = 14.dp, bottom = 12.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite })
            }
        },
    )
}


@Composable
private fun PanelSwitch(
    label: String, note: String, checked: Boolean, enabled: Boolean, text: Color, muted: Color, palette: Palette, group: String,
    modifier: Modifier, onChange: (Boolean) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).then(modifier)
            .then(if (enabled) Modifier.toggleable(value = checked, role = Role.Switch, onValueChange = onChange)
                else Modifier.semantics(mergeDescendants = true) {
                    disabled()
                    role = Role.Switch
                    toggleableState = ToggleableState(checked)
                })
            .padding(horizontal = 12.dp, vertical = 7.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Only the label and the switch dim; the note (the reason of a disabled switch) keeps its 4.5:1 contrast.
        val dim = Modifier.alpha(if (enabled) 1f else .5f)
        Column(Modifier.weight(1f)) {
            Text(label, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp, color = text, modifier = dim)
            if (note.isNotEmpty()) Text(note, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
        }
        // The row is the toggle; the switch only shows the state, so it keeps its colors when the row is disabled.
        Switch(
            modifier = dim,
            checked = checked,
            onCheckedChange = null,
            colors = asbSwitchColors(palette, group),
        )
    }
}

@Composable
private fun PanelButton(
    label: String, description: String, shape: RoundedCornerShape, background: Color, text: Color, enabled: Boolean,
    modifier: Modifier, onClick: () -> Unit,
) {
    Box(
        Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp).then(modifier).panelAction(enabled, Role.Button, onClick)
            .semantics { contentDescription = description },
        contentAlignment = Alignment.Center,
    ) {
        Text(label, fontSize = 12.sp, color = text,
            modifier = Modifier.alpha(if (enabled) 1f else .5f).background(background, shape)
                .padding(horizontal = 10.dp, vertical = 6.dp))
    }
}

/** One inspector time choice: a chip that fills its [modifier] width, 48 dp high, the time over its end, centered. */
@Composable
private fun TimeChip(
    lines: Pair<String, String>, description: String, background: Color, text: Color, enabled: Boolean, modifier: Modifier, onClick: () -> Unit,
) {
    Box(
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(6.dp)).background(background)
            .panelAction(enabled, Role.Button, onClick).semantics { contentDescription = description }
            .padding(horizontal = 6.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(Modifier.alpha(if (enabled) 1f else .5f), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(lines.first, fontSize = 12.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = text, maxLines = 1)
            if (lines.second.isNotEmpty()) Text(lines.second, fontSize = 12.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = text,
                maxLines = 1)
        }
    }
}

/** A panel control: clickable when [enabled]; else disabled for TalkBack, with no click action. */
private fun Modifier.panelAction(enabled: Boolean, role: Role, onClick: () -> Unit): Modifier =
    if (enabled) clickable(role = role, onClick = onClick)
    else semantics(mergeDescendants = true) { disabled(); this.role = role }

/** A disabled panel button says [words] and "disabled" to TalkBack, with no click action; an enabled one keeps its own semantics. */
@Composable
private fun PanelDisabled(enabled: Boolean, words: String, content: @Composable () -> Unit) {
    if (enabled) content()
    else Box(Modifier.clearAndSetSemantics { contentDescription = words; role = Role.Button; disabled() }) { content() }
}

// The inspector popup of the exit fade: the list under it has the touches and the focus.
private val LeavingPopup = PopupProperties(
    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE)

// Port of panel_place (see [inspectorPlace]): the panel keeps its top edge after a size change (an action that changes a row
// of the panel); it moves up only to keep its bottom inside safe.
private class InspectorPosition(private val point: Offset, private val safe: IntRect) : PopupPositionProvider {
    private var placed: IntOffset? = null

    /** The touch point as a part of the popup [size], the origin of the enter scale. */
    fun origin(size: Size): TransformOrigin {
        val corner = placed ?: return TransformOrigin.Center
        return TransformOrigin(((point.x - corner.x) / size.width).coerceIn(0f, 1f), ((point.y - corner.y) / size.height).coerceIn(0f, 1f))
    }

    override fun calculatePosition(
        anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize,
    ): IntOffset {
        val right = minOf(safe.right, windowSize.width)
        val bottom = minOf(safe.bottom, windowSize.height)
        val x = point.x.roundToInt()
        val y = point.y.roundToInt()
        // The kept place is the shown one, so a shorter panel keeps its top edge (it no longer drops back to the point).
        return inspectorPlace(IntOffset(x, y), popupContentSize, IntRect(safe.left, safe.top, right, bottom), placed)
            .also { if (popupContentSize.height > 0) placed = it }
    }
}

internal data class PetFlight(
    val message: Message, val startedAtNanos: Long, val pet: Pet, val scale: Double, val plan: PetPlan,
    val arrived: Boolean = false,
) {
    fun elapsedMs(nowNanos: Long) = (nowNanos - startedAtNanos).coerceAtLeast(0) / 1_000_000.0
}

internal data class MessageFlight(
    val message: Message,
    val startedAtNanos: Long,
    val durationMs: Double,
    val senderOutside: Boolean,
    val receiverOutside: Boolean? = null,
) {
    fun elapsedMs(nowNanos: Long) = (nowNanos - startedAtNanos).coerceAtLeast(0) / 1_000_000.0
}

internal data class MessageEndpoint(val point: Offset, val outside: Boolean)

private fun messageEndpoint(
    id: String,
    center: (String) -> Offset?,
    viewport: IntSize,
    layout: LazyListLayoutInfo,
    indexes: Map<String, Int>,
    density: Float,
): MessageEndpoint? {
    if (viewport.height <= 4 * density) return null
    val visible = layout.visibleItemsInfo.filter { it.key in indexes }
    val top = 2 * density
    val bottom = viewport.height - 2 * density
    if (visible.any { it.key == id }) {
        val point = center(id) ?: return null
        val y = point.y.coerceIn(top, bottom)
        return MessageEndpoint(Offset(point.x, y), y != point.y)
    }
    val index = indexes[id] ?: return null
    val first = visible.firstNotNullOfOrNull { indexes[it.key] } ?: return null
    val x = visible.firstNotNullOfOrNull { center(it.key as String)?.x } ?: return null
    return MessageEndpoint(Offset(x, if (index < first) top else bottom), true)
}

private fun flowEndpoint(
    id: String,
    center: (String) -> Offset?,
    viewport: IntSize,
    layout: LazyListLayoutInfo,
    indexes: Map<String, Int>,
    capacity: Int,
    rowHeight: Float,
    gap: Float,
    density: Float,
): MessageEndpoint? {
    if (viewport.width <= 4 * density) return null
    val index = indexes[id] ?: return null
    val column = index / capacity
    val visible = layout.visibleItemsInfo.map { it.index }
    val left = 2 * density
    val right = viewport.width - 2 * density
    if (column in visible) {
        val point = center(id) ?: return null
        val x = point.x.coerceIn(left, right)
        return MessageEndpoint(Offset(x, point.y), x != point.x)
    }
    val first = visible.minOrNull() ?: return null
    // An off-screen card has no measured place; use its row slot in the column.
    val y = (index % capacity) * (rowHeight + gap) + rowHeight / 2
    return MessageEndpoint(Offset(if (column < first) left else right, y.coerceAtMost(viewport.height.toFloat())), true)
}

internal fun DrawScope.drawMessage(
    flight: MessageFlight, nowNanos: Long, start: MessageEndpoint, end: MessageEndpoint, color: Color,
    sideEdges: Boolean,
) {
    val elapsed = flight.elapsedMs(nowNanos)
    fun edge(point: Offset, ms: Double) {
        val alpha = minOf(1.0, ms / 120, 1 - (ms - 420) / 300).coerceAtLeast(0.0).toFloat()
        // Column Flow has its edge marks at the left and right edges, so they stand upright there.
        val mark = if (sideEdges) Size(3.dp.toPx(), 18.dp.toPx()) else Size(18.dp.toPx(), 3.dp.toPx())
        if (alpha > 0) drawRoundRect(
            color.copy(alpha = alpha), topLeft = point - Offset(mark.width / 2, mark.height / 2),
            size = mark, cornerRadius = CornerRadius(1.5.dp.toPx()),
        )
    }
    if (flight.senderOutside && start.outside && elapsed < 720) edge(start.point, elapsed)
    if (elapsed < flight.durationMs) {
        val controlDp = messageControl(
            (start.point.x / density).toDouble() to (start.point.y / density).toDouble(),
            (end.point.x / density).toDouble() to (end.point.y / density).toDouble(),
        )
        val control = Offset(controlDp.first.toFloat() * density, controlDp.second.toFloat() * density)
        fun point(time: Float): Offset {
            val t = if (time < .5f) 4 * time * time * time else 1 - (-2 * time + 2).pow(3) / 2
            val u = 1 - t
            return start.point * (u * u) + control * (2 * u * t) + end.point * (t * t)
        }
        val time = (elapsed / flight.durationMs).toFloat().coerceIn(0f, 1f)
        for (k in 1..8) {
            val first = time - (k - 1) * .025f
            if (first <= 0) break
            drawLine(
                color.copy(alpha = .7f * (1 - k / 9f)), point(first), point((time - k * .025f).coerceAtLeast(0f)),
                strokeWidth = 3.2.dp.toPx() * (1 - k / 9f), cap = StrokeCap.Round,
            )
        }
        val head = point(time)
        drawCircle(color.copy(alpha = .25f), 6.dp.toPx(), head)
        drawCircle(color, 3.dp.toPx(), head)
    } else if (flight.receiverOutside == true && end.outside) {
        edge(end.point, elapsed - flight.durationMs)
    } else if (flight.receiverOutside == false && !end.outside) {
        val time = ((elapsed - flight.durationMs) / 420).toFloat().coerceIn(0f, 1f)
        val progress = if (time == 1f) 1f else 1 - 2f.pow(-10 * time)
        drawCircle(color.copy(alpha = .85f * (1 - progress)), (5 + 8 * progress).dp.toPx(), end.point,
            style = Stroke(1.5.dp.toPx()))
    }
}

private val PinIcon = ImageVector.Builder("Pin", 24.dp, 24.dp, 24f, 24f).apply {
    path(fill = SolidColor(Color.Black)) {
        moveTo(16f, 9f)
        verticalLineTo(4f)
        horizontalLineTo(17f)
        verticalLineTo(2f)
        horizontalLineTo(7f)
        verticalLineTo(4f)
        horizontalLineTo(8f)
        verticalLineTo(9f)
        lineTo(5f, 12f)
        verticalLineTo(14f)
        horizontalLineTo(11f)
        verticalLineTo(22f)
        horizontalLineTo(13f)
        verticalLineTo(14f)
        horizontalLineTo(19f)
        verticalLineTo(12f)
        close()
    }
}.build()

// The filter-lines icon of the desktop Filters pill: three centered lines, 1.8 wide with round caps.
private val FiltersIcon = ImageVector.Builder("Filters", 24.dp, 24.dp, 24f, 24f).apply {
    path(stroke = SolidColor(Color.Black), strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round) {
        moveTo(4f, 7f)
        horizontalLineTo(20f)
        moveTo(7f, 12f)
        horizontalLineTo(17f)
        moveTo(10f, 17f)
        horizontalLineTo(14f)
    }
}.build()
