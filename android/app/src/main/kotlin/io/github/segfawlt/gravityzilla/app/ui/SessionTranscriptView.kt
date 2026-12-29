// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeSpacing
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.markdown.DiffPreview
import io.github.segfawlt.gravityzilla.ui.markdown.MarkdownBlocksView
import io.github.segfawlt.gravityzilla.ui.motion.motionPressable
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.ui.readableColumn
import kotlinx.coroutines.launch

@Composable
fun SessionTranscriptView(
    transcript: OpenCodeTranscriptSlice,
    errorText: String?,
    onLoadOlder: () -> Unit,
    modifier: Modifier = Modifier,
    sessionId: String? = null,
    unreadDone: Boolean = false,
    listState: LazyListState = remember(sessionId) { LazyListState() },
) {
    val colors = OpenCodeTheme.colors
    val scope = rememberCoroutineScope()
    val entries = remember(transcript.entries) { transcript.entries.distinctBy { it.stableKey } }

    val isNearBottom by remember(listState) {
        derivedStateOf {
            val layoutInfo = listState.layoutInfo
            val lastVisible = layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            val total = layoutInfo.totalItemsCount
            total == 0 || lastVisible >= total - 2
        }
    }

    var seenCount by remember(sessionId) { mutableIntStateOf(entries.size) }
    var prevFirstKey by remember(sessionId) { mutableStateOf(entries.firstOrNull()?.stableKey) }
    var prevLastKey by remember(sessionId) { mutableStateOf(entries.lastOrNull()?.stableKey) }
    var prevSize by remember(sessionId) { mutableIntStateOf(entries.size) }

    LaunchedEffect(sessionId, entries.size, entries.firstOrNull()?.stableKey, entries.lastOrNull()?.stableKey) {
        val firstKey = entries.firstOrNull()?.stableKey
        val lastKey = entries.lastOrNull()?.stableKey
        val prepended = entries.size > prevSize && firstKey != prevFirstKey && lastKey == prevLastKey
        if (prepended) {
            val delta = entries.size - prevSize
            seenCount = (seenCount + delta).coerceAtMost(entries.size)
        } else if (entries.isNotEmpty() && isNearBottom) {
            listState.animateScrollToItem(entries.lastIndex + if (transcript.hasOlder) 1 else 0)
            seenCount = entries.size
        } else if (entries.size < seenCount) {
            seenCount = entries.size
        }
        prevFirstKey = firstKey
        prevLastKey = lastKey
        prevSize = entries.size
    }
    val hasNewBelow = !isNearBottom && entries.size > seenCount
    val unreadBoundaryIndex = when {
        hasNewBelow && seenCount in 1 until entries.size -> seenCount
        unreadDone && entries.isNotEmpty() -> entries.lastIndex
        else -> -1
    }

    Box(modifier = modifier.fillMaxSize()) {
        LazyColumn(
            state = listState,
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(
                start = OpenCodeSpacing.s16,
                end = OpenCodeSpacing.s16,
                top = OpenCodeSpacing.s16,
                bottom = 24.dp,
            ),
            verticalArrangement = Arrangement.spacedBy(OpenCodeSpacing.s16),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            if (transcript.hasOlder) {
                item(key = "load-older") {
                    Box(
                        modifier = Modifier.readableColumn(),
                        contentAlignment = Alignment.Center,
                    ) {
                        OpenCodeSecondaryButton(
                            onClick = onLoadOlder,
                            enabled = !transcript.loadingOlder,
                        ) { Text(if (transcript.loadingOlder) "Loading..." else "Load older messages") }
                    }
                }
            }

            if (entries.isEmpty() && errorText == null) {
                item(key = "empty-transcript") {
                    Column(
                        modifier = Modifier
                            .readableColumn()
                            .padding(vertical = 64.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(OpenCodeSpacing.s8),
                    ) {
                        OpenCodeIcon(
                            symbol = SFSymbol.AppleTerminal,
                            contentDescription = null,
                            size = OpenCodeIconSize.Large.dp,
                            tint = colors.secondaryText,
                        )
                        Text(
                            text = "Start a turn or send a command",
                            style = OpenCodeTextStyles.subheadline,
                            color = colors.secondaryText,
                        )
                    }
                }
            }

            itemsIndexed(items = entries, key = { _, it -> it.stableKey }) { idx, entry ->
                Column(modifier = Modifier.readableColumn(), verticalArrangement = Arrangement.spacedBy(OpenCodeSpacing.s8)) {
                    if (idx == unreadBoundaryIndex) {
                        NewMessagesMark()
                    }
                    when (entry) {
                        is TranscriptEntry.UserMessage -> UserMessageRow(entry)
                        is TranscriptEntry.AssistantMessage -> AssistantMessageRow(entry)
                        is TranscriptEntry.ToolGroup -> ToolGroupRow(entry)
                        is TranscriptEntry.SystemMessage -> SystemMessageRow(entry)
                    }
                }
            }

            if (!errorText.isNullOrBlank()) {
                item(key = "run-error") {
                    Box(modifier = Modifier.readableColumn()) {
                        RunErrorRow(errorText)
                    }
                }
            }

            if (transcript.isWorking) {
                item(key = "working-indicator") {
                    Row(
                        modifier = Modifier
                            .readableColumn()
                            .padding(vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(14.dp),
                            strokeWidth = 1.75.dp,
                            color = colors.accent,
                        )
                        Text(
                            text = "Working...",
                            style = OpenCodeTextStyles.footnote,
                            color = colors.secondaryText,
                        )
                    }
                }
            }
        }

        AnimatedVisibility(
            visible = !isNearBottom && entries.isNotEmpty(),
            enter = fadeIn() + expandVertically(),
            exit = fadeOut() + shrinkVertically(),
            modifier = Modifier
                .align(Alignment.BottomEnd)
                .padding(end = OpenCodeSpacing.s16, bottom = OpenCodeSpacing.s16),
        ) {
            val shape = CircleShape
            Row(
                modifier = Modifier
                    .openCodeTapTarget()
                    .motionPressable(remember { androidx.compose.foundation.interaction.MutableInteractionSource() })
                    .clip(shape)
                    .background(colors.groupedCard)
                    .openCodeHairline(shape)
                    .semantics(mergeDescendants = true) {
                        role = Role.Button
                        contentDescription = if (hasNewBelow) "Scroll to new messages" else "Scroll to latest message"
                    }
                    .clickable {
                        scope.launch {
                            val target = (entries.size - 1 + if (transcript.hasOlder) 1 else 0).coerceAtLeast(0)
                            listState.animateScrollToItem(target)
                            seenCount = entries.size
                        }
                    }
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (hasNewBelow) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .clip(CircleShape)
                            .background(colors.accent),
                    )
                    Text(
                        text = "New",
                        style = OpenCodeTextStyles.caption1,
                        color = colors.text,
                    )
                }
                OpenCodeIcon(
                    symbol = SFSymbol.ArrowDown,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.text,
                )
            }
        }
    }
}

@Composable
private fun UserMessageRow(entry: TranscriptEntry.UserMessage) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.End,
    ) {
        Column(
            modifier = Modifier
                .widthIn(max = 540.dp)
                .clip(shape)
                .background(colors.groupedCard)
                .openCodeHairline(shape)
                .padding(horizontal = 14.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text = entry.message.text,
                style = OpenCodeTextStyles.body,
                color = colors.text,
            )
            if (entry.message.isRecovered) {
                Text(
                    text = "Recovered",
                    style = OpenCodeTextStyles.caption2,
                    color = colors.secondaryText,
                    fontStyle = FontStyle.Italic,
                )
            }
        }
    }
}

@Composable
private fun AssistantMessageRow(entry: TranscriptEntry.AssistantMessage) {
    val msg = entry.message
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val thought = msg.thought
        if (!thought.isNullOrBlank()) {
            ThinkingDisclosureRow(
                thought = thought,
                isStreaming = entry.isStreamingThought,
            )
        }

        if (entry.tools.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                entry.tools.forEach { tool ->
                    ProjectedToolCallRow(tool)
                }
            }
        }

        if (msg.text.isNotBlank()) {
            MarkdownBlocksView(
                text = msg.text,
                isStreaming = entry.isStreamingText,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

@Composable
private fun ThinkingDisclosureRow(
    thought: String,
    isStreaming: Boolean,
) {
    val colors = OpenCodeTheme.colors
    var expanded by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .openCodeTapTarget()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { expanded = !expanded }
                .padding(horizontal = 10.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
            Text(
                text = if (isStreaming) "Thinking..." else "Thinking",
                style = OpenCodeTextStyles.caption1,
                color = colors.secondaryText,
            )
        }
        AnimatedVisibility(visible = expanded) {
            Text(
                text = thought,
                style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
                color = colors.secondaryText,
                modifier = Modifier.padding(start = 12.dp, end = 12.dp, bottom = 10.dp),
            )
        }
    }
}

@Composable
private fun ToolGroupRow(entry: TranscriptEntry.ToolGroup) {
    val colors = OpenCodeTheme.colors
    var expanded by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .openCodeTapTarget()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { expanded = !expanded }
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
            Text(
                text = entry.summary,
                style = OpenCodeTextStyles.caption1,
                color = colors.secondaryText,
            )
        }
        AnimatedVisibility(visible = expanded) {
            Column(
                modifier = Modifier.padding(start = 8.dp, end = 8.dp, bottom = 8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                entry.tools.forEach { tool ->
                    ProjectedToolCallRow(tool)
                }
            }
        }
    }
}

@Composable
private fun ProjectedToolCallRow(tool: ProjectedToolRow) {
    val colors = OpenCodeTheme.colors
    var expanded by remember { mutableStateOf(tool.isDiff || tool.isFailed) }
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    val statusTint = when {
        tool.isFailed -> colors.destructive
        tool.isRunning -> colors.accent
        else -> colors.diffAddedText
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .openCodeTapTarget()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { expanded = !expanded }
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (tool.isRunning) {
                CircularProgressIndicator(
                    modifier = Modifier.size(12.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            } else {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(statusTint),
                )
            }
            Text(
                text = tool.displayTitle,
                style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (tool.call.added > 0 || tool.call.removed > 0) {
                Text(
                    text = "+${tool.call.added} -${tool.call.removed}",
                    style = OpenCodeTextStyles.caption2,
                    color = colors.secondaryText,
                )
            }
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
        }
        AnimatedVisibility(visible = expanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp, end = 10.dp, bottom = 10.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (tool.isDiff && !tool.call.rawOutput.isNullOrBlank()) {
                    DiffPreview(
                        lines = tool.diffLines,
                        modifier = Modifier.fillMaxWidth(),
                    )
                } else {
                    val output = tool.call.errorPreview?.takeIf { it.isNotBlank() }
                        ?: tool.call.rawOutput?.takeIf { it.isNotBlank() }
                    if (output != null) {
                        Text(
                            text = output.take(4_000),
                            style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
                            color = if (tool.isFailed) colors.destructive else colors.secondaryText,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SystemMessageRow(entry: TranscriptEntry.SystemMessage) {
    val colors = OpenCodeTheme.colors
    Text(
        text = entry.text,
        style = OpenCodeTextStyles.footnote,
        color = colors.secondaryText,
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 2.dp),
    )
}

@Composable
private fun RunErrorRow(errorText: String) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    Surface(
        shape = shape,
        color = colors.destructive.copy(alpha = 0.12f),
        modifier = Modifier
            .fillMaxWidth()
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
            verticalAlignment = Alignment.Top,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OpenCodeIcon(
                symbol = SFSymbol.ExclamationmarkTriangle,
                contentDescription = null,
                size = OpenCodeIconSize.Medium.dp,
                tint = colors.destructive,
            )
            Text(
                text = errorText,
                style = OpenCodeTextStyles.footnote,
                color = colors.destructive,
            )
        }
    }
}

@Composable
private fun NewMessagesMark() {
    val colors = OpenCodeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(
            modifier = Modifier
                .weight(1f)
                .height(1.dp)
                .background(colors.accent.copy(alpha = 0.45f)),
        )
        Text(
            text = "New messages",
            style = OpenCodeTextStyles.caption2,
            color = colors.accent,
            modifier = Modifier
                .clip(RoundedCornerShape(OpenCodeRadius.control))
                .background(colors.accent.copy(alpha = 0.12f))
                .padding(horizontal = 8.dp, vertical = 2.dp),
        )
        Box(
            modifier = Modifier
                .weight(1f)
                .height(1.dp)
                .background(colors.accent.copy(alpha = 0.45f)),
        )
    }
}
