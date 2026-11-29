package local.asb.companion

import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Thread
import local.asb.companion.ui.chatBarSubtitle
import local.asb.companion.ui.chatBarSubtitleSpeech
import local.asb.companion.ui.modelLabel
import local.asb.companion.ui.modelName
import local.asb.companion.ui.modelSpoken
import org.junit.Assert.assertEquals
import org.junit.Test

class ModelLabelTest {
    @Test fun aClaudeIdNamesItsFamilyAndVersion() {
        assertEquals("Opus 5.5", modelName("claude-opus-5-5"))
        assertEquals("Sonnet 5.5", modelName("claude-sonnet-5-5"))
        assertEquals("Haiku 5.5", modelName("claude-haiku-5-5"))
        assertEquals("Fable 5.2", modelName("claude-fable-5-2"))
        assertEquals("Fable 5.1", modelName("claude-fable-5-1"))
    }

    @Test fun anotherIdShowsAsGivenAndTaskIdsAreCutTo24CodePoints() {
        assertEquals("gpt-6.1-sol", modelName("gpt-6.1-sol"))
        assertEquals("claude-fable-5-dd-rekrow", modelName("claude-fable-5-dd-rekrow"))
        assertEquals("claude-fable-5-dd-rekro…", modelName("claude-fable-5-dd-rekrow-longer"))
        // The cut counts code points (24 with the ellipsis), not chars.
        assertEquals("😀".repeat(23) + "…", modelName("😀".repeat(30)))
    }

    @Test fun theLabelJoinsThePartsThatArePresent() {
        assertEquals("Opus 5.5 · max", modelLabel("claude-opus-5-5", "max"))
        assertEquals("Opus 5.5", modelLabel("claude-opus-5-5", ""))
        assertEquals("max", modelLabel("", "max"))
        assertEquals("", modelLabel("", ""))
    }

    @Test fun aContextSuffixIsStrippedAndShownUpperCase() {
        assertEquals("Opus 5.5 · 1M · high", modelLabel("claude-opus-5-5[1m]", "high"))
        assertEquals("Opus 5.5 · 1M", modelLabel("claude-opus-5-5[1m]", ""))
        assertEquals("Fable 5.1 · 1M", modelLabel("claude-fable-5-1[1m]", ""))
    }

    @Test fun anAliasWithNoSuffixHasNoSuffixPart() {
        assertEquals("claude-fable-5-dd-rekrow · max", modelLabel("claude-fable-5-dd-rekrow", "max"))
    }

    @Test fun anOlderRowHasNoModelOrEffort() {
        val row = AsbJson.decodeFromString<Dashboard>("""{"threads":[{"id":"a","title":"Fix"}]}""").threads.single()
        assertEquals("", row.model)
        assertEquals("", row.effort)
        assertEquals("", modelLabel(row.model, row.effort))
    }

    @Test fun theChatSubtitleKeepsTheMachineThenTheModel() {
        val member = Thread(title = "Fix", remote = true, machineName = "workLP",
            model = "claude-opus-5-5[1m]", effort = "max")
        assertEquals("workLP · Opus 5.5 · 1M · max", chatBarSubtitle(member))
        assertEquals("workLP, Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(member))
        assertEquals("Opus 5.5 · max", chatBarSubtitle(Thread(title = "Fix", model = "claude-opus-5-5", effort = "max")))
        assertEquals("workLP", chatBarSubtitle(Thread(title = "Fix", remote = true, machineName = "workLP")))
        assertEquals("", chatBarSubtitle(null))
        assertEquals("", chatBarSubtitleSpeech(null))
    }

    @Test fun theSpokenWordsNameThePartsThatArePresent() {
        assertEquals("Model Opus 5.5, effort max", modelSpoken("claude-opus-5-5", "max"))
        assertEquals("Model Opus 5.5 1M", modelSpoken("claude-opus-5-5[1m]", ""))
        assertEquals("effort max", modelSpoken("", "max"))
        assertEquals("", modelSpoken("", ""))
    }

    @Test fun aDatedClaudeIdNamesTheModelWithoutItsDate() {
        assertEquals("Sonnet 4.5", local.asb.companion.ui.modelName("claude-sonnet-4-5-20250929"))
        // Not the Claude shape: shown as given, cut to 24 code points.
        assertEquals("claude-3-5-sonnet-20241…", local.asb.companion.ui.modelName("claude-3-5-sonnet-20241022"))
    }
}
