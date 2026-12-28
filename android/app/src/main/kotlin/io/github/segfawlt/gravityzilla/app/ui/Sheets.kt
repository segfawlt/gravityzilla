package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.LockOpen
import androidx.compose.material.icons.filled.PushPin
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.outlined.PushPin
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.wire.EffortLevel
import io.github.segfawlt.gravityzilla.wire.FolderCandidateDto
import io.github.segfawlt.gravityzilla.wire.ModelEntry
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import io.github.segfawlt.gravityzilla.wire.QuotaSnapshot
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.TriState
import io.github.segfawlt.gravityzilla.wire.parseFolderInput

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ConnectionSheet(
    currentUrl: String,
    status: ConnectionStatus,
    statusMessage: String?,
    preferDarkTheme: Boolean,
    onConnect: (String) -> Unit,
    onDisconnect: () -> Unit,
    onToggleDarkTheme: (Boolean) -> Unit,
    onDismiss: () -> Unit,
) {
    var urlInput by rememberSaveable(currentUrl) { mutableStateOf(currentUrl) }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = "Tailscale host connection",
                style = MaterialTheme.typography.titleMedium,
            )
            Text(
                text = "Enter your PC MagicDNS host served by agy-remote (default port 9443). Your phone must be signed into the same Tailscale owner account.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            OutlinedTextField(
                value = urlInput,
                onValueChange = { urlInput = it },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                label = { Text("Tailscale host or HTTPS URL") },
                placeholder = { Text("archlinux.tailnet.ts.net:9443") },
            )

            if (!statusMessage.isNullOrBlank()) {
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    shape = MaterialTheme.shapes.small,
                ) {
                    Text(
                        text = statusMessage,
                        modifier = Modifier.fillMaxWidth().padding(10.dp),
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Dark Dux theme", style = MaterialTheme.typography.bodyMedium)
                Switch(
                    checked = preferDarkTheme,
                    onCheckedChange = onToggleDarkTheme,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Button(
                    enabled = urlInput.isNotBlank(),
                    onClick = {
                        onConnect(urlInput)
                        onDismiss()
                    },
                    modifier = Modifier.weight(1f),
                ) {
                    Text(if (status == ConnectionStatus.LIVE) "Reconnect" else "Connect")
                }
                if (status != ConnectionStatus.DISCONNECTED) {
                    OutlinedButton(
                        onClick = {
                            onDisconnect()
                            onDismiss()
                        },
                    ) {
                        Text("Disconnect")
                    }
                }
            }
            Spacer(Modifier.height(8.dp))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
fun ModelPickerSheet(
    summary: SessionSummaryLite,
    models: List<ModelEntry>,
    pinnedModelIds: List<String>,
    quota: QuotaSnapshot,
    onPatchModel: (
        modelId: String?,
        effort: EffortLevel?,
        mode: PermissionMode?,
        locked: Boolean?,
        forceInterrupt: Boolean,
    ) -> Unit,
    onTogglePin: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val dux = LocalDuxColors.current
    var filterQuery by rememberSaveable { mutableStateOf("") }
    var interruptActiveTurn by rememberSaveable { mutableStateOf(false) }

    val activeModelEntry = remember(models, summary.modelId) {
        models.firstOrNull { it.id == summary.modelId || it.canonicalKey() == summary.modelId }
    }
    val supportedEfforts = activeModelEntry?.supportedEfforts?.takeIf { it.isNotEmpty() }
        ?: EffortLevel.entries

    val sortedModels = remember(models, pinnedModelIds, filterQuery) {
        val needle = filterQuery.trim().lowercase()
        models
            .filter { m ->
                needle.isEmpty() ||
                    m.name.lowercase().contains(needle) ||
                    m.id.lowercase().contains(needle) ||
                    m.effectiveProviderSlug().lowercase().contains(needle)
            }
            .sortedWith(
                compareByDescending<ModelEntry> { m ->
                    pinnedModelIds.contains(m.canonicalKey()) || pinnedModelIds.contains(m.id)
                }.thenBy { it.effectiveProviderSlug() }.thenBy { it.name },
            )
    }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 18.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Model, effort & mode", style = MaterialTheme.typography.titleMedium)
                val isLocked = !summary.modelLockedBy.isNullOrBlank()
                AssistChip(
                    onClick = { onPatchModel(null, null, null, !isLocked, false) },
                    leadingIcon = {
                        Icon(
                            if (isLocked) Icons.Default.Lock else Icons.Default.LockOpen,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                    },
                    label = { Text(if (isLocked) "Locked" else "Unlocked") },
                )
            }

            Text("Permission mode", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for (mode in PermissionMode.entries) {
                    FilterChip(
                        selected = summary.mode == mode,
                        onClick = { onPatchModel(null, null, mode, null, false) },
                        label = { Text(mode.label()) },
                    )
                }
            }

            Text("Reasoning effort", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (effort in supportedEfforts) {
                    FilterChip(
                        selected = summary.desiredEffort == effort,
                        onClick = { onPatchModel(null, effort, null, null, interruptActiveTurn) },
                        label = { Text(effort.shortLabel()) },
                    )
                }
            }

            if (summary.phase == SessionPhase.WORKING) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "Interrupt running turn when switching model",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Switch(
                        checked = interruptActiveTurn,
                        onCheckedChange = { interruptActiveTurn = it },
                    )
                }
            }

            if (quota.groups.isNotEmpty()) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outline)
                Text("Quota status", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    for (group in quota.groups) {
                        val minPct = group.buckets.minOfOrNull { it.remainingPct } ?: 100
                        val barColor = when {
                            minPct <= 15 -> dux.alertRed
                            minPct <= 40 -> dux.alertAmber
                            else -> MaterialTheme.colorScheme.secondary
                        }
                        Surface(
                            color = MaterialTheme.colorScheme.surfaceContainer,
                            shape = MaterialTheme.shapes.small,
                            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                        ) {
                            Column(
                                modifier = Modifier.width(136.dp).padding(8.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Text(
                                    text = "${group.shortName.ifBlank { group.name }} · $minPct%",
                                    style = MaterialTheme.typography.labelSmall,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                LinearProgressIndicator(
                                    progress = { (minPct.coerceIn(0, 100)) / 100f },
                                    color = barColor,
                                    modifier = Modifier.fillMaxWidth(),
                                )
                            }
                        }
                    }
                }
            }

            OutlinedTextField(
                value = filterQuery,
                onValueChange = { filterQuery = it },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                placeholder = { Text("Filter models or provider") },
            )

            LazyColumn(
                modifier = Modifier.fillMaxWidth().heightIn(max = 300.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(sortedModels, key = { it.canonicalKey() }) { model ->
                    val canonical = model.canonicalKey()
                    val isPinned = pinnedModelIds.contains(canonical) || pinnedModelIds.contains(model.id)
                    val isSelected = summary.modelId == model.id || summary.modelId == canonical
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                onPatchModel(canonical, null, null, null, interruptActiveTurn)
                                onDismiss()
                            },
                        color = if (isSelected) {
                            MaterialTheme.colorScheme.secondaryContainer
                        } else {
                            MaterialTheme.colorScheme.surfaceContainerLow
                        },
                        shape = MaterialTheme.shapes.small,
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = model.name.ifBlank { model.id },
                                    style = MaterialTheme.typography.titleSmall,
                                    fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                                )
                                Text(
                                    text = buildString {
                                        append(model.effectiveProviderSlug())
                                        if (model.leavingSoon) append(" · leaving soon")
                                    },
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            IconButton(onClick = { onTogglePin(canonical) }) {
                                Icon(
                                    imageVector = if (isPinned) Icons.Filled.PushPin else Icons.Outlined.PushPin,
                                    contentDescription = if (isPinned) "Unpin model" else "Pin model",
                                    tint = if (isPinned) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FolderLauncherSheet(
    candidates: List<FolderCandidateDto>,
    loading: Boolean,
    initialCwd: String,
    onRefresh: (String) -> Unit,
    onLaunch: (rawFolderInput: String, title: String?) -> Unit,
    onDismiss: () -> Unit,
) {
    var folderInput by rememberSaveable { mutableStateOf(initialCwd) }
    var sessionTitle by rememberSaveable { mutableStateOf("") }
    val parsed = remember(folderInput) { parseFolderInput(folderInput) }

    LaunchedEffect(Unit) {
        onRefresh(parsed.pathQuery)
    }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 18.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("New session in PC folder", style = MaterialTheme.typography.titleMedium)
                IconButton(onClick = { onRefresh(parsed.pathQuery) }) {
                    if (loading) {
                        CircularProgressIndicator(modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
                    } else {
                        Icon(Icons.Default.Refresh, contentDescription = "Refresh folders")
                    }
                }
            }

            OutlinedTextField(
                value = folderInput,
                onValueChange = {
                    folderInput = it
                    onRefresh(parseFolderInput(it).pathQuery)
                },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                label = { Text("PC directory (append @slug for git worktree)") },
                placeholder = { Text("~/code/gravityzilla @feat-mobile") },
            )

            if (parsed.worktreeSlug != null) {
                Text(
                    text = "Auto-worktree branch slug: @${parsed.worktreeSlug}",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary,
                )
            }

            OutlinedTextField(
                value = sessionTitle,
                onValueChange = { sessionTitle = it },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                label = { Text("Optional session title") },
            )

            Button(
                enabled = parsed.pathQuery.isNotBlank(),
                onClick = {
                    onLaunch(folderInput, sessionTitle.takeIf { it.isNotBlank() })
                    onDismiss()
                },
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(if (parsed.worktreeSlug != null) "Create worktree session" else "Open or create session")
            }

            if (candidates.isNotEmpty()) {
                Text(
                    text = "Recent & matching PC folders",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                LazyColumn(
                    modifier = Modifier.fillMaxWidth().heightIn(max = 260.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    items(candidates, key = { it.cwd }) { folder ->
                        Surface(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable {
                                    val suffix = parsed.worktreeSlug?.let { " @$it" }.orEmpty()
                                    folderInput = "${folder.cwd}$suffix"
                                },
                            color = MaterialTheme.colorScheme.surfaceContainerLow,
                            shape = MaterialTheme.shapes.small,
                            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                        ) {
                            Row(
                                modifier = Modifier.padding(10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Icon(
                                    Icons.Default.Folder,
                                    contentDescription = null,
                                    tint = MaterialTheme.colorScheme.secondary,
                                )
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = folder.name.ifBlank { folder.displayPath },
                                        style = MaterialTheme.typography.titleSmall,
                                    )
                                    Text(
                                        text = buildString {
                                            append(folder.displayPath)
                                            if (folder.markers.isNotEmpty()) {
                                                append(" · ")
                                                append(folder.markers.joinToString(", "))
                                            }
                                        },
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                FilledTonalButton(
                                    onClick = {
                                        val suffix = parsed.worktreeSlug?.let { " @$it" }.orEmpty()
                                        onLaunch("${folder.cwd}$suffix", sessionTitle.takeIf { it.isNotBlank() })
                                        onDismiss()
                                    },
                                ) {
                                    Text("Open")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TriageEditorSheet(
    target: SessionSummaryLite,
    activeSessions: List<SessionSummaryLite>,
    onSave: (parked: Boolean?, cluster: TriState<String>, waitingOn: Set<SessionId>?) -> Unit,
    onDismiss: () -> Unit,
) {
    val initialParked = target.lifecycle.isParked
    val initialCluster = target.triage.cluster.orEmpty()
    var parked by rememberSaveable(target.id.value) { mutableStateOf(initialParked) }
    var clusterText by rememberSaveable(target.id.value) { mutableStateOf(initialCluster) }
    val selectedWaiting = remember(target.id.value) {
        mutableStateListOf<SessionId>().apply { addAll(target.triage.waitingOn) }
    }

    val otherSessions = remember(activeSessions, target.id) {
        activeSessions.filter { it.id != target.id }
    }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = "Triage: ${target.title.ifBlank { target.id.value }}",
                style = MaterialTheme.typography.titleMedium,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text("Park session", style = MaterialTheme.typography.bodyLarge)
                    Text(
                        "Moves session out of Idle until unparked or new turn arrives",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Switch(checked = parked, onCheckedChange = { parked = it })
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = clusterText,
                    onValueChange = { clusterText = it },
                    modifier = Modifier.weight(1f),
                    singleLine = true,
                    label = { Text("Cluster tag") },
                    placeholder = { Text("auth-refactor") },
                )
                if (clusterText.isNotEmpty()) {
                    TextButton(onClick = { clusterText = "" }) {
                        Text("Clear")
                    }
                }
            }

            if (otherSessions.isNotEmpty()) {
                Text(
                    text = "Waiting on blocker sessions",
                    style = MaterialTheme.typography.labelLarge,
                )
                for (other in otherSessions) {
                    val checked = selectedWaiting.contains(other.id)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                if (checked) selectedWaiting.remove(other.id) else selectedWaiting.add(other.id)
                            }
                            .padding(vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Checkbox(
                            checked = checked,
                            onCheckedChange = { isChecked ->
                                if (isChecked) {
                                    if (!selectedWaiting.contains(other.id)) selectedWaiting.add(other.id)
                                } else {
                                    selectedWaiting.remove(other.id)
                                }
                            },
                        )
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = other.title.ifBlank { other.id.value },
                                style = MaterialTheme.typography.bodyMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = other.repoGroup.ifBlank { other.cwd },
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Button(
                    onClick = {
                        val parkedDelta = if (parked != initialParked) parked else null
                        val trimmedCluster = clusterText.trim()
                        val clusterDelta: TriState<String> = when {
                            trimmedCluster == initialCluster -> TriState.Unchanged
                            trimmedCluster.isEmpty() -> TriState.Clear
                            else -> TriState.Set(trimmedCluster)
                        }
                        val nextWaitingSet = selectedWaiting.toSet()
                        val waitingDelta = if (nextWaitingSet != target.triage.waitingOn) {
                            nextWaitingSet
                        } else {
                            null
                        }
                        onSave(parkedDelta, clusterDelta, waitingDelta)
                        onDismiss()
                    },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("Save triage")
                }
                OutlinedButton(onClick = onDismiss) {
                    Text("Cancel")
                }
            }
            Spacer(Modifier.height(8.dp))
        }
    }
}

@Composable
fun RenameSessionDialog(
    target: SessionSummaryLite,
    onConfirm: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    var title by rememberSaveable(target.id.value) { mutableStateOf(target.title) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Rename session") },
        text = {
            OutlinedTextField(
                value = title,
                onValueChange = { title = it },
                singleLine = true,
                label = { Text("Session title") },
            )
        },
        confirmButton = {
            Button(
                enabled = title.isNotBlank(),
                onClick = {
                    onConfirm(title.trim())
                    onDismiss()
                },
            ) {
                Text("Rename")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}

@Composable
fun DeleteSessionDialog(
    target: SessionSummaryLite,
    onConfirm: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Delete session?") },
        text = {
            Text("Permanently remove \"${target.title.ifBlank { target.id.value }}\" from agy-hub?")
        },
        confirmButton = {
            Button(
                onClick = {
                    onConfirm()
                    onDismiss()
                },
            ) {
                Text("Delete")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}
