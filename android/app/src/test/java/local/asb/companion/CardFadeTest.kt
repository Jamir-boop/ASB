package local.asb.companion

import android.app.Application
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.unit.dp
import local.asb.companion.ui.EnterFade
import local.asb.companion.ui.rememberCardFade
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h873dp")
class CardFadeTest {
    @get:Rule val compose = createComposeRule()

    @Test fun theFirstListComposesItsCardsWithNoFadeAndARowThatComesInLaterFades() {
        var rows by mutableStateOf(emptyList<String>())
        val fadeOfFirstComposition = linkedMapOf<String, FiniteAnimationSpec<Float>?>()
        compose.setContent {
            val fade = rememberCardFade(rows.isNotEmpty())
            LazyColumn(Modifier.height(300.dp)) {
                items(rows, key = { it }) { id ->
                    // The fade that the list lambda holds when the card composes for the first time, as the card modifier gets it.
                    if (id !in fadeOfFirstComposition) fadeOfFirstComposition[id] = fade
                    Box(Modifier.height(40.dp).animateItem(fade, null, null))
                }
            }
        }
        compose.runOnIdle { rows = listOf("a", "b") }
        compose.waitForIdle()
        assertEquals(mapOf<String, FiniteAnimationSpec<Float>?>("a" to null, "b" to null), fadeOfFirstComposition)
        compose.runOnIdle { rows = listOf("a", "b", "c") }
        compose.waitForIdle()
        assertEquals(mapOf<String, FiniteAnimationSpec<Float>?>("a" to null, "b" to null, "c" to EnterFade), fadeOfFirstComposition)
    }
}
