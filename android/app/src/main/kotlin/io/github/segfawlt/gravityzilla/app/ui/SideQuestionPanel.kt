// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextField
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.markdown.MarkdownBlocksView
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.MessageRole

@Composable
fun SideQuestionDrawerContent(
    slice: OpenCodeSideQuestionSlice,
    draft: String,
    onDraftChange: (String) -> Unit,
    onSubmitPrompt: () -> Unit,
    onAction: (BtwActionRequest) -> Unit,
    onDismissSummaryNotice: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    val active = slice.activeTab
    val caps = slice.capabilities
    val listState = rememberLazyListState()
    val messageCount = active?.messages?.size ?: 0
    val lastTextLen = active?.messages?.lastOrNull()?.text?.length ?: 0

    val isNearBottom by remember {
        derivedStateOf {
            val layoutInfo = listState.layoutInfo
            val lastVisible = layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            val total = layoutInfo.totalItemsCount
            total == 0 || lastVisible >= total - 2
        }
    }

    LaunchedEffect(active?.id) {
        if (messageCount > 0) {
            listState.scrollToItem(messageCount - 1)
        }
    }
    LaunchedEffect(messageCount, lastTextLen) {
        if (messageCount > 0 && isNearBottom) {
            listState.animateScrollToItem(messageCount - 1)
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(colors.codeBand)
            .imePadding(),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OpenCodeIcon(
                symbol = SFSymbol.BubbleLeft,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.accent,
            )
            Text(
                text = "Side questions",
                style = OpenCodeTextStyles.headline,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (active?.working == true) {
                CircularProgressIndicator(
                    modifier = Modifier.size(14.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            }
            Box(
                modifier = Modifier
                    .openCodeTapTarget()
                    .clip(CircleShape)
                    .semantics { role = Role.Button }
                    .clickable { onClose() },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.Xmark,
                    contentDescription = "Close side questions",
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.secondaryText,
                )
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(colors.border),
        )

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            slice.tabs.forEach { tab ->
                val isSelected = tab.id == slice.activeTabId
                val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                Row(
                    modifier = Modifier
                        .openCodeTapTarget()
                        .clip(chipShape)
                        .background(if (isSelected) colors.accent.copy(alpha = 0.16f) else colors.groupedCard)
                        .openCodeHairline(chipShape)
                        .semantics(mergeDescendants = false) {
                            role = Role.Tab
                            selected = isSelected
                        }
                        .clickable { onAction(BtwActionRequest.SelectTab(tab.id)) }
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = "Tab ${tab.index}",
                        style = OpenCodeTextStyles.caption2,
                        color = if (isSelected) colors.accent else colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (isSelected && caps.canCloseTab) {
                        Box(
                            modifier = Modifier
                                .openCodeTapTarget()
                                .clip(CircleShape)
                                .semantics { role = Role.Button }
                                .clickable { onAction(BtwActionRequest.CloseTab(tab.id)) },
                            contentAlignment = Alignment.Center,
                        ) {
                            OpenCodeIcon(
                                symbol = SFSymbol.Xmark,
                                contentDescription = "Close tab ${tab.index}",
                                size = OpenCodeIconSize.Small.dp,
                                tint = colors.secondaryText,
                            )
                        }
                    }
                }
            }
            if (caps.canCreateTab) {
                val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                Row(
                    modifier = Modifier
                        .openCodeTapTarget()
                        .clip(chipShape)
                        .background(colors.groupedCard)
                        .openCodeHairline(chipShape)
                        .semantics(mergeDescendants = true) { role = Role.Button }
                        .clickable { onAction(BtwActionRequest.NewTab()) }
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    OpenCodeIcon(
                        symbol = SFSymbol.Plus,
                        contentDescription = null,
                        size = OpenCodeIconSize.Small.dp,
                        tint = colors.text,
                    )
                    Text(
                        text = "New /btw",
                        style = OpenCodeTextStyles.caption2,
                        color = colors.text,
                    )
                }
            }
        }

        if (!slice.summaryNotice.isNullOrBlank()) {
            val noticeShape = RoundedCornerShape(OpenCodeRadius.control)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 4.dp)
                    .clip(noticeShape)
                    .background(colors.accent.copy(alpha = 0.1f))
                    .padding(8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = slice.summaryNotice,
                    style = OpenCodeTextStyles.caption2,
                    color = colors.text,
                    modifier = Modifier.weight(1f),
                )
                Box(
                    modifier = Modifier
                        .openCodeTapTarget()
                        .clip(CircleShape)
                        .semantics { role = Role.Button }
                        .clickable { onDismissSummaryNotice() },
                    contentAlignment = Alignment.Center,
                ) {
                    OpenCodeIcon(
                        symbol = SFSymbol.Xmark,
                        contentDescription = "Dismiss summary",
                        size = OpenCodeIconSize.Small.dp,
                        tint = colors.secondaryText,
                    )
                }
            }
        }

        if (active != null && active.messages.isNotEmpty()) {
            LazyColumn(
                state = listState,
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                itemsIndexed(items = active.messages, key = { _, msg -> msg.id }) { idx, msg ->
                    if (msg.role == MessageRole.USER) {
                        val bubbleShape = RoundedCornerShape(OpenCodeRadius.card)
                        Box(
                            modifier = Modifier.fillMaxWidth(),
                            contentAlignment = Alignment.CenterEnd,
                        ) {
                            Text(
                                text = msg.text,
                                style = OpenCodeTextStyles.footnote,
                                color = colors.text,
                                modifier = Modifier
                                    .widthIn(max = 280.dp)
                                    .clip(bubbleShape)
                                    .background(colors.groupedCard)
                                    .openCodeHairline(bubbleShape)
                                    .padding(horizontal = 12.dp, vertical = 8.dp),
                            )
                        }
                    } else {
                        MarkdownBlocksView(
                            text = msg.text,
                            isStreaming = active.working && idx == active.messages.lastIndex,
                        )
                    }
                }
            }
        } else {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .padding(horizontal = 24.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "Ask a side question without interrupting the main turn.",
                    style = OpenCodeTextStyles.footnote,
                    color = colors.secondaryText,
                )
            }
        }

        val lastUserText = active?.messages?.lastOrNull { it.role == MessageRole.USER }?.text
        val showSecondaryActions = active != null && (
            caps.canClearTab ||
                caps.canInject ||
                caps.canPromote ||
                (caps.canRetry && !lastUserText.isNullOrBlank())
            )
        if (showSecondaryActions) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (caps.canClearTab) {
                    OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.ClearTab(active.id)) }) { Text("Clear") }
                }
                if (caps.canInject) {
                    OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.SummarizeTab(active.id)) }) { Text("Inject") }
                }
                if (caps.canPromote) {
                    OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.PromoteTab(active.id)) }) { Text("Promote") }
                }
                if (caps.canRetry && !lastUserText.isNullOrBlank()) {
                    OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.Prompt(tabId = active.id, text = lastUserText)) }) { Text("Retry") }
                }
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(colors.border),
        )

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(12.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.Bottom,
        ) {
            OpenCodeTextField(
                value = draft,
                onValueChange = onDraftChange,
                placeholder = "Ask a side question...",
                singleLine = false,
                modifier = Modifier.weight(1f),
            )
            if (active != null && active.working && caps.canCancel) {
                OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.AbortTab(active.id)) }) { Text("Cancel") }
            } else if (caps.canAsk) {
                OpenCodePrimaryButton(
                    onClick = onSubmitPrompt,
                    enabled = draft.isNotBlank() || active == null,
                ) { Text(if (active == null) "Start" else "Ask") }
            }
        }
    }
}
