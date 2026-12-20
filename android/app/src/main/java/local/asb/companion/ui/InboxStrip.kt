package local.asb.companion.ui

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Email
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.net.toUri
import kotlinx.coroutines.delay
import local.asb.companion.R
import local.asb.companion.data.InboxAccount

@Composable
internal fun InboxStrip(viewModel: SessionsViewModel, engine: String, updated: Long, covered: Boolean) {
    var accounts by remember(viewModel, engine) { mutableStateOf(emptyList<InboxAccount>()) }
    var selected by remember(viewModel, engine, covered) { mutableStateOf<String?>(null) }
    LaunchedEffect(viewModel, engine, updated) {
        accounts = viewModel.waitingAccounts(engine)
    }
    LaunchedEffect(accounts) {
        if (accounts.none { it.label == selected }) selected = null
    }
    if (accounts.isEmpty()) return
    val colors = MaterialTheme.colorScheme
    Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for (account in accounts) {
            val active = selected == account.label
            val description = stringResource(R.string.inbox_chip, account.label, account.waiting.toString())
            Row(Modifier.clip(CircleShape).clickable(role = Role.Button) {
                selected = if (active) null else account.label
            }.clearAndSetSemantics { contentDescription = description }.padding(vertical = 7.dp)
                .border(1.dp, if (active) colors.primary else colors.outline, CircleShape)
                .heightIn(min = 34.dp).padding(horizontal = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(7.dp), verticalAlignment = Alignment.CenterVertically) {
                InboxMark(account.app)
                Text(account.label, fontSize = 13.sp)
                Text(account.waiting.toString(), color = colors.primary, fontSize = 13.sp)
            }
        }
    }
    accounts.firstOrNull { it.label == selected }?.let { account ->
        InboxSheet(account, updated) { selected = null }
    }
}

@Composable
private fun InboxMark(app: String) {
    val tint = MaterialTheme.colorScheme.onSurfaceVariant
    val icon = when (app) {
        "claude-duet" -> R.drawable.ic_provider_claude
        "chatgpt" -> R.drawable.ic_provider_openai
        else -> null
    }
    if (icon != null) Icon(painterResource(icon), null, Modifier.size(16.dp), tint)
    else Icon(Icons.Default.Email, null, Modifier.size(16.dp), tint)
}

internal fun inboxMeta(context: Context, account: InboxAccount, nowMs: Long): String {
    val oldest = account.oldestAtMs?.takeIf { it > 0 } ?: return context.getString(R.string.inbox_waiting, account.waiting.toString())
    return context.getString(R.string.inbox_oldest, account.waiting.toString(), idleAge(oldest, nowMs).removeSuffix(" ago"))
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun InboxSheet(account: InboxAccount, nowMs: Long, dismiss: () -> Unit) {
    val context = LocalContext.current
    val colors = MaterialTheme.colorScheme
    val clipLabel = stringResource(R.string.app_name)
    val prompt = stringResource(R.string.inbox_prompt)
    var copiedAt by remember { mutableLongStateOf(0L) }
    LaunchedEffect(copiedAt) {
        if (copiedAt != 0L) {
            delay(2000)
            copiedAt = 0L
        }
    }
    val sheetState = rememberBottomSheetState(initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded))
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = sheetState) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp)
            .padding(bottom = 18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                InboxMark(account.app)
                Text(if (account.appName.isBlank()) account.title else stringResource(R.string.inbox_heading,
                    account.appName, account.title), fontSize = 14.sp)
            }
            Text(inboxMeta(context, account, nowMs), color = colors.onSurfaceVariant, fontSize = 12.sp)
            if (account.from.isNotEmpty()) Column(Modifier.fillMaxWidth().background(colors.surface, RoundedCornerShape(8.dp))
                .padding(10.dp)) {
                for (sender in account.from) Text(stringResource(R.string.inbox_from, sender),
                    color = colors.onSurfaceVariant, fontSize = 12.sp, lineHeight = 18.sp)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilledTonalButton(colors = ButtonDefaults.filledTonalButtonColors(containerColor = colors.surface,
                    contentColor = if (copiedAt == 0L) colors.onSurface else colors.primary), modifier = Modifier.weight(1f), onClick = {
                    context.getSystemService(ClipboardManager::class.java)?.let {
                        it.setPrimaryClip(ClipData.newPlainText(clipLabel, prompt))
                        copiedAt = SystemClock.uptimeMillis()
                    }
                }) {
                    Text(stringResource(if (copiedAt == 0L) R.string.inbox_copy else R.string.inbox_copied), fontSize = 12.sp)
                }
                when (account.app) {
                    "claude-duet" -> OpenAppButton(R.string.inbox_open_claude, "com.anthropic.claude", "https://claude.ai")
                    "chatgpt" -> OpenAppButton(R.string.inbox_open_chatgpt, "com.openai.chatgpt", "https://chatgpt.com")
                }
            }
        }
    }
}

@Composable
private fun RowScope.OpenAppButton(label: Int, packageName: String, url: String) {
    val context = LocalContext.current
    val palette = LocalPalette.current
    Button(colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.primary,
        contentColor = onInboxAccent(palette)),
        modifier = Modifier.weight(1f), onClick = {
        val intent = context.packageManager.getLaunchIntentForPackage(packageName) ?: Intent(Intent.ACTION_VIEW, url.toUri())
        try {
            context.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(context, R.string.inbox_open_failed, Toast.LENGTH_SHORT).show()
        }
    }) { Text(stringResource(label), fontSize = 12.sp) }
}
