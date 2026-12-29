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
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Email
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.net.toUri
import kotlinx.coroutines.delay
import local.asb.companion.R
import local.asb.companion.data.InboxAccount

@Composable
internal fun InboxButton(viewModel: SessionsViewModel, engine: String, updated: Long, covered: Boolean) {
    var accounts by remember(viewModel, engine) { mutableStateOf(emptyList<InboxAccount>()) }
    // [updated] gives only the ages: each list read must not read the inbox too.
    if (!covered) PollWhileResumed(viewModel, engine, intervalMs = { 30_000L }) {
        viewModel.waitingAccounts(engine)?.let { read -> accounts = read.sortedBy { it.label } }
    }
    if (accounts.isEmpty()) return
    var open by remember(viewModel, engine, covered) { mutableStateOf(false) }
    val total = accounts.sumOf { it.waiting.toLong() }
    val palette = LocalPalette.current
    Box(Modifier.size(48.dp)) {
        IconButton(onClick = { open = true }, modifier = Modifier.fillMaxSize()) {
            Icon(painterResource(R.drawable.ic_inbox), stringResource(R.string.inbox_description, total.toString()))
        }
        Box(Modifier.align(Alignment.TopEnd).padding(top = 2.dp, end = 2.dp)
            .border(2.dp, hexColor(palette.background), CircleShape).padding(2.dp)
            .background(hexColor(palette.accent), CircleShape).defaultMinSize(17.dp, 17.dp)
            .padding(horizontal = 4.dp), contentAlignment = Alignment.Center) {
            Text(if (total > 99) stringResource(R.string.inbox_badge_limit) else total.toString(),
                color = onInboxAccent(palette), fontSize = 10.sp, lineHeight = 12.sp, maxLines = 1)
        }
    }
    if (open) InboxSheet(accounts, updated) { open = false }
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
private fun InboxSheet(accounts: List<InboxAccount>, nowMs: Long, dismiss: () -> Unit) {
    val sheetState = rememberBottomSheetState(initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded))
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = sheetState) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp)
            .padding(bottom = 18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(stringResource(R.string.inbox_title), color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 14.sp)
            accounts.forEachIndexed { index, account ->
                if (index > 0) HorizontalDivider(thickness = 1.dp)
                key(account.label) { InboxEntry(account, nowMs) }
            }
        }
    }
}

@Composable
private fun InboxEntry(account: InboxAccount, nowMs: Long) {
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
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        InboxMark(account.app)
        Text(if (account.appName.isBlank()) account.title else stringResource(R.string.inbox_heading,
            account.appName, account.title), modifier = Modifier.weight(1f), fontSize = 14.sp)
        Text(inboxMeta(context, account, nowMs), color = colors.primary, fontSize = 12.sp)
    }
    Column(Modifier.padding(start = 24.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (account.from.isNotEmpty()) Text(stringResource(R.string.inbox_from, account.from.joinToString(", ")),
            color = colors.onSurfaceVariant, fontSize = 12.sp, lineHeight = 18.sp)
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
