package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.CallMade
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.DeleteSweep
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Summarize
import androidx.compose.material3.AssistChip
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope

@Composable
fun BtwTabView(
    detail: SessionDetailEnvelope?,
    btwDraft: String,
    summaryNotice: String?,
    onDraftChange: (String) -> Unit,
    onDismissSummary: () -> Unit,
    onBtwAction: (BtwActionRequest) -> Unit,
    onCopiedNotice: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (detail == null) {
        Box(modifier = modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
            Text(
                text = "Open a session first to start a /btw side chat.",
                style = MaterialTheme.typography.bodyLarge,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        return
    }

    val tabs = detail.btwTabs
    val activeTab: BtwTab? = tabs.firstOrNull { it.id == detail.activeBtwTab } ?: tabs.firstOrNull()

    Column(modifier = modifier.fillMaxSize()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            for (tab in tabs) {
                FilterChip(
                    selected = tab.id == activeTab?.id,
                    onClick = { onBtwAction(BtwActionRequest.SelectTab(tab.id)) },
                    label = {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            if (tab.working) {
                                CircularProgressIndicator(modifier = Modifier.size(11.dp), strokeWidth = 2.dp)
                            }
                            Text("/btw #${tab.index} · ${tab.modelName.ifBlank { "default" }}")
                        }
                    },
                )
            }
            AssistChip(
                onClick = {
                    onBtwAction(BtwActionRequest.NewTab(modelId = detail.summary.modelId.ifBlank { null }))
                },
                leadingIcon = { Icon(Icons.Default.Add, contentDescription = null, modifier = Modifier.size(16.dp)) },
                label = { Text("New /btw") },
            )
        }

        if (activeTab != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 12.dp, vertical = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (activeTab.working) {
                    TextButton(onClick = { onBtwAction(BtwActionRequest.AbortTab(activeTab.id)) }) {
                        Icon(Icons.Default.Stop, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("Abort")
                    }
                }
                TextButton(onClick = { onBtwAction(BtwActionRequest.SummarizeTab(activeTab.id)) }) {
                    Icon(Icons.Default.Summarize, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("Summarize")
                }
                TextButton(onClick = { onBtwAction(BtwActionRequest.PromoteTab(activeTab.id)) }) {
                    Icon(Icons.AutoMirrored.Filled.CallMade, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("Promote to session")
                }
                TextButton(onClick = { onBtwAction(BtwActionRequest.ClearTab(activeTab.id)) }) {
                    Icon(Icons.Default.DeleteSweep, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("Clear")
                }
                TextButton(onClick = { onBtwAction(BtwActionRequest.CloseTab(activeTab.id)) }) {
                    Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("Close")
                }
            }
        }

        if (!summaryNotice.isNullOrBlank()) {
            Surface(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                shape = MaterialTheme.shapes.small,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
            ) {
                Row(
                    modifier = Modifier.padding(10.dp),
                    verticalAlignment = Alignment.Top,
                ) {
                    Text(
                        text = summaryNotice,
                        modifier = Modifier.weight(1f),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    IconButton(onClick = onDismissSummary, modifier = Modifier.size(22.dp)) {
                        Icon(Icons.Default.Close, contentDescription = "Dismiss summary", modifier = Modifier.size(15.dp))
                    }
                }
            }
        }

        HorizontalDivider(color = MaterialTheme.colorScheme.outline)

        if (activeTab == null) {
            Box(modifier = Modifier.weight(1f).fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        text = "Ask a read-only side question without interrupting the main session.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    OutlinedButton(
                        onClick = {
                            onBtwAction(BtwActionRequest.NewTab(modelId = detail.summary.modelId.ifBlank { null }))
                        },
                    ) {
                        Icon(Icons.Default.Add, contentDescription = null)
                        Spacer(Modifier.width(6.dp))
                        Text("Start /btw tab")
                    }
                }
            }
        } else {
            LazyColumn(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(activeTab.messages, key = { it.id }) { msg ->
                    TranscriptMessageItem(
                        message = msg,
                        isLiveThinking = activeTab.working && msg == activeTab.messages.lastOrNull(),
                        mode = PermissionMode.PLAN,
                        onCopiedNotice = onCopiedNotice,
                    )
                }
            }

            Surface(
                color = MaterialTheme.colorScheme.surfaceContainerLow,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .navigationBarsPadding()
                        .imePadding()
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.Bottom,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = btwDraft,
                        onValueChange = onDraftChange,
                        modifier = Modifier.weight(1f),
                        maxLines = 5,
                        placeholder = { Text("Ask /btw #${activeTab.index}...") },
                    )
                    FilledIconButton(
                        enabled = btwDraft.isNotBlank(),
                        onClick = {
                            val trimmed = btwDraft.trim()
                            if (trimmed.isNotEmpty()) {
                                onBtwAction(
                                    BtwActionRequest.Prompt(
                                        tabId = activeTab.id,
                                        text = trimmed,
                                    ),
                                )
                            }
                        },
                    ) {
                        Icon(Icons.AutoMirrored.Filled.Send, contentDescription = "Send /btw prompt")
                    }
                }
            }
        }
    }
}
