package io.github.segfawlt.gravityzilla.app.ui

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Base64
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.InputChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.PendingOutboxPrompt
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.replica.OutboxValidator
import io.github.segfawlt.gravityzilla.wire.AttachmentPayload
import io.github.segfawlt.gravityzilla.wire.PromptDelivery
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val MAX_RAW_ATTACHMENT_BYTES: Int = 10_500_000

@Composable
fun ComposerBar(
    enabled: Boolean,
    draft: String,
    attachments: List<AttachmentPayload>,
    availableCommands: List<String>,
    sessionPhase: SessionPhase?,
    pendingOutbox: PendingOutboxPrompt?,
    onDraftChange: (String) -> Unit,
    onAddAttachment: (AttachmentPayload) -> Unit,
    onAttachmentError: (String) -> Unit,
    onRemoveAttachment: (Int) -> Unit,
    onSendPrompt: (PromptDelivery) -> Unit,
    onCancelTurn: () -> Unit,
    onRetryOutbox: () -> Unit,
    onDismissOutbox: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val dux = LocalDuxColors.current
    val context = LocalContext.current
    val ioScope = rememberCoroutineScope()
    val isWorking = sessionPhase == SessionPhase.WORKING
    var steerWhenWorking by rememberSaveable { mutableStateOf(false) }

    val pickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris: List<Uri> ->
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        ioScope.launch {
            for (uri in uris.take(OutboxValidator.MAX_ATTACHMENTS)) {
                val readResult = withContext(Dispatchers.IO) {
                    readUriAsAttachment(context, uri)
                }
                readResult
                    .onSuccess { onAddAttachment(it) }
                    .onFailure { err ->
                        onAttachmentError(err.message ?: "Could not attach file")
                    }
            }
        }
    }

    val matchingSlashCommands = remember(draft, availableCommands) {
        val trimmed = draft.trimStart()
        if (!trimmed.startsWith("/") || trimmed.contains(' ') || trimmed.contains('\n')) {
            emptyList()
        } else {
            val prefix = trimmed.removePrefix("/").lowercase()
            availableCommands
                .map { it.removePrefix("/") }
                .filter { it.lowercase().startsWith(prefix) }
                .take(8)
        }
    }

    Surface(
        modifier = modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (pendingOutbox != null && pendingOutbox.errorMessage != null) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    color = MaterialTheme.colorScheme.errorContainer,
                    shape = MaterialTheme.shapes.small,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "Send failed (safe retry preserves message ID)",
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.onErrorContainer,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = pendingOutbox.errorMessage,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onErrorContainer,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        TextButton(onClick = onRetryOutbox) {
                            Icon(Icons.Default.Refresh, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(4.dp))
                            Text("Retry")
                        }
                        IconButton(onClick = onDismissOutbox, modifier = Modifier.size(26.dp)) {
                            Icon(Icons.Default.Close, contentDescription = "Dismiss failed send", modifier = Modifier.size(16.dp))
                        }
                    }
                }
            }

            if (matchingSlashCommands.isNotEmpty()) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    shape = MaterialTheme.shapes.small,
                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                ) {
                    LazyColumn(modifier = Modifier.heightIn(max = 168.dp)) {
                        items(matchingSlashCommands, key = { it }) { cmd ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable { onDraftChange("/$cmd ") }
                                    .padding(horizontal = 12.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = "/$cmd",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.primary,
                                )
                            }
                        }
                    }
                }
            }

            if (attachments.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    attachments.forEachIndexed { idx, att ->
                        InputChip(
                            selected = true,
                            onClick = { onRemoveAttachment(idx) },
                            label = {
                                Text(
                                    text = att.filename,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            },
                            trailingIcon = {
                                Icon(
                                    Icons.Default.Close,
                                    contentDescription = "Remove ${att.filename}",
                                    modifier = Modifier.size(15.dp),
                                )
                            },
                        )
                    }
                }
            }

            if (isWorking) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(
                            selected = !steerWhenWorking,
                            onClick = { steerWhenWorking = false },
                            label = { Text("Queue next") },
                        )
                        FilterChip(
                            selected = steerWhenWorking,
                            onClick = { steerWhenWorking = true },
                            label = { Text("Steer now") },
                        )
                    }
                    FilledTonalButton(
                        onClick = onCancelTurn,
                        colors = ButtonDefaults.filledTonalButtonColors(
                            containerColor = dux.alertRed.copy(alpha = 0.2f),
                            contentColor = dux.alertRed,
                        ),
                    ) {
                        Icon(Icons.Default.Stop, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("Stop")
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Bottom,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                IconButton(
                    enabled = enabled && attachments.size < OutboxValidator.MAX_ATTACHMENTS,
                    onClick = { pickerLauncher.launch(arrayOf("*/*")) },
                ) {
                    Icon(
                        imageVector = Icons.Default.AttachFile,
                        contentDescription = "Attach image or file",
                    )
                }

                OutlinedTextField(
                    value = draft,
                    onValueChange = onDraftChange,
                    enabled = enabled,
                    modifier = Modifier.weight(1f),
                    maxLines = 6,
                    placeholder = {
                        Text(
                            when {
                                !enabled -> "Select a session first"
                                isWorking && steerWhenWorking -> "Steer active turn..."
                                isWorking -> "Queue follow-up prompt..."
                                else -> "Send prompt or /command..."
                            },
                        )
                    },
                )

                val canSend = enabled &&
                    pendingOutbox?.sending != true &&
                    (draft.trim().isNotEmpty() || attachments.isNotEmpty())

                FilledIconButton(
                    enabled = canSend,
                    onClick = {
                        val delivery = if (isWorking && steerWhenWorking) {
                            PromptDelivery.STEER_INTERRUPT
                        } else {
                            PromptDelivery.IMMEDIATE_OR_QUEUE
                        }
                        onSendPrompt(delivery)
                    },
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Filled.Send,
                        contentDescription = "Send prompt",
                    )
                }
            }
        }
    }
}

private fun readUriAsAttachment(context: Context, uri: Uri): Result<AttachmentPayload> = runCatching {
    val resolver = context.contentResolver
    val mimeType = resolver.getType(uri)?.takeIf { it.isNotBlank() } ?: "application/octet-stream"
    var displayName = uri.lastPathSegment?.substringAfterLast('/')?.takeIf { it.isNotBlank() } ?: "attachment"

    resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)
        ?.use { cursor ->
            if (cursor.moveToFirst()) {
                val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                    cursor.getString(nameIdx)?.takeIf { it.isNotBlank() }?.let { displayName = it }
                }
                val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                    val rawSize = cursor.getLong(sizeIdx)
                    if (rawSize > MAX_RAW_ATTACHMENT_BYTES) {
                        throw IllegalArgumentException("\"$displayName\" exceeds 14 MB wire limit")
                    }
                }
            }
        }

    val rawBytes = resolver.openInputStream(uri)?.use { stream ->
        val out = ByteArrayOutputStream()
        val buf = ByteArray(16 * 1024)
        var total = 0
        while (true) {
            val read = stream.read(buf)
            if (read < 0) break
            total += read
            if (total > MAX_RAW_ATTACHMENT_BYTES) {
                throw IllegalArgumentException("\"$displayName\" exceeds 14 MB wire limit")
            }
            out.write(buf, 0, read)
        }
        out.toByteArray()
    } ?: throw IllegalArgumentException("Could not read \"$displayName\"")

    val encoded = Base64.encodeToString(rawBytes, Base64.NO_WRAP)
    if (encoded.length > OutboxValidator.MAX_BASE64_UTF8_BYTES) {
        throw IllegalArgumentException("\"$displayName\" exceeds 14 MB base64 wire limit")
    }
    AttachmentPayload(
        filename = displayName,
        mimeType = mimeType,
        base64Data = encoded,
    )
}
