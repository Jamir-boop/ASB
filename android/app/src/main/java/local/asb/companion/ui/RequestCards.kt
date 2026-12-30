package local.asb.companion.ui

import androidx.compose.animation.core.withInfiniteAnimationFrameMillis
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonColors
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SegmentedListItem
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import local.asb.companion.data.PhoneAnswer
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.Thread
import local.asb.companion.data.selectedOptionColor
import local.asb.companion.net.Decision
import local.asb.companion.net.AnswerReply

/** The time before the buttons of an approval work after the card comes or moves. */
private const val ARM_MS = 1_000L

private data class RequestArrival(val placement: Modifier = Modifier, val heading: Modifier = Modifier)

@Composable
private fun requestArrival(announced: MutableState<Boolean>?): RequestArrival {
    val announce = remember(announced) { announced != null && !announced.value }
    return if (!announce) RequestArrival() else RequestArrival(
        Modifier.onGloballyPositioned { if (!it.boundsInWindow().isEmpty) announced?.value = true },
        Modifier.semantics { liveRegion = LiveRegionMode.Polite },
    )
}

/**
 * The request cards at the top of the inspector, in [inspectorCards] order: the approval card, then the question card. With both, an
 * answer closes the inspector only when the row has no other live request.
 */
@Composable
internal fun InspectorRequestCards(
    row: Thread, approvalCard: KeptApproval, questionCard: KeptCard, offline: Boolean, viewModel: SessionsViewModel,
    text: Color, muted: Color, group: Color, approvalDraft: MutableState<ApprovalCard>? = null,
    questionDraft: MutableState<QuestionCard>? = null, onDismiss: () -> Unit,
) {
    val cards = inspectorCards(approvalCard, questionCard, row)
    if ("approval" in cards) ApprovalCardPanel(row.id, approvalCard.approval!!, approvalCard.closed, offline, viewModel, text, muted,
        group, approvalDraft) { if (row.question == null) onDismiss() }
    if ("question" in cards) QuestionCardPanel(row.id, questionCard.question!!, questionCard.closed, offline, viewModel, text, muted,
        group, questionDraft) { if (row.approval == null) onDismiss() }
}

/** The shared question panel; [QuestionCard] holds its logic, and its choices live in this screen only. */
@Composable
internal fun QuestionCardPanel(
    rowId: String, question: PhoneQuestion, closed: Boolean, offline: Boolean, viewModel: SessionsViewModel,
    text: Color, muted: Color, group: Color, draft: MutableState<QuestionCard>?,
    showResultOnCard: (() -> Boolean)? = null, announced: MutableState<Boolean>? = null,
    onPost: (List<PhoneAnswer>) -> Unit = {}, onDone: () -> Unit,
) {
    val cardState: MutableState<QuestionCard> = draft ?: remember(rowId, question.requestId) { mutableStateOf(QuestionCard(question)) }
    var card by cardState
    val keyboard = LocalSoftwareKeyboardController.current
    val haptic = LocalHapticFeedback.current
    val inChat = showResultOnCard != null
    val enabled = !closed && !card.locked && (!inChat || card.status == CardStatus.Ready)
    val arrival = requestArrival(announced)
    val nextStep = question.kind == "next-step"
    Column(
        Modifier.fillMaxWidth().then(arrival.placement).padding(bottom = 12.dp).clip(RoundedCornerShape(10.dp)).background(group)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // A question that the PC cannot take now (next-step, or an agy question with no answer form) shows only its words and
        // why: no control that can only fail.
        if (nextStepBlocked(question) && (!inChat || card.status == CardStatus.Ready)) {
            question.questions.forEachIndexed { index, item ->
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    if (item.header.isNotEmpty()) Text(item.header, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
                    Text(item.question, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp, fontWeight = FontWeight.Bold, color = text,
                        modifier = if (index == 0) arrival.heading else Modifier)
                }
            }
            Text(if (closed && inChat) QUESTION_CLOSED else nextStepUnavailable(question),
                fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp,
                color = muted, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            return@Column
        }
        question.questions.forEachIndexed { index, item ->
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                if (item.header.isNotEmpty()) Text(item.header, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
                Text(item.question, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp, fontWeight = FontWeight.Bold, color = text,
                    modifier = if (index == 0) arrival.heading else Modifier)
            }
            Column(Modifier.selectableGroup(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                val scheme = MaterialTheme.colorScheme
                val palette = LocalPalette.current
                val colors = ListItemDefaults.segmentedColors(
                    containerColor = scheme.background, contentColor = text, supportingContentColor = muted,
                    selectedContainerColor = hexColor(selectedOptionColor(palette.background, palette.accent)),
                    selectedContentColor = text, selectedSupportingContentColor = muted,
                    disabledContainerColor = scheme.background, disabledContentColor = text.copy(alpha = .72f),
                    disabledSupportingContentColor = muted.copy(alpha = .72f),
                )
                // ListItemColors has no disabled selected color, so a selected option gets its own disabled fill.
                val selectedColors = colors.copy(
                    disabledContainerColor = hexColor(selectedOptionColor(palette.background, palette.accent, minimumContrast = 1.3)),
                )
                val style = LocalTextStyle.current
                item.options.forEachIndexed { optionIndex, option ->
                    val checked = option.label in card.selected[index]
                    val choose = { card = card.choose(question, index, option.label) }
                    val shapes = ListItemDefaults.segmentedShapes(index = optionIndex, count = item.options.size)
                    val modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).semantics {
                        role = if (item.multiSelect) Role.Checkbox else Role.RadioButton
                    }
                    val label: @Composable () -> Unit = {
                        Text(option.label, style = style, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp)
                    }
                    val description: (@Composable () -> Unit)? = if (option.description.isEmpty()) null else ({
                        Text(option.description, style = style, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp)
                    })
                    if (item.multiSelect) SegmentedListItem(
                        checked = checked, onCheckedChange = { choose() }, shapes = shapes, modifier = modifier,
                        enabled = enabled, colors = if (checked) selectedColors else colors, supportingContent = description, content = label,
                        leadingContent = { Checkbox(checked = checked, onCheckedChange = null, enabled = enabled) },
                    ) else SegmentedListItem(
                        selected = checked, onClick = choose, shapes = shapes, modifier = modifier,
                        enabled = enabled, colors = if (checked) selectedColors else colors, supportingContent = description, content = label,
                        leadingContent = { RadioButton(selected = checked, onClick = null, enabled = enabled) },
                    )
                }
            }
            if (item.allowOther) OutlinedTextField(
                value = card.other[index],
                onValueChange = { card = card.type(question, index, it) },
                enabled = enabled,
                label = { Text("Other") },
                textStyle = MaterialTheme.typography.bodyMedium,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { keyboard?.hide() }),
                modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
            )
        }
        // The steps that the agent can do itself on the PC, as plain lines: they are not choices.
        if (nextStep) {
            for (line in nextStepActionLines(question)) Text(line, fontSize = 11.sp,
                lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
            Text(NEXT_STEP_HELP, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
        }
        val note = if (inChat && card.status == CardStatus.Closed) QUESTION_CLOSED else card.note(offline && (!inChat || card.status == CardStatus.Ready),
            closed = closed && (!inChat || card.status == CardStatus.Ready))
        note?.let {
            Text(it, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted, maxLines = 2,
                overflow = TextOverflow.Ellipsis, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
        val answers = card.answers(question)
        val canSend = enabled && card.canSend(question, offline, closed)
        AnswerSend(canSend, card.sendDescription(question, closed)) {
            if (answers != null && card.canSend(question, offline, closed) && (!inChat || card.status == CardStatus.Ready)) {
                keyboard?.hide()
                haptic.performHapticFeedback(HapticFeedbackType.Confirm)
                onPost(answers)
                card = card.sending()
                viewModel.answer(rowId, card.requestId, answers, nextStep, showResultOnCard,
                    onError = { card = card.replied(AnswerReply.Text(it)) }) { reply ->
                    if (reply != null || card.status == CardStatus.Sending) card = card.replied(reply)
                    // The banner says the result after the inspector closes.
                    if (reply != null && answerBanner(reply) != null) onDone()
                }
            }
        }
    }
}

/** The colors of [enabled] with [sendColor], so a button does not change in one frame. */
@Composable
private fun ButtonColors.eased(enabled: Boolean, reduced: Boolean): ButtonColors {
    val fill = sendColor(if (enabled) containerColor else disabledContainerColor, reduced)
    val label = sendColor(if (enabled) contentColor else disabledContentColor, reduced)
    return copy(containerColor = fill, disabledContainerColor = fill, contentColor = label, disabledContentColor = label)
}

@Composable
private fun AnswerSend(enabled: Boolean, description: String?, onClick: () -> Unit) {
    Button(
        onClick = onClick,
        enabled = enabled,
        colors = ButtonDefaults.buttonColors().eased(enabled, rememberReducedMotion()),
        shape = RoundedCornerShape(8.dp),
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
            .then(if (description == null) Modifier else Modifier.semantics { contentDescription = description }),
    ) {
        Text("Send", fontSize = 13.sp, fontWeight = FontWeight.Bold)
    }
}

/** The shared approval panel; [ApprovalCard] holds its logic, and its note lives in this screen only. */
@Composable
internal fun ApprovalCardPanel(
    rowId: String, approval: PhoneApproval, closed: Boolean, offline: Boolean, viewModel: SessionsViewModel,
    text: Color, muted: Color, group: Color, draft: MutableState<ApprovalCard>?,
    showResultOnCard: (() -> Boolean)? = null, announced: MutableState<Boolean>? = null,
    armEpoch: Int = 0, onDone: () -> Unit,
) {
    val cardState: MutableState<ApprovalCard> = draft ?: remember(rowId, approval.requestId) { mutableStateOf(ApprovalCard(approval)) }
    var card by cardState
    val keyboard = LocalSoftwareKeyboardController.current
    val haptic = LocalHapticFeedback.current
    val reduced = rememberReducedMotion()
    val labels = approvalLabels(approval)
    val inChat = showResultOnCard != null
    val arrival = requestArrival(announced)
    var visible by remember(approval.requestId) { mutableStateOf(!inChat) }
    var armedEpoch by remember(approval.requestId) { mutableIntStateOf(-1) }
    // The part of the wait that is over; the line above the buttons shows it.
    var waited by remember(approval.requestId) { mutableFloatStateOf(0f) }
    LaunchedEffect(approval.requestId, visible, armEpoch) {
        armedEpoch = -1
        waited = 0f
        if (visible) {
            // By the frame clock and not by an animation: the wait does not follow the animator scale.
            val line = launch {
                val start = withInfiniteAnimationFrameMillis { it }
                while (true) withInfiniteAnimationFrameMillis { waited = ((it - start) / ARM_MS.toFloat()).coerceAtMost(1f) }
            }
            // Do not enable a button at a new position under a finger.
            delay(ARM_MS)
            line.cancel()
            card = card.arm()
            armedEpoch = armEpoch
            waited = 0f
        }
    }
    val editable = !closed && !card.locked && !offline && (!inChat || card.status == CardStatus.Ready)
    val enabled = editable && card.armed && visible && armedEpoch == armEpoch
    fun decide(decision: Decision) {
        if (!enabled || !card.canDecide(offline, closed) || (inChat && card.status != CardStatus.Ready)) return
        keyboard?.hide()
        haptic.performHapticFeedback(if (decision == Decision.Deny) HapticFeedbackType.Reject else HapticFeedbackType.Confirm)
        val note = card.noteFor(approval, decision)
        card = card.sending()
        viewModel.decide(rowId, card.requestId, decision, note, approval.kind == "plan", showResultOnCard,
            onError = { card = card.copy(status = CardStatus.ServerText, serverText = it) }) { reply ->
            if (reply != null || card.status == CardStatus.Sending) card = card.replied(reply)
            // The banner says the result after the inspector closes.
            if (reply != null && answerBanner(reply) != null) onDone()
        }
    }
    Column(
        Modifier.fillMaxWidth().then(arrival.placement)
            .then(if (inChat) Modifier.onGloballyPositioned { visible = !it.boundsInWindow().isEmpty } else Modifier)
            .padding(bottom = 12.dp).clip(RoundedCornerShape(10.dp)).background(group)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(Modifier.semantics(mergeDescendants = true) { }, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(approval.title, fontSize = 13.sp, lineHeight = TITLE_LINE_HEIGHT.sp, fontWeight = FontWeight.Bold, color = text,
                modifier = arrival.heading.semantics { contentDescription = approvalHeading(approval) })
            for (item in approval.display) {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(item.label, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted)
                    Text(item.text, fontSize = 12.sp, lineHeight = TITLE_LINE_HEIGHT.sp, color = text,
                        fontFamily = if (item.mono) FontFamily.Monospace else null)
                }
            }
        }
        if (approval.note) OutlinedTextField(
            value = card.note,
            onValueChange = { card = card.type(it) },
            enabled = editable,
            label = { Text(noteLabel(approval)) },
            textStyle = MaterialTheme.typography.bodyMedium,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { keyboard?.hide() }),
            modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
        )
        card.line(offline && (!inChat || card.status == CardStatus.Ready), closed && (!inChat || card.status == CardStatus.Ready))?.let {
            Text(it, fontSize = 11.sp, lineHeight = CAPTION_LINE_HEIGHT.sp, color = muted,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
        val filled = ButtonDefaults.buttonColors().eased(enabled, reduced)
        val border = ButtonDefaults.outlinedButtonBorder(enabled)
        // The line is in the gap above the row, so it takes no place and moves no button.
        Row(Modifier.drawBehind {
            if (editable && !enabled && !reduced) drawRect(muted, Offset(0f, -5.dp.toPx()), Size(size.width * waited, 2.dp.toPx()))
        }, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(
                onClick = { decide(Decision.Deny) },
                enabled = enabled,
                shape = RoundedCornerShape(8.dp),
                colors = ButtonDefaults.outlinedButtonColors().eased(enabled, reduced),
                border = (border.brush as? SolidColor)?.let { BorderStroke(border.width, sendColor(it.value, reduced)) } ?: border,
                modifier = Modifier.weight(1f).heightIn(min = 48.dp),
            ) {
                Text(labels.deny, fontSize = 13.sp, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
            }
            Button(
                onClick = { decide(Decision.Allow) },
                enabled = enabled,
                shape = RoundedCornerShape(8.dp),
                colors = filled,
                modifier = Modifier.weight(1f).heightIn(min = 48.dp)
                    .then(card.allowDescription(approval, closed)?.let { description ->
                        Modifier.semantics { contentDescription = description }
                    } ?: Modifier),
            ) {
                Text(labels.allow, fontSize = 13.sp, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
            }
            if (approval.allowAlwaysLabel != null) Button(
                onClick = { decide(Decision.AllowAlways) },
                enabled = enabled,
                shape = RoundedCornerShape(8.dp),
                colors = filled,
                modifier = Modifier.weight(1f).heightIn(min = 48.dp),
            ) {
                Text(approval.allowAlwaysLabel, fontSize = 13.sp, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
            }
        }
    }
}
