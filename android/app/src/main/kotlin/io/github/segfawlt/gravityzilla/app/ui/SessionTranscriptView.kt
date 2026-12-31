// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import android.os.SystemClock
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
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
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
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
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
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeFonts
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
import io.github.segfawlt.gravityzilla.ui.readableColumn
import kotlinx.coroutines.delay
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
    val entries = remember(transcript.entries) {
        transcript.entries
            .filterNot { entry ->
                entry is TranscriptEntry.AssistantMessage &&
                    entry.turnActivity == null &&
                    entry.message.thought.isNullOrBlank() &&
                    entry.toolItems.isEmpty() &&
                    entry.message.text.isBlank()
            }
            .distinctBy { it.stableKey }
    }
    val activeLiveElapsedMs = if (transcript.isWorking) {
        rememberLiveElapsedMs(
            isWorking = true,
            anchorKey = transcript.activeTurnAnchorKey.ifEmpty { "working-${sessionId.orEmpty()}" },
            serverElapsedMs = transcript.activeTurnInitialElapsedMs,
        )
    } else {
        0L
    }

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
                        is TranscriptEntry.AssistantMessage -> AssistantMessageRow(
                            entry = entry,
                            activeLiveElapsedMs = activeLiveElapsedMs,
                        )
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

            val lastShowsInlineWorking = (entries.lastOrNull() as? TranscriptEntry.AssistantMessage)
                ?.turnActivity?.isWorking == true
            if (transcript.isWorking && !lastShowsInlineWorking) {
                item(key = "working-indicator") {
                    Row(
                        modifier = Modifier
                            .readableColumn()
                            .padding(horizontal = 4.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(11.dp),
                            strokeWidth = 1.5.dp,
                            color = colors.accent,
                        )
                        Text(
                            text = "Working ${OpenCodeScreenProjector.formatTurnDuration(activeLiveElapsedMs)}",
                            style = OpenCodeTextStyles.footnote,
                            color = colors.text,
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
private fun rememberLiveElapsedMs(
    isWorking: Boolean,
    anchorKey: String,
    serverElapsedMs: Long,
): Long {
    val safeServerMs = serverElapsedMs.coerceAtLeast(0L)
    var baseElapsedMs by remember(anchorKey) { mutableLongStateOf(safeServerMs) }
    var baseMonoMs by remember(anchorKey) { mutableLongStateOf(SystemClock.elapsedRealtime()) }
    var nowMonoMs by remember(anchorKey) { mutableLongStateOf(baseMonoMs) }

    LaunchedEffect(anchorKey, safeServerMs) {
        val currentNow = SystemClock.elapsedRealtime()
        val currentDisplayed = baseElapsedMs + (currentNow - baseMonoMs).coerceAtLeast(0L)
        if (safeServerMs > currentDisplayed) {
            baseElapsedMs = safeServerMs
            baseMonoMs = currentNow
            nowMonoMs = currentNow
        }
    }

    LaunchedEffect(anchorKey, isWorking) {
        if (!isWorking) return@LaunchedEffect
        nowMonoMs = SystemClock.elapsedRealtime()
        while (true) {
            delay(1_000L)
            nowMonoMs = SystemClock.elapsedRealtime()
        }
    }

    return if (isWorking) {
        baseElapsedMs + (nowMonoMs - baseMonoMs).coerceAtLeast(0L)
    } else {
        safeServerMs
    }
}

@Composable
private fun AssistantMessageRow(
    entry: TranscriptEntry.AssistantMessage,
    activeLiveElapsedMs: Long,
) {
    val msg = entry.message
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val turnActivity = entry.turnActivity
        if (turnActivity != null) {
            TurnActivityDisclosureRow(
                entry = entry,
                activity = turnActivity,
                activeLiveElapsedMs = activeLiveElapsedMs,
            )
        } else {
            val thought = msg.thought
            if (!thought.isNullOrBlank()) {
                ThinkingDisclosureRow(
                    thought = thought,
                    summary = entry.thoughtSummary,
                    isStreaming = entry.isStreamingThought,
                )
            }

            if (entry.toolItems.isNotEmpty()) {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    entry.toolItems.forEach { item ->
                        key(item.stableKey) {
                            when (item) {
                                is TranscriptToolItem.Group -> ToolGroupDisclosureRow(item)
                                is TranscriptToolItem.Single -> SingleToolCallRow(item)
                            }
                        }
                    }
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
private fun TurnActivityDisclosureRow(
    entry: TranscriptEntry.AssistantMessage,
    activity: TurnActivitySummary,
    activeLiveElapsedMs: Long,
) {
    val colors = OpenCodeTheme.colors
    var expanded by remember(entry.stableKey) { mutableStateOf(false) }
    val liveElapsedMs = if (activity.isWorking) activeLiveElapsedMs else activity.initialElapsedMs
    val headerModifier = if (activity.hasExpandableDetails) {
        Modifier
            .fillMaxWidth()
            .semantics(mergeDescendants = true) {
                role = Role.Button
                stateDescription = if (expanded) "Expanded" else "Collapsed"
            }
            .clickable { expanded = !expanded }
            .padding(horizontal = 4.dp, vertical = 4.dp)
    } else {
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 4.dp, vertical = 4.dp)
    }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = headerModifier,
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            when {
                activity.isWorking -> CircularProgressIndicator(
                    modifier = Modifier.size(11.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
                activity.failedToolCount > 0 -> Text(
                    text = "✗",
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.destructive,
                )
                activity.hasExpandableDetails -> OpenCodeIcon(
                    symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                    contentDescription = null,
                    size = 12.dp,
                    tint = colors.tertiaryText,
                )
                else -> Text(
                    text = "·",
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.tertiaryText,
                )
            }
            val labelText = buildAnnotatedString {
                withStyle(SpanStyle(color = if (activity.isWorking) colors.text else colors.secondaryText)) {
                    append(activity.formatHeaderLabel(liveElapsedMs))
                }
                activity.failureSuffix?.let { suffix ->
                    withStyle(SpanStyle(color = colors.destructive)) {
                        append(suffix)
                    }
                }
            }
            Text(
                text = labelText,
                style = OpenCodeTextStyles.footnote,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if ((activity.isWorking || activity.failedToolCount > 0) && activity.hasExpandableDetails) {
                OpenCodeIcon(
                    symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                    contentDescription = null,
                    size = 12.dp,
                    tint = if (activity.failedToolCount > 0) colors.destructive else colors.tertiaryText,
                )
            }
        }
        AnimatedVisibility(visible = expanded && activity.hasExpandableDetails) {
            val msg = entry.message
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 8.dp, top = 4.dp, bottom = 4.dp)
                    .height(IntrinsicSize.Min),
            ) {
                Box(
                    modifier = Modifier
                        .width(2.dp)
                        .fillMaxHeight()
                        .background(colors.border),
                )
                Column(
                    modifier = Modifier
                        .weight(1f)
                        .padding(start = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    val thought = msg.thought
                    if (!thought.isNullOrBlank()) {
                        ThinkingDisclosureRow(
                            thought = thought,
                            summary = entry.thoughtSummary,
                            isStreaming = entry.isStreamingThought,
                        )
                    }
                    entry.toolItems.forEach { item ->
                        key(item.stableKey) {
                            when (item) {
                                is TranscriptToolItem.Group -> ToolGroupDisclosureRow(item)
                                is TranscriptToolItem.Single -> SingleToolCallRow(item)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThinkingDisclosureRow(
    thought: String,
    summary: String?,
    isStreaming: Boolean,
) {
    val colors = OpenCodeTheme.colors
    var expanded by remember { mutableStateOf(false) }
    val label = when {
        expanded && isStreaming -> "Thinking…"
        expanded -> "Thought"
        isStreaming && !summary.isNullOrBlank() -> "Thinking · $summary"
        isStreaming -> "Thinking…"
        !summary.isNullOrBlank() -> "Thought · $summary"
        else -> "Thought"
    }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { expanded = !expanded }
                .padding(horizontal = 4.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                contentDescription = null,
                size = 12.dp,
                tint = colors.tertiaryText,
            )
            Text(
                text = label,
                style = OpenCodeTextStyles.caption1,
                color = colors.secondaryText,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        AnimatedVisibility(visible = expanded) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 8.dp, top = 2.dp, bottom = 4.dp)
                    .height(IntrinsicSize.Min),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Box(
                    modifier = Modifier
                        .width(2.dp)
                        .fillMaxHeight()
                        .background(colors.border),
                )
                MarkdownBlocksView(
                    text = thought,
                    isStreaming = isStreaming,
                    bodyStyle = OpenCodeTextStyles.footnote,
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

@Composable
private fun ToolGroupDisclosureRow(group: TranscriptToolItem.Group) {
    val colors = OpenCodeTheme.colors
    var expanded by remember(group.stableKey) { mutableStateOf(false) }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { expanded = !expanded }
                .padding(horizontal = 4.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (group.isRunning) {
                CircularProgressIndicator(
                    modifier = Modifier.size(11.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            } else {
                Text(
                    text = "·",
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.tertiaryText,
                )
            }
            val headerText = buildAnnotatedString {
                withStyle(SpanStyle(color = if (group.isRunning) colors.text else colors.secondaryText)) {
                    append(group.summary)
                }
                if (group.preview.isNotEmpty()) {
                    append(' ')
                    withStyle(SpanStyle(color = colors.tertiaryText)) {
                        append(group.preview)
                    }
                }
            }
            Text(
                text = headerText,
                style = OpenCodeTextStyles.footnote,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            DiffCountsLabel(added = group.totalAdded, removed = group.totalRemoved)
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                contentDescription = null,
                size = 12.dp,
                tint = colors.tertiaryText,
            )
        }
        AnimatedVisibility(visible = expanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp, top = 2.dp, bottom = 4.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                group.tools.forEach { child ->
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                text = "⎿",
                                style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                                color = colors.tertiaryText,
                            )
                            Text(
                                text = child.displayTitle,
                                style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                                color = if (child.isRunning) colors.text else colors.secondaryText,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            DiffCountsLabel(added = child.call.added, removed = child.call.removed)
                        }
                        when {
                            group.bucket == ToolGroupBucket.Edit && child.isDiff && child.diffLines.isNotEmpty() -> {
                                val shown = child.diffLines.take(8)
                                val extra = (child.diffLines.size - shown.size).coerceAtLeast(0) + child.diffOverflowCount
                                ToolPayloadBox(modifier = Modifier.padding(start = 18.dp)) {
                                    DiffPreview(lines = shown, modifier = Modifier.fillMaxWidth())
                                    if (extra > 0) OverflowLinesCaption(extra)
                                }
                            }
                            (group.bucket == ToolGroupBucket.Edit || group.bucket == ToolGroupBucket.Command) &&
                                !child.outputPreview.isNullOrBlank() -> {
                                val maxChildLines = if (group.bucket == ToolGroupBucket.Edit) 6 else 4
                                val lines = child.outputPreview.split('\n')
                                val shown = lines.take(maxChildLines)
                                val extra = (lines.size - shown.size).coerceAtLeast(0) + child.outputOverflowCount
                                ToolPayloadBox(modifier = Modifier.padding(start = 18.dp)) {
                                    Text(
                                        text = shown.joinToString("\n"),
                                        style = OpenCodeTextStyles.caption2.copy(fontFamily = OpenCodeFonts.monospace),
                                        color = colors.secondaryText,
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
                                    )
                                    if (extra > 0) OverflowLinesCaption(extra)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SingleToolCallRow(item: TranscriptToolItem.Single) {
    val tool = item.tool
    val colors = OpenCodeTheme.colors
    var expanded by remember(item.stableKey, tool.isFailed, tool.defaultExpanded) {
        mutableStateOf(tool.defaultExpanded)
    }
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    val rowModifier = if (tool.hasPayload) {
        Modifier
            .fillMaxWidth()
            .semantics(mergeDescendants = true) {
                role = Role.Button
                stateDescription = if (expanded) "Expanded" else "Collapsed"
            }
            .clickable { expanded = !expanded }
            .padding(horizontal = if (tool.isFailed) 8.dp else 4.dp, vertical = if (tool.isFailed) 6.dp else 3.dp)
    } else {
        Modifier
            .fillMaxWidth()
            .padding(horizontal = if (tool.isFailed) 8.dp else 4.dp, vertical = if (tool.isFailed) 6.dp else 3.dp)
    }

    val containerModifier = if (tool.isFailed) {
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.destructive.copy(alpha = 0.08f))
            .openCodeHairline(shape)
    } else {
        Modifier.fillMaxWidth()
    }

    Column(modifier = containerModifier) {
        Row(
            modifier = rowModifier,
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            when {
                tool.isFailed -> Text(
                    text = "✗",
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.destructive,
                )
                tool.isRunning -> CircularProgressIndicator(
                    modifier = Modifier.size(11.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
                else -> Text(
                    text = "·",
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.tertiaryText,
                )
            }
            if (tool.isFailed) {
                Text(
                    text = tool.displayTitle,
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.destructive,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            } else {
                val targetPart = if (tool.compactTarget.isNotEmpty()) {
                    "${tool.compactTarget}${tool.lineRangeSuffix}"
                } else {
                    tool.lineRangeSuffix
                }
                Text(
                    text = tool.verb,
                    style = OpenCodeTextStyles.footnote,
                    color = if (tool.isRunning) colors.text else colors.secondaryText,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (targetPart.isNotEmpty()) {
                    Text(
                        text = targetPart,
                        style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                        color = if (tool.isRunning) colors.secondaryText else colors.tertiaryText,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                } else {
                    Spacer(modifier = Modifier.weight(1f))
                }
            }
            DiffCountsLabel(added = tool.call.added, removed = tool.call.removed)
            if (tool.hasPayload) {
                OpenCodeIcon(
                    symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                    contentDescription = null,
                    size = 12.dp,
                    tint = if (tool.isFailed) colors.destructive else colors.tertiaryText,
                )
            }
        }
        if (tool.hasPayload) {
            AnimatedVisibility(visible = expanded) {
                val payloadPadding = if (tool.isFailed) {
                    Modifier.padding(start = 10.dp, end = 8.dp, bottom = 8.dp)
                } else {
                    Modifier.padding(start = 14.dp, top = 2.dp, bottom = 4.dp)
                }
                ToolPayloadBox(modifier = payloadPadding) {
                    if (tool.isDiff && tool.diffLines.isNotEmpty()) {
                        DiffPreview(
                            lines = tool.diffLines,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        if (tool.diffOverflowCount > 0) OverflowLinesCaption(tool.diffOverflowCount)
                    } else if (!tool.outputPreview.isNullOrBlank()) {
                        Text(
                            text = tool.outputPreview,
                            style = OpenCodeTextStyles.caption2.copy(fontFamily = OpenCodeFonts.monospace),
                            color = if (tool.isFailed) colors.destructive else colors.secondaryText,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
                        )
                        if (tool.outputOverflowCount > 0) OverflowLinesCaption(tool.outputOverflowCount)
                    }
                }
            }
        }
    }
}

@Composable
private fun OverflowLinesCaption(extra: Int) {
    val colors = OpenCodeTheme.colors
    Text(
        text = "… ($extra more lines)",
        style = OpenCodeTextStyles.caption2,
        color = colors.tertiaryText,
        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
    )
}

@Composable
private fun DiffCountsLabel(added: Int, removed: Int) {
    val colors = OpenCodeTheme.colors
    if (added > 0) {
        Text(
            text = "+$added",
            style = OpenCodeTextStyles.caption2.copy(fontFamily = OpenCodeFonts.monospace),
            color = colors.diffAddedText,
        )
    }
    if (removed > 0) {
        Text(
            text = "-$removed",
            style = OpenCodeTextStyles.caption2.copy(fontFamily = OpenCodeFonts.monospace),
            color = colors.diffRemovedText,
        )
    }
}

@Composable
private fun ToolPayloadBox(
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape)
            .padding(vertical = 2.dp),
    ) {
        content()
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
