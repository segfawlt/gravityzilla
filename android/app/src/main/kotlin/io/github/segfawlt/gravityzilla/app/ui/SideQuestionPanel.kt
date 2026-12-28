// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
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
import io.github.segfawlt.gravityzilla.ui.markdown.rememberMarkdownBlocks
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.MessageRole

@Composable
fun SideQuestionPanel(
    slice: OpenCodeSideQuestionSlice,
    expanded: Boolean,
    draft: String,
    onToggleExpanded: () -> Unit,
    onDraftChange: (String) -> Unit,
    onAction: (BtwActionRequest) -> Unit,
    onDismissSummaryNotice: () -> Unit,
    modifier: Modifier = Modifier,
) {
    if (slice.tabs.isEmpty() && !expanded) return

    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    val active = slice.activeTab
    val caps = slice.capabilities

    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.groupedCard)
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable { onToggleExpanded() }
                .padding(horizontal = 12.dp, vertical = 8.dp),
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
                text = if (slice.tabs.isEmpty()) "/btw Side question" else "/btw (${slice.tabs.size})",
                style = OpenCodeTextStyles.caption1,
                color = colors.text,
                modifier = Modifier.weight(1f),
            )
            if (active?.working == true) {
                CircularProgressIndicator(
                    modifier = Modifier.size(12.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            }
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronUp,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
        }

        AnimatedVisibility(visible = expanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    slice.tabs.forEach { tab ->
                        val selected = tab.id == slice.activeTabId
                        val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                        Row(
                            modifier = Modifier
                                .clip(chipShape)
                                .background(if (selected) colors.accent.copy(alpha = 0.16f) else colors.codeBand)
                                .openCodeHairline(chipShape)
                                .clickable { onAction(BtwActionRequest.SelectTab(tab.id)) }
                                .padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                text = "Tab ${tab.index + 1}",
                                style = OpenCodeTextStyles.caption2,
                                color = if (selected) colors.accent else colors.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (selected && caps.canCloseTab) {
                                OpenCodeIcon(
                                    symbol = SFSymbol.Xmark,
                                    contentDescription = null,
                                    size = OpenCodeIconSize.Small.dp,
                                    tint = colors.secondaryText,
                                    modifier = Modifier.clickable { onAction(BtwActionRequest.CloseTab(tab.id)) },
                                )
                            }
                        }
                    }
                    if (caps.canCreateTab) {
                        val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                        Row(
                            modifier = Modifier
                                .clip(chipShape)
                                .background(colors.codeBand)
                                .openCodeHairline(chipShape)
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
                        OpenCodeIcon(
                            symbol = SFSymbol.Xmark,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.secondaryText,
                            modifier = Modifier.clickable { onDismissSummaryNotice() },
                        )
                    }
                }

                if (active != null && active.messages.isNotEmpty()) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 220.dp)
                            .verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        active.messages.forEach { msg ->
                            if (msg.role == MessageRole.USER) {
                                Text(
                                    text = msg.text,
                                    style = OpenCodeTextStyles.caption1,
                                    color = colors.text,
                                )
                            } else {
                                MarkdownBlocksView(text = msg.text, isStreaming = active.working)
                            }
                        }
                    }
                } else {
                    Text(
                        text = "Ask a side question without interrupting the main turn.",
                        style = OpenCodeTextStyles.footnote,
                        color = colors.secondaryText,
                    )
                }

                OpenCodeTextField(
                    value = draft,
                    onValueChange = onDraftChange,
                    placeholder = "Ask /btw...",
                    singleLine = false,
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (active != null && active.working && caps.canCancel) {
                        OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.AbortTab(active.id)) }) { Text("Cancel") }
                    } else if (caps.canAsk) {
                        OpenCodePrimaryButton(
                            onClick = {
                                val tabId = active?.id
                                val trimmed = draft.trim()
                                if (tabId != null && trimmed.isNotEmpty()) {
                                    onAction(BtwActionRequest.Prompt(tabId = tabId, text = trimmed))
                                } else if (tabId == null) {
                                    onAction(BtwActionRequest.NewTab())
                                }
                            },
                            enabled = draft.isNotBlank() || active == null,
                        ) { Text(if (active == null) "Start" else "Ask") }
                    }

                    if (active != null && caps.canClearTab) {
                        OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.ClearTab(active.id)) }) { Text("Clear") }
                    }
                    if (active != null && caps.canInject) {
                        OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.SummarizeTab(active.id)) }) { Text("Inject") }
                    }
                    if (active != null && caps.canPromote) {
                        OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.PromoteTab(active.id)) }) { Text("Promote") }
                    }
                    if (active != null && caps.canRetry) {
                        val lastUser = active.messages.lastOrNull { it.role == MessageRole.USER }?.text
                        if (!lastUser.isNullOrBlank()) {
                            OpenCodeSecondaryButton(onClick = { onAction(BtwActionRequest.Prompt(tabId = active.id, text = lastUser)) }) { Text("Retry") }
                        }
                    }
                    Box(modifier = Modifier.weight(1f))
                }
            }
        }
    }
}
