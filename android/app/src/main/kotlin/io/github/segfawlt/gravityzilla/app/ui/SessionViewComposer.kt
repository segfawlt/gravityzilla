// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Base64
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.PendingOutboxPrompt
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSearchField
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeSheetHandle
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.ProviderIcon
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.fileIconByName
import io.github.segfawlt.gravityzilla.ui.motion.motionPressable
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.wire.AttachmentPayload
import io.github.segfawlt.gravityzilla.wire.EffortLevel
import io.github.segfawlt.gravityzilla.wire.ModelEntry
import io.github.segfawlt.gravityzilla.wire.PromptDelivery
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream

private const val MAX_ATTACHMENTS = 4
private const val MAX_TOTAL_ATTACHMENT_BYTES = 14L * 1024L * 1024L
private const val ATTACHMENT_CHUNK_BYTES = 8 * 1024

@Composable
fun SessionViewComposer(
    sessionId: String?,
    draft: String,
    attachments: List<AttachmentPayload>,
    availableCommands: List<String>,
    models: List<ModelEntry>,
    pinnedModelIds: List<String>,
    activeModelId: String?,
    activeModelName: String,
    activeProviderSlug: String,
    activeEffort: EffortLevel?,
    isWorking: Boolean,
    pendingOutbox: PendingOutboxPrompt?,
    onDraftChange: (String) -> Unit,
    onAddAttachment: (AttachmentPayload) -> Unit,
    onRemoveAttachment: (Int) -> Unit,
    onAttachmentError: (String) -> Unit,
    onSend: (PromptDelivery) -> Unit,
    onCancelTurn: () -> Unit,
    onRetryOutbox: () -> Unit,
    onDismissOutbox: () -> Unit,
    onOpenBtw: () -> Unit,
    onSelectModel: (modelId: String?, effort: EffortLevel?) -> Unit,
    onTogglePinModel: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var delivery by remember { mutableStateOf(PromptDelivery.STEER_INTERRUPT) }
    var showPicker by remember { mutableStateOf(false) }
    var showAttachMenu by remember { mutableStateOf(false) }

    var tfv by remember(sessionId) {
        mutableStateOf(TextFieldValue(text = draft, selection = TextRange(draft.length)))
    }
    var lastEmittedDraft by remember(sessionId) { mutableStateOf(draft) }
    LaunchedEffect(sessionId, draft) {
        if (draft != lastEmittedDraft && tfv.text != draft) {
            lastEmittedDraft = draft
            tfv = TextFieldValue(
                text = draft,
                selection = if (draft.isEmpty()) {
                    TextRange.Zero
                } else {
                    TextRange(tfv.selection.start.coerceIn(0, draft.length), tfv.selection.end.coerceIn(0, draft.length))
                },
            )
        }
    }

    val slashToken = remember(tfv.text, tfv.selection.end) {
        extractSlashTokenBeforeCursor(tfv.text, tfv.selection.end)
    }
    val commandSuggestions = remember(slashToken, availableCommands) {
        if (slashToken == null) {
            emptyList()
        } else {
            val q = slashToken.query.lowercase()
            (listOf("btw") + availableCommands.map { it.removePrefix("/") })
                .distinct()
                .filter { it.lowercase().contains(q) }
                .take(6)
        }
    }

    fun handlePickedUri(uri: Uri?) {
        if (uri == null || attachments.size >= MAX_ATTACHMENTS) return
        val currentBytes = attachments.sumOf { it.base64Data.length.toLong() * 3L / 4L }
        val remainingBudget = (MAX_TOTAL_ATTACHMENT_BYTES - currentBytes).coerceAtLeast(0L)
        if (remainingBudget <= 0L) {
            onAttachmentError("Attachment limit reached (14 MB max).")
            return
        }
        scope.launch {
            val loaded = withContext(Dispatchers.IO) {
                readAttachmentFromUri(context, uri, remainingBudget)
            }
            if (loaded != null) {
                onAddAttachment(loaded)
            } else {
                onAttachmentError("Attachment exceeds remaining 14 MB budget or could not be read.")
            }
        }
    }

    val filePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri: Uri? -> handlePickedUri(uri) }

    val imagePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent(),
    ) { uri: Uri? -> handlePickedUri(uri) }

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (pendingOutbox?.errorMessage != null) {
            val errShape = RoundedCornerShape(OpenCodeRadius.control)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(errShape)
                    .background(colors.destructive.copy(alpha = 0.12f))
                    .openCodeHairline(errShape)
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.ExclamationmarkTriangle,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.destructive,
                )
                Text(
                    text = pendingOutbox.errorMessage,
                    style = OpenCodeTextStyles.caption2,
                    color = colors.destructive,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                OpenCodeSecondaryButton(onClick = onRetryOutbox) { Text("Retry") }
                OpenCodeIcon(
                    symbol = SFSymbol.Xmark,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.secondaryText,
                    modifier = Modifier.clickable { onDismissOutbox() },
                )
            }
        }

        AnimatedVisibility(visible = commandSuggestions.isNotEmpty() && slashToken != null) {
            val popShape = RoundedCornerShape(OpenCodeRadius.card)
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(popShape)
                    .background(colors.groupedCard)
                    .openCodeHairline(popShape)
                    .padding(vertical = 4.dp),
            ) {
                commandSuggestions.forEach { cmd ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                val token = slashToken ?: return@clickable
                                if (cmd == "btw") {
                                    val updated = tfv.text.removeRange(token.startIndex, token.endIndex)
                                    lastEmittedDraft = updated
                                    tfv = TextFieldValue(updated, TextRange(token.startIndex.coerceAtMost(updated.length)))
                                    onDraftChange(updated)
                                    onOpenBtw()
                                } else {
                                    val replacement = "/$cmd "
                                    val updated = tfv.text.replaceRange(token.startIndex, token.endIndex, replacement)
                                    val cursor = token.startIndex + replacement.length
                                    lastEmittedDraft = updated
                                    tfv = TextFieldValue(updated, TextRange(cursor))
                                    onDraftChange(updated)
                                }
                            }
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OpenCodeIcon(
                            symbol = if (cmd == "btw") SFSymbol.BubbleLeft else SFSymbol.AppleTerminal,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.accent,
                        )
                        Text(
                            text = "/$cmd",
                            style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
                            color = colors.text,
                        )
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
                    val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                    val iconKey = remember(att.filename) { fileIconByName(att.filename) }
                    Row(
                        modifier = Modifier
                            .clip(chipShape)
                            .background(colors.codeBand)
                            .openCodeHairline(chipShape)
                            .padding(horizontal = 8.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        OpenCodeIcon(
                            symbol = mapFileIconToSymbol(iconKey),
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.secondaryText,
                        )
                        Text(
                            text = att.filename,
                            style = OpenCodeTextStyles.caption2,
                            color = colors.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        OpenCodeIcon(
                            symbol = SFSymbol.Xmark,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.secondaryText,
                            modifier = Modifier.clickable { onRemoveAttachment(idx) },
                        )
                    }
                }
            }
        }

        val pillShape = RoundedCornerShape(OpenCodeRadius.panel)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(pillShape)
                .background(colors.groupedCard)
                .openCodeHairline(pillShape)
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            BasicTextField(
                value = tfv,
                onValueChange = { next ->
                    lastEmittedDraft = next.text
                    tfv = next
                    onDraftChange(next.text)
                },
                textStyle = OpenCodeTextStyles.body.copy(color = colors.text),
                cursorBrush = SolidColor(colors.accent),
                maxLines = 6,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 24.dp),
                decorationBox = { inner ->
                    Box {
                        if (tfv.text.isEmpty()) {
                            Text(
                                text = "Ask anything, or type / for commands...",
                                style = OpenCodeTextStyles.body,
                                color = colors.secondaryText,
                            )
                        }
                        inner()
                    }
                },
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Box {
                    Box(
                        modifier = Modifier
                            .size(30.dp)
                            .clip(CircleShape)
                            .background(colors.codeBand)
                            .clickable(enabled = attachments.size < MAX_ATTACHMENTS) {
                                showAttachMenu = true
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        OpenCodeIcon(
                            symbol = SFSymbol.Plus,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = if (attachments.size < MAX_ATTACHMENTS) colors.text else colors.secondaryText,
                        )
                    }
                    DropdownMenu(
                        expanded = showAttachMenu,
                        onDismissRequest = { showAttachMenu = false },
                        containerColor = colors.groupedCard,
                    ) {
                        DropdownMenuItem(
                            text = { Text("Attach image", color = colors.text) },
                            leadingIcon = {
                                OpenCodeIcon(
                                    symbol = SFSymbol.Photo,
                                    contentDescription = null,
                                    size = OpenCodeIconSize.Small.dp,
                                    tint = colors.text,
                                )
                            },
                            onClick = {
                                showAttachMenu = false
                                imagePicker.launch("image/*")
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("Attach file", color = colors.text) },
                            leadingIcon = {
                                OpenCodeIcon(
                                    symbol = SFSymbol.Paperclip,
                                    contentDescription = null,
                                    size = OpenCodeIconSize.Small.dp,
                                    tint = colors.text,
                                )
                            },
                            onClick = {
                                showAttachMenu = false
                                filePicker.launch(arrayOf("*/*"))
                            },
                        )
                    }
                }

                OnePickerChip(
                    providerSlug = activeProviderSlug,
                    modelLabel = activeModelName.ifBlank { "Model" },
                    effortLabel = activeEffort?.name?.lowercase()?.replaceFirstChar { it.uppercase() },
                    onClick = { showPicker = true },
                )

                val deliveryShape = RoundedCornerShape(OpenCodeRadius.control)
                Text(
                    text = if (delivery == PromptDelivery.STEER_INTERRUPT) "Steer" else "Queue",
                    style = OpenCodeTextStyles.caption2,
                    color = colors.secondaryText,
                    modifier = Modifier
                        .clip(deliveryShape)
                        .background(colors.codeBand)
                        .clickable {
                            delivery = if (delivery == PromptDelivery.STEER_INTERRUPT) {
                                PromptDelivery.IMMEDIATE_OR_QUEUE
                            } else {
                                PromptDelivery.STEER_INTERRUPT
                            }
                        }
                        .padding(horizontal = 8.dp, vertical = 5.dp),
                )

                Spacer(modifier = Modifier.weight(1f))

                if (isWorking) {
                    Box(
                        modifier = Modifier
                            .motionPressable(remember { androidx.compose.foundation.interaction.MutableInteractionSource() })
                            .size(32.dp)
                            .clip(CircleShape)
                            .background(colors.destructive)
                            .clickable { onCancelTurn() },
                        contentAlignment = Alignment.Center,
                    ) {
                        OpenCodeIcon(
                            symbol = SFSymbol.StopFill,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.canvas,
                        )
                    }
                } else {
                    val canSend = draft.isNotBlank() || attachments.isNotEmpty()
                    Box(
                        modifier = Modifier
                            .motionPressable(remember { androidx.compose.foundation.interaction.MutableInteractionSource() })
                            .size(32.dp)
                            .clip(CircleShape)
                            .background(if (canSend) colors.accent else colors.codeBand)
                            .clickable(enabled = canSend) { onSend(delivery) },
                        contentAlignment = Alignment.Center,
                    ) {
                        OpenCodeIcon(
                            symbol = SFSymbol.ArrowUp,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = if (canSend) colors.canvas else colors.secondaryText,
                        )
                    }
                }
            }
        }
    }

    if (showPicker) {
        OnePickerSheet(
            models = models,
            pinnedModelIds = pinnedModelIds,
            activeModelId = activeModelId,
            activeEffort = activeEffort,
            onDismiss = { showPicker = false },
            onSelectModel = { id, eff ->
                onSelectModel(id, eff)
                if (id != null) {
                    showPicker = false
                }
            },
            onTogglePin = onTogglePinModel,
        )
    }
}

@Composable
private fun OnePickerChip(
    providerSlug: String,
    modelLabel: String,
    effortLabel: String?,
    onClick: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    Row(
        modifier = Modifier
            .openCodeTapTarget()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape)
            .semantics(mergeDescendants = true) { role = Role.Button }
            .clickable { onClick() }
            .padding(horizontal = 8.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (providerSlug.isNotBlank()) {
            ProviderIcon(providerID = providerSlug, modifier = Modifier.size(14.dp))
        }
        Text(
            text = if (effortLabel != null) "$modelLabel · $effortLabel" else modelLabel,
            style = OpenCodeTextStyles.caption2,
            color = colors.text,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.widthIn(max = 136.dp),
        )
        OpenCodeIcon(
            symbol = SFSymbol.ChevronDown,
            contentDescription = null,
            size = OpenCodeIconSize.Small.dp,
            tint = colors.secondaryText,
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun OnePickerSheet(
    models: List<ModelEntry>,
    pinnedModelIds: List<String>,
    activeModelId: String?,
    activeEffort: EffortLevel?,
    onDismiss: () -> Unit,
    onSelectModel: (String?, EffortLevel?) -> Unit,
    onTogglePin: (String) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    var query by rememberSaveable { mutableStateOf("") }
    var selectedEffort by remember(activeEffort) { mutableStateOf(activeEffort) }
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    val filtered = remember(models, query, pinnedModelIds) {
        val q = query.trim().lowercase()
        val matching = if (q.isEmpty()) {
            models
        } else {
            models.filter {
                it.name.lowercase().contains(q) ||
                    it.id.lowercase().contains(q) ||
                    it.effectiveProviderSlug().lowercase().contains(q)
            }
        }
        matching
            .distinctBy { it.canonicalKey() }
            .sortedByDescending { it.id in pinnedModelIds || it.canonicalKey() in pinnedModelIds }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.groupedCard,
        dragHandle = { OpenCodeSheetHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = "Model & Effort",
                style = OpenCodeTextStyles.headline,
                color = colors.text,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                EffortLevel.entries.forEach { effort ->
                    val isSelected = effort == selectedEffort
                    val shape = RoundedCornerShape(OpenCodeRadius.control)
                    Text(
                        text = effort.name.lowercase().replaceFirstChar { it.uppercase() },
                        style = OpenCodeTextStyles.caption2,
                        color = if (isSelected) colors.accent else colors.secondaryText,
                        modifier = Modifier
                            .openCodeTapTarget()
                            .clip(shape)
                            .background(if (isSelected) colors.accent.copy(alpha = 0.16f) else colors.codeBand)
                            .openCodeHairline(shape)
                            .semantics {
                                role = Role.RadioButton
                                selected = isSelected
                            }
                            .clickable {
                                selectedEffort = effort
                                onSelectModel(null, effort)
                            }
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }

            OpenCodeSearchField(
                value = query,
                onValueChange = { query = it },
                placeholder = "Search models...",
                modifier = Modifier.fillMaxWidth(),
            )

            LazyColumn(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 320.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                items(items = filtered, key = { it.canonicalKey() }) { model ->
                    val selected = model.id == activeModelId || model.canonicalKey() == activeModelId
                    val pinned = model.id in pinnedModelIds || model.canonicalKey() in pinnedModelIds
                    val rowShape = RoundedCornerShape(OpenCodeRadius.control)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(rowShape)
                            .background(if (selected) colors.accent.copy(alpha = 0.14f) else colors.canvas)
                            .clickable { onSelectModel(model.id, selectedEffort) }
                            .padding(horizontal = 10.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        ProviderIcon(providerID = model.effectiveProviderSlug(), modifier = Modifier.size(18.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = model.name.ifBlank { model.id },
                                style = OpenCodeTextStyles.subheadline,
                                color = colors.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = model.effectiveProviderSlug(),
                                style = OpenCodeTextStyles.caption2,
                                color = colors.secondaryText,
                            )
                        }
                        OpenCodeIcon(
                            symbol = if (pinned) SFSymbol.PinFill else SFSymbol.Pin,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = if (pinned) colors.accent else colors.secondaryText,
                            modifier = Modifier.clickable { onTogglePin(model.id) },
                        )
                    }
                }
            }
        }
    }
}

private data class SlashToken(
    val startIndex: Int,
    val endIndex: Int,
    val query: String,
)

private fun extractSlashTokenBeforeCursor(text: String, cursor: Int): SlashToken? {
    val safeCursor = cursor.coerceIn(0, text.length)
    var tokenStart = safeCursor
    while (tokenStart > 0 && !text[tokenStart - 1].isWhitespace()) {
        tokenStart--
    }
    if (tokenStart >= safeCursor || text[tokenStart] != '/') return null
    val query = text.substring(tokenStart + 1, safeCursor)
    return SlashToken(startIndex = tokenStart, endIndex = safeCursor, query = query)
}

private fun mapFileIconToSymbol(iconKey: String?): SFSymbol = when (iconKey?.lowercase()) {
    "kotlin", "rust", "python", "typescript", "javascript", "java", "go", "c", "cpp" ->
        SFSymbol.ChevronLeftForwardslashChevronRight
    "shell", "console", "docker" -> SFSymbol.AppleTerminal
    "image", "svg" -> SFSymbol.Photo
    "json", "yaml", "toml", "tune" -> SFSymbol.SliderHorizontal3
    null, "" -> SFSymbol.Doc
    else -> SFSymbol.DocText
}

private fun readAttachmentFromUri(
    context: Context,
    uri: Uri,
    remainingBudgetBytes: Long,
): AttachmentPayload? = runCatching {
    if (remainingBudgetBytes <= 0L) return@runCatching null
    val resolver = context.contentResolver
    var displayName = "attachment"
    var reportedSize = -1L
    resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) {
            val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (nameIdx >= 0) displayName = cursor.getString(nameIdx) ?: displayName
            val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
            if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) reportedSize = cursor.getLong(sizeIdx)
        }
    }
    if (reportedSize > remainingBudgetBytes) return@runCatching null
    val out = ByteArrayOutputStream()
    val buffer = ByteArray(ATTACHMENT_CHUNK_BYTES)
    var totalRead = 0L
    val stream = resolver.openInputStream(uri) ?: return@runCatching null
    stream.use { input ->
        while (true) {
            val read = input.read(buffer)
            if (read <= 0) break
            totalRead += read.toLong()
            if (totalRead > remainingBudgetBytes) return@runCatching null
            out.write(buffer, 0, read)
        }
    }
    val mime = resolver.getType(uri) ?: "application/octet-stream"
    AttachmentPayload(
        filename = displayName,
        mimeType = mime,
        base64Data = Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP),
    )
}.getOrNull()
