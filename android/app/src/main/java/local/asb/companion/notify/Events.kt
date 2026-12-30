package local.asb.companion.notify

import local.asb.companion.data.Mark
import local.asb.companion.data.Thread
import local.asb.companion.ui.actionNeedsAttention

const val BIT_DONE = 1
const val BIT_FAILED = 2
const val BIT_INPUT = 4

fun bits(row: Thread): Int {
    if (row.archived) return 0
    // A Codex chat with native read state shows its result only as native attention and the last outcome.
    val native = row.nativeAttention && row.state == "idle"
    val nativeFailed = native && row.lastOutcome in setOf("failed", "limit")
    return (if (row.completionAttention || (native && !nativeFailed)) BIT_DONE else 0) or
        (if (row.failedAttention || nativeFailed) BIT_FAILED else 0) or
        (if (row.questionAttention || actionNeedsAttention(row)) BIT_INPUT else 0)
}

private fun mark(row: Thread): Mark {
    val bits = bits(row)
    if (bits and BIT_INPUT == 0) return Mark(bits)
    // The PC applies the mute separately to each kind; an open card alone is not attention.
    return Mark(bits,
        approvalRequestId = row.approval?.requestId?.takeIf { actionNeedsAttention(row) }.orEmpty(),
        questionRequestId = row.question?.requestId?.takeIf { row.questionAttention }.orEmpty())
}

enum class InputChange { APPROVAL, QUESTION, BOTH }

/** A row that needs input now. A Done or Failed result shows as a card mark only. */
data class Event(val row: Thread, val inputChange: InputChange? = null)

fun diff(
    baseline: Map<String, Mark>?,
    threads: List<Thread>,
): List<Event> {
    if (baseline == null) return emptyList()
    return buildList {
        for (row in threads) {
            // The key is the same on every engine of a group, so a change of engine does not post again.
            val old = baseline[row.key] ?: Mark(0)
            val next = mark(row)
            val inputAdded = next.bits and old.bits.inv() and BIT_INPUT != 0
            // A legacy mark cannot say which requests were already open. Learn their IDs without replacing its alert.
            fun changed(before: String?, after: String?): Boolean =
                !after.isNullOrEmpty() && (inputAdded || before != null && before != after)
            val approvalChanged = changed(old.approvalRequestId, next.approvalRequestId)
            val questionChanged = changed(old.questionRequestId, next.questionRequestId)
            val inputChange = when {
                approvalChanged && questionChanged -> InputChange.BOTH
                approvalChanged -> InputChange.APPROVAL
                questionChanged -> InputChange.QUESTION
                else -> null
            }
            if (inputAdded || inputChange != null) add(Event(row, inputChange))
        }
    }
}

/**
 * The keys of the rows in [threads] that need no input now, so their notifications go, for example after the user read the
 * session. The row alone decides, not a change from [baseline]: the open screen can save the clear bit before the service or
 * the worker reads. A row missing from [threads] keeps its notification.
 * [engine] is the engine of the read: "" for the paired PC, else the machine ID of another engine of the group.
 */
fun cleared(
    baseline: Map<String, Mark>?,
    threads: List<Thread>,
    engine: String,
): List<String> {
    // Without a baseline this app posted nothing yet.
    if (baseline == null) return emptyList()
    // The paired PC marks its remote rows with its own tracker, and post() uses those marks, so its clear bits are true.
    // Another engine starts a remote row that it sees for the first time with no mark, so its clear bits prove nothing.
    return threads.filter { (engine.isEmpty() || !it.remote) && bits(it) and BIT_INPUT == 0 }.map { it.key }
}

// Rows missing from one update keep their bits, so a skipped scan cannot replay an old mark. A missing row with no bit goes:
// diff() reads it as Mark(0), so the alerts stay the same and the marks do not grow with each session ever seen.
fun update(
    baseline: Map<String, Mark>?,
    threads: List<Thread>,
): Map<String, Mark> {
    val marks = threads.associate { it.key to mark(it) }
    return (baseline.orEmpty() + marks).filter { (key, mark) -> mark.bits != 0 || key in marks }
}
