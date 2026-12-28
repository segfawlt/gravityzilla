package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.GeminiWebStatus
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.ToolCallView

@Composable
fun SessionTranscriptTab(
    detail: SessionDetailEnvelope?,
    liveThinkingMsgId: String?,
    loadingDetail: Boolean,
    loadingOlder: Boolean,
    onLoadOlder: () -> Unit,
    onCopiedNotice: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (loadingDetail && detail == null) {
        Box(modifier = modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator()
        }
        return
    }
    if (detail == null) {
        Box(modifier = modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
            Text(
                text = "Select or create a session from the drawer to begin.",
                style = MaterialTheme.typography.bodyLarge,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        return
    }

    val listState = rememberLazyListState()
    val messages = detail.messages
    var prependAnchor by remember { mutableStateOf<Pair<String, Int>?>(null) }

    // Preserve first-visible item key and scroll pixel offset across before_id pagination prepends
    LaunchedEffect(messages.size, messages.firstOrNull()?.id) {
        val anchor = prependAnchor
        if (anchor != null) {
            val idx = messages.indexOfFirst { it.id == anchor.first }
            if (idx >= 0) {
                val listHeaderOffset = if (detail.hasOlder) 1 else 0
                listState.scrollToItem(idx + listHeaderOffset, anchor.second)
            }
            prependAnchor = null
        } else if (messages.isNotEmpty()) {
            val nearBottom = !listState.canScrollForward ||
                (listState.layoutInfo.totalItemsCount -
                    (listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0)) <= 3
            if (nearBottom) {
                listState.scrollToItem((listState.layoutInfo.totalItemsCount - 1).coerceAtLeast(0))
            }
        }
    }

    Column(modifier = modifier.fillMaxSize()) {
        detail.summary.gwStatus?.takeIf { it.subagentsTotal > 0 }?.let { gw ->
            SubagentStatusStrip(gw = gw)
        }

        LazyColumn(
            state = listState,
            modifier = Modifier.weight(1f).fillMaxWidth(),
            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (detail.hasOlder) {
                item(key = "load_older_header") {
                    Box(modifier = Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                        OutlinedButton(
                            enabled = !loadingOlder,
                            onClick = {
                                val firstMsgId = messages.firstOrNull()?.id
                                if (firstMsgId != null) {
                                    prependAnchor = firstMsgId to listState.firstVisibleItemScrollOffset
                                }
                                onLoadOlder()
                            },
                        ) {
                            if (loadingOlder) {
                                CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                Spacer(Modifier.width(8.dp))
                            }
                            Text("Load earlier messages")
                        }
                    }
                }
            }

            if (messages.isEmpty()) {
                item(key = "empty_session_hint") {
                    Surface(
                        color = MaterialTheme.colorScheme.surfaceContainerLow,
                        shape = MaterialTheme.shapes.medium,
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                    ) {
                        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = detail.summary.title.ifBlank { "Ready" },
                                style = MaterialTheme.typography.titleSmall,
                            )
                            Text(
                                text = detail.summary.cwd,
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Text(
                                text = "Send a prompt below to start working in this directory.",
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }

            items(messages, key = { it.id }) { msg ->
                TranscriptMessageItem(
                    message = msg,
                    isLiveThinking = liveThinkingMsgId == msg.id,
                    mode = detail.summary.mode,
                    onCopiedNotice = onCopiedNotice,
                )
            }

            if (detail.summary.queuedPrompts.isNotEmpty()) {
                item(key = "queued_prompts_footer") {
                    QueuedPromptsStrip(queuedPrompts = detail.summary.queuedPrompts)
                }
            }
        }
    }
}

@Composable
private fun SubagentStatusStrip(gw: GeminiWebStatus) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (gw.subagentsRunning > 0) {
                CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
            }
            Text(
                text = "${gw.phase.ifBlank { "Subagents" }}: ${gw.subagentsRunning}/${gw.subagentsTotal} active (${gw.stepsCount} steps)",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.secondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun QueuedPromptsStrip(queuedPrompts: List<String>) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
    ) {
        Column(modifier = Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
                text = "Queued prompts (${queuedPrompts.size})",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.secondary,
            )
            queuedPrompts.forEachIndexed { idx, prompt ->
                Text(
                    text = "${idx + 1}. $prompt",
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
fun TranscriptMessageItem(
    message: ChatMessage,
    isLiveThinking: Boolean,
    mode: PermissionMode,
    onCopiedNotice: (String) -> Unit,
) {
    val dux = LocalDuxColors.current
    when (message.role) {
        MessageRole.USER -> {
            val accentColor = when {
                message.isRecovered -> dux.ruleBorder
                mode == PermissionMode.AUTO -> MaterialTheme.colorScheme.primary
                mode == PermissionMode.PLAN -> dux.alertAmber
                else -> MaterialTheme.colorScheme.secondary
            }
            Surface(
                modifier = Modifier.fillMaxWidth(),
                color = MaterialTheme.colorScheme.surfaceContainer,
                shape = MaterialTheme.shapes.medium,
                border = BorderStroke(1.dp, accentColor.copy(alpha = 0.45f)),
            ) {
                SelectionContainer {
                    Text(
                        text = message.text,
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        style = MaterialTheme.typography.bodyLarge,
                    )
                }
            }
        }

        MessageRole.ASSISTANT,
        MessageRole.TOOL,
        MessageRole.SYSTEM -> {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (!message.thought.isNullOrBlank()) {
                    ReasoningCard(
                        thought = message.thought!!,
                        isLiveThinking = isLiveThinking,
                    )
                }

                if (message.toolCalls.isNotEmpty()) {
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        for (tc in message.toolCalls) {
                            ToolCallCard(toolCall = tc, onCopiedNotice = onCopiedNotice)
                        }
                    }
                }

                if (message.text.isNotBlank()) {
                    MarkdownMessageBlocks(
                        markdown = message.text,
                        onCopiedNotice = onCopiedNotice,
                    )
                } else if (isLiveThinking || (message.thought.isNullOrBlank() && message.toolCalls.isEmpty())) {
                    Text(
                        text = "Working...",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

@Composable
fun ReasoningCard(
    thought: String,
    isLiveThinking: Boolean,
) {
    val dux = LocalDuxColors.current
    var manualExpanded by rememberSaveable(thought.take(24)) { mutableStateOf(false) }
    val expanded = isLiveThinking || manualExpanded
    val headerColor = if (isLiveThinking) dux.alertAmber else MaterialTheme.colorScheme.onSurfaceVariant

    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .semantics {
                stateDescription = if (expanded) "Expanded reasoning" else "Collapsed reasoning"
            },
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(
            width = 1.dp,
            color = if (isLiveThinking) dux.alertAmber.copy(alpha = 0.6f) else MaterialTheme.colorScheme.outline,
        ),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { manualExpanded = !expanded }
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    if (isLiveThinking) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(12.dp),
                            strokeWidth = 2.dp,
                            color = dux.alertAmber,
                        )
                    }
                    Text(
                        text = if (isLiveThinking) {
                            "Thinking..."
                        } else {
                            thought.lineSequence().firstOrNull { it.isNotBlank() }?.trim() ?: "Reasoning trace"
                        },
                        style = MaterialTheme.typography.labelMedium,
                        color = headerColor,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Icon(
                    imageVector = if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                    contentDescription = if (expanded) "Collapse reasoning" else "Expand reasoning",
                    tint = headerColor,
                    modifier = Modifier.size(18.dp),
                )
            }
            AnimatedVisibility(visible = expanded) {
                SelectionContainer {
                    Text(
                        text = thought.trim(),
                        modifier = Modifier.padding(start = 10.dp, end = 10.dp, bottom = 10.dp),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

@Composable
fun ToolCallCard(
    toolCall: ToolCallView,
    onCopiedNotice: (String) -> Unit,
) {
    val dux = LocalDuxColors.current
    var expanded by rememberSaveable(toolCall.id) { mutableStateOf(toolCall.expanded) }
    val clipboard = LocalClipboardManager.current
    val isRunning = toolCall.status.equals("running", ignoreCase = true) ||
        toolCall.status.equals("pending", ignoreCase = true)
    val isError = toolCall.status.equals("error", ignoreCase = true) ||
        toolCall.status.equals("failed", ignoreCase = true) ||
        !toolCall.errorPreview.isNullOrBlank()

    val verb = if (isRunning) {
        toolCall.verbActive.ifBlank { "Running" }
    } else {
        toolCall.verbDone.ifBlank { toolCall.kind.ifBlank { "Tool" } }
    }
    val hasDetails = !toolCall.rawOutput.isNullOrBlank() || !toolCall.errorPreview.isNullOrBlank()

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(
            1.dp,
            if (isError) dux.alertRed.copy(alpha = 0.6f) else MaterialTheme.colorScheme.outline,
        ),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable(enabled = hasDetails) { expanded = !expanded }
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHighest,
                    shape = MaterialTheme.shapes.extraSmall,
                ) {
                    Text(
                        text = toolCall.badgeGlyph.ifBlank { "•" },
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (isError) dux.alertRed else MaterialTheme.colorScheme.primary,
                    )
                }

                Column(modifier = Modifier.weight(1f)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = verb,
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = buildString {
                                append(toolCall.target)
                                toolCall.lineRange?.takeIf { it.isNotBlank() }?.let { append(":$it") }
                            },
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    toolCall.errorPreview?.takeIf { it.isNotBlank() }?.let { err ->
                        Text(
                            text = err,
                            style = MaterialTheme.typography.bodySmall,
                            color = dux.alertRed,
                            maxLines = if (expanded) 6 else 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                if (toolCall.added > 0 || toolCall.removed > 0) {
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        if (toolCall.added > 0) {
                            Text(
                                text = "+${toolCall.added}",
                                style = MaterialTheme.typography.labelSmall,
                                color = dux.alertGreen,
                            )
                        }
                        if (toolCall.removed > 0) {
                            Text(
                                text = "-${toolCall.removed}",
                                style = MaterialTheme.typography.labelSmall,
                                color = dux.alertRed,
                            )
                        }
                    }
                }

                if (isRunning) {
                    CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                } else if (hasDetails) {
                    Icon(
                        imageVector = if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                        contentDescription = if (expanded) "Collapse tool output" else "Expand tool output",
                        modifier = Modifier.size(18.dp),
                    )
                }
            }

            AnimatedVisibility(visible = expanded && !toolCall.rawOutput.isNullOrBlank()) {
                val raw = toolCall.rawOutput.orEmpty()
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(dux.codeSurface)
                        .padding(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = if (looksLikeUnifiedDiff(raw)) "Diff preview" else "Output",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        IconButton(
                            onClick = {
                                clipboard.setText(AnnotatedString(raw))
                                onCopiedNotice("Copied tool output")
                            },
                            modifier = Modifier.size(24.dp),
                        ) {
                            Icon(
                                Icons.Default.ContentCopy,
                                contentDescription = "Copy output",
                                modifier = Modifier.size(14.dp),
                            )
                        }
                    }
                    Spacer(Modifier.height(4.dp))
                    DiffOrCodeBody(raw = raw)
                }
            }
        }
    }
}

private fun looksLikeUnifiedDiff(text: String): Boolean =
    text.contains("@@ ") || text.lineSequence().any { it.startsWith("+++ ") || it.startsWith("--- ") }

@Composable
private fun DiffOrCodeBody(raw: String) {
    val dux = LocalDuxColors.current
    val lines = remember(raw) { raw.lines().take(240) }
    val isDiff = remember(raw) { looksLikeUnifiedDiff(raw) }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState()),
    ) {
        SelectionContainer {
            Column {
                for (line in lines) {
                    val lineBg = when {
                        !isDiff -> androidx.compose.ui.graphics.Color.Transparent
                        line.startsWith("+") && !line.startsWith("+++") -> dux.diffAddedBg
                        line.startsWith("-") && !line.startsWith("---") -> dux.diffRemovedBg
                        else -> androidx.compose.ui.graphics.Color.Transparent
                    }
                    val lineFg = when {
                        !isDiff -> MaterialTheme.colorScheme.onSurface
                        line.startsWith("+") && !line.startsWith("+++") -> dux.alertGreen
                        line.startsWith("-") && !line.startsWith("---") -> dux.alertRed
                        line.startsWith("@@") -> MaterialTheme.colorScheme.secondary
                        else -> MaterialTheme.colorScheme.onSurface
                    }
                    Text(
                        text = line,
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(lineBg)
                            .padding(horizontal = 4.dp, vertical = 1.dp),
                        style = MaterialTheme.typography.labelSmall,
                        color = lineFg,
                    )
                }
            }
        }
    }
}

private sealed interface MdSegment {
    data class Prose(val text: String) : MdSegment
    data class CodeFence(val lang: String, val code: String) : MdSegment
}

private fun splitMarkdownFences(raw: String): List<MdSegment> {
    val segments = mutableListOf<MdSegment>()
    val lines = raw.lines()
    var i = 0
    val proseBuf = StringBuilder()

    fun flushProse() {
        val text = proseBuf.toString().trim('\n')
        if (text.isNotBlank()) {
            segments.add(MdSegment.Prose(text))
        }
        proseBuf.clear()
    }

    while (i < lines.size) {
        val line = lines[i]
        val trimmed = line.trimStart()
        if (trimmed.startsWith("```")) {
            flushProse()
            val lang = trimmed.removePrefix("```").trim()
            i++
            val codeBuf = StringBuilder()
            while (i < lines.size && !lines[i].trimStart().startsWith("```")) {
                if (codeBuf.isNotEmpty()) codeBuf.append('\n')
                codeBuf.append(lines[i])
                i++
            }
            segments.add(MdSegment.CodeFence(lang = lang, code = codeBuf.toString()))
            if (i < lines.size) i++
        } else {
            if (proseBuf.isNotEmpty()) proseBuf.append('\n')
            proseBuf.append(line)
            i++
        }
    }
    flushProse()
    return segments
}

@Composable
fun MarkdownMessageBlocks(
    markdown: String,
    onCopiedNotice: (String) -> Unit,
) {
    val dux = LocalDuxColors.current
    val clipboard = LocalClipboardManager.current
    val segments = remember(markdown) { splitMarkdownFences(markdown) }
    val codeSpanColor = MaterialTheme.colorScheme.primary
    val codeSpanBg = dux.codeSurface

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (seg in segments) {
            when (seg) {
                is MdSegment.Prose -> {
                    val annotated = remember(seg.text, codeSpanColor, codeSpanBg) {
                        formatInlineMarkdown(seg.text, codeSpanColor, codeSpanBg)
                    }
                    SelectionContainer {
                        Text(
                            text = annotated,
                            style = MaterialTheme.typography.bodyLarge,
                            color = MaterialTheme.colorScheme.onBackground,
                        )
                    }
                }
                is MdSegment.CodeFence -> {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        color = dux.codeSurface,
                        shape = MaterialTheme.shapes.small,
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                    ) {
                        Column(modifier = Modifier.padding(10.dp)) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = seg.lang.ifBlank { "code" },
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                IconButton(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(seg.code))
                                        onCopiedNotice("Copied code block")
                                    },
                                    modifier = Modifier.size(24.dp),
                                ) {
                                    Icon(
                                        Icons.Default.ContentCopy,
                                        contentDescription = "Copy code block",
                                        modifier = Modifier.size(14.dp),
                                    )
                                }
                            }
                            Spacer(Modifier.height(4.dp))
                            Box(modifier = Modifier.horizontalScroll(rememberScrollState())) {
                                SelectionContainer {
                                    Text(
                                        text = seg.code,
                                        style = MaterialTheme.typography.labelSmall,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun formatInlineMarkdown(
    text: String,
    codeFg: androidx.compose.ui.graphics.Color,
    codeBg: androidx.compose.ui.graphics.Color,
): AnnotatedString = buildAnnotatedString {
    var i = 0
    while (i < text.length) {
        when {
            text.startsWith("**", i) -> {
                val close = text.indexOf("**", i + 2)
                if (close > i + 2) {
                    withStyle(SpanStyle(fontWeight = FontWeight.Bold)) {
                        append(text.substring(i + 2, close))
                    }
                    i = close + 2
                } else {
                    append(text[i])
                    i++
                }
            }
            text[i] == '`' -> {
                val close = text.indexOf('`', i + 1)
                if (close > i + 1 && !text.substring(i + 1, close).contains('\n')) {
                    withStyle(
                        SpanStyle(
                            fontFamily = FontFamily.Monospace,
                            color = codeFg,
                            background = codeBg,
                        ),
                    ) {
                        append(text.substring(i + 1, close))
                    }
                    i = close + 1
                } else {
                    append(text[i])
                    i++
                }
            }
            else -> {
                append(text[i])
                i++
            }
        }
    }
}
