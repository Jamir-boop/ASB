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
    @Test fun modelNameFormatsClaudeDatedAndOtherIds() {
        assertEquals("Opus 5.5", modelName("claude-opus-5-5"))
        assertEquals("Sonnet 4.5", modelName("claude-sonnet-4-5-20250929"))
        assertEquals("gpt-6.1-sol", modelName("gpt-6.1-sol"))
        assertEquals("claude-fable-5-dd-rekro…", modelName("claude-fable-5-dd-rekrow-longer"))
        assertEquals("😀".repeat(23) + "…", modelName("😀".repeat(30)))
    }

    @Test fun modelLabelAndSpokenHandleSuffixesAndOlderRows() {
        assertEquals("Opus 5.5 · 1M · high", modelLabel("claude-opus-5-5[1m]", "high"))
        assertEquals("Opus 5.5", modelLabel("claude-opus-5-5", ""))
        assertEquals("Model Opus 5.5 1M, effort max", modelSpoken("claude-opus-5-5[1m]", "max"))
        val old = AsbJson.decodeFromString<Dashboard>("""{"threads":[{"id":"a","title":"Fix"}]}""").threads.single()
        assertEquals("", modelLabel(old.model, old.effort))
    }

    @Test fun chatSubtitleIncludesMachineAndModel() {
        val member = Thread(title = "Fix", remote = true, machineName = "workLP",
            model = "claude-opus-5-5[1m]", effort = "max")
        assertEquals("workLP · Opus 5.5 · 1M · max", chatBarSubtitle(member))
        assertEquals("workLP, Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(member))
        assertEquals("", chatBarSubtitle(null))
    }
}
