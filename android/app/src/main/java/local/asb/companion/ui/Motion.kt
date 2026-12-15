package local.asb.companion.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

internal val EnterFade = tween<Float>(150)
internal val ExitFade = tween<Float>(100)
internal val SendFill = tween<Color>(120)

@Composable
internal fun sendColor(target: Color, reduced: Boolean): Color =
    if (reduced) target else animateColorAsState(target, SendFill, label = "send-color").value
