package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Archive
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PauseCircleOutline
import androidx.compose.material.icons.filled.PlayCircleOutline
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material.icons.filled.Unarchive
import androidx.compose.material3.Badge
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.replica.ReplicaSnapshot
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.TriageAlert
import io.github.segfawlt.gravityzilla.wire.TriageBucket

@Composable
fun TriageDrawerContent(
    replica: ReplicaSnapshot,
    viewedSessionId: SessionId?,
    serverUrl: String,
    connectionStatus: ConnectionStatus,
    onSelectSession: (SessionId) -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenConnection: () -> Unit,
    onTogglePark: (SessionSummaryLite) -> Unit,
    onOpenTriageEditor: (SessionSummaryLite) -> Unit,
    onRenameSession: (SessionSummaryLite) -> Unit,
    onArchiveSession: (SessionSummaryLite) -> Unit,
    onUnarchiveSession: (SessionSummaryLite) -> Unit,
    onDeleteSession: (SessionSummaryLite) -> Unit,
    modifier: Modifier = Modifier,
) {
    var query by rememberSaveable { mutableStateOf("") }
    var showArchived by rememberSaveable { mutableStateOf(false) }

    val bucketed = remember(replica.sessions, query) {
        val needle = query.trim().lowercase()
        replica.sessionsByTriageBucket().mapValues { (_, list) ->
            if (needle.isEmpty()) {
                list
            } else {
                list.filter { s ->
                    s.title.lowercase().contains(needle) ||
                        s.repoGroup.lowercase().contains(needle) ||
                        s.git.branch?.lowercase()?.contains(needle) == true ||
                        s.triage.cluster?.lowercase()?.contains(needle) == true
                }
            }
        }
    }
    val archived = remember(replica.sessions, query, showArchived) {
        if (!showArchived) {
            emptyList()
        } else {
            val needle = query.trim().lowercase()
            replica.archivedSessionsSorted().filter { s ->
                needle.isEmpty() ||
                    s.title.lowercase().contains(needle) ||
                    s.repoGroup.lowercase().contains(needle)
            }
        }
    }

    Surface(
        modifier = modifier.fillMaxHeight(),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
    ) {
        Column(
            modifier = Modifier
                .fillMaxHeight()
                .statusBarsPadding()
                .padding(horizontal = 12.dp, vertical = 10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "gravityzilla",
                        style = MaterialTheme.typography.titleMedium,
                    )
                    ConnectionBadgeRow(
                        serverUrl = serverUrl,
                        status = connectionStatus,
                        onClick = onOpenConnection,
                    )
                }
                IconButton(onClick = onOpenConnection) {
                    Icon(
                        imageVector = Icons.Default.Settings,
                        contentDescription = "Server connection settings",
                    )
                }
            }

            Spacer(Modifier.height(10.dp))

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                OutlinedTextField(
                    value = query,
                    onValueChange = { query = it },
                    modifier = Modifier.weight(1f),
                    singleLine = true,
                    placeholder = { Text("Filter sessions or repo") },
                    leadingIcon = {
                        Icon(Icons.Default.Search, contentDescription = null, modifier = Modifier.size(18.dp))
                    },
                )
                FilledTonalButton(onClick = onOpenNewSession) {
                    Icon(Icons.Default.Add, contentDescription = "New session", modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("New")
                }
            }

            Spacer(Modifier.height(10.dp))
            HorizontalDivider(color = MaterialTheme.colorScheme.outline)

            LazyColumn(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                val orderedBuckets = listOf(
                    TriageBucket.NEEDS_DECISION to "Needs decision",
                    TriageBucket.RUNNING to "Running",
                    TriageBucket.IDLE to "Idle",
                    TriageBucket.PARKED to "Parked",
                )

                for ((bucket, label) in orderedBuckets) {
                    val itemsForBucket = bucketed[bucket].orEmpty()
                    if (itemsForBucket.isNotEmpty()) {
                        item(key = "hdr_${bucket.name}") {
                            BucketHeader(label = label, count = itemsForBucket.size, bucket = bucket)
                        }
                        items(itemsForBucket, key = { it.id.value }) { session ->
                            SessionDrawerRow(
                                session = session,
                                selected = session.id == viewedSessionId,
                                onClick = { onSelectSession(session.id) },
                                onTogglePark = { onTogglePark(session) },
                                onEditTriage = { onOpenTriageEditor(session) },
                                onRename = { onRenameSession(session) },
                                onArchive = { onArchiveSession(session) },
                                onUnarchive = null,
                                onDelete = { onDeleteSession(session) },
                            )
                        }
                    }
                }

                val archivedTotal = replica.archivedSessionsSorted().size
                if (archivedTotal > 0) {
                    item(key = "archived_toggle") {
                        TextButton(
                            onClick = { showArchived = !showArchived },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                if (showArchived) {
                                    "Hide archived ($archivedTotal)"
                                } else {
                                    "Show archived ($archivedTotal)"
                                },
                            )
                        }
                    }
                    if (showArchived) {
                        items(archived, key = { "arch_${it.id.value}" }) { session ->
                            SessionDrawerRow(
                                session = session,
                                selected = session.id == viewedSessionId,
                                onClick = { onUnarchiveSession(session) },
                                onTogglePark = null,
                                onEditTriage = null,
                                onRename = null,
                                onArchive = null,
                                onUnarchive = { onUnarchiveSession(session) },
                                onDelete = { onDeleteSession(session) },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ConnectionBadgeRow(
    serverUrl: String,
    status: ConnectionStatus,
    onClick: () -> Unit,
) {
    val dux = LocalDuxColors.current
    val (dotColor, statusText) = when (status) {
        ConnectionStatus.LIVE -> dux.alertGreen to "Live"
        ConnectionStatus.CONNECTING -> dux.alertAmber to "Connecting"
        ConnectionStatus.RECONNECTING -> dux.alertAmber to "Reconnecting"
        ConnectionStatus.AUTH_ERROR -> dux.alertRed to "Tailscale auth denied"
        ConnectionStatus.DISCONNECTED -> MaterialTheme.colorScheme.onSurfaceVariant to "Not connected"
    }
    val hostShort = serverUrl.removePrefix("https://").removePrefix("http://").ifBlank { "Tap to set Tailscale host" }

    Row(
        modifier = Modifier
            .clip(MaterialTheme.shapes.extraSmall)
            .clickable(onClick = onClick)
            .padding(vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = "$statusText · $hostShort",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun BucketHeader(
    label: String,
    count: Int,
    bucket: TriageBucket,
) {
    val dux = LocalDuxColors.current
    val accent = when (bucket) {
        TriageBucket.NEEDS_DECISION -> dux.alertAmber
        TriageBucket.RUNNING -> MaterialTheme.colorScheme.secondary
        TriageBucket.PARKED -> MaterialTheme.colorScheme.onSurfaceVariant
        TriageBucket.IDLE -> MaterialTheme.colorScheme.primary
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 12.dp, bottom = 4.dp, start = 4.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.labelLarge,
            color = accent,
            fontWeight = FontWeight.SemiBold,
        )
        Badge(containerColor = MaterialTheme.colorScheme.surfaceContainerHighest) {
            Text(text = count.toString(), modifier = Modifier.padding(horizontal = 4.dp))
        }
    }
}

@Composable
private fun SessionDrawerRow(
    session: SessionSummaryLite,
    selected: Boolean,
    onClick: () -> Unit,
    onTogglePark: (() -> Unit)?,
    onEditTriage: (() -> Unit)?,
    onRename: (() -> Unit)?,
    onArchive: (() -> Unit)?,
    onUnarchive: (() -> Unit)?,
    onDelete: (() -> Unit)?,
) {
    val dux = LocalDuxColors.current
    var menuOpen by remember { mutableStateOf(false) }
    val bgColor = if (selected) {
        MaterialTheme.colorScheme.secondaryContainer
    } else {
        MaterialTheme.colorScheme.surfaceContainerLow
    }

    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .clip(MaterialTheme.shapes.small)
            .clickable(onClick = onClick),
        color = bgColor,
        shape = MaterialTheme.shapes.small,
    ) {
        Row(
            modifier = Modifier.padding(start = 10.dp, top = 8.dp, bottom = 8.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val phaseColor = when {
                session.phase == SessionPhase.FAILED ||
                    session.triage.alert is TriageAlert.BlockerFailed -> dux.alertRed
                session.phase == SessionPhase.WAITING_INPUT ||
                    session.hasPendingPrompt -> dux.alertAmber
                session.phase == SessionPhase.WORKING ||
                    session.bgTasks.any { it.running } -> MaterialTheme.colorScheme.secondary
                session.unreadDone -> dux.alertGreen
                else -> MaterialTheme.colorScheme.outline
            }
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .clip(CircleShape)
                    .background(phaseColor),
            )
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = session.title.ifBlank { "Untitled session" },
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = if (selected || session.unreadDone) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                val metaParts = buildList {
                    if (session.repoGroup.isNotBlank()) add(session.repoGroup)
                    session.git.branch?.takeIf { it.isNotBlank() }?.let { add(it) }
                    if (session.git.added > 0 || session.git.modified > 0) {
                        add("+${session.git.added} ~${session.git.modified}")
                    }
                    session.triage.cluster?.takeIf { it.isNotBlank() }?.let { add("#$it") }
                    if (session.triage.waitingOn.isNotEmpty()) {
                        add("waits:${session.triage.waitingOn.size}")
                    }
                }
                if (metaParts.isNotEmpty()) {
                    Text(
                        text = metaParts.joinToString(" · "),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                val subLine = session.busyStep?.takeIf { it.isNotBlank() }
                    ?: session.lastMessagePreview?.takeIf { it.isNotBlank() }
                if (subLine != null) {
                    Text(
                        text = subLine,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.85f),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            Box {
                IconButton(onClick = { menuOpen = true }) {
                    Icon(
                        imageVector = Icons.Default.MoreVert,
                        contentDescription = "Session options",
                        modifier = Modifier.size(18.dp),
                    )
                }
                DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                    if (onTogglePark != null) {
                        val isParked = session.lifecycle.isParked
                        DropdownMenuItem(
                            text = { Text(if (isParked) "Unpark" else "Park") },
                            leadingIcon = {
                                Icon(
                                    if (isParked) Icons.Default.PlayCircleOutline else Icons.Default.PauseCircleOutline,
                                    contentDescription = null,
                                )
                            },
                            onClick = {
                                menuOpen = false
                                onTogglePark()
                            },
                        )
                    }
                    if (onEditTriage != null) {
                        DropdownMenuItem(
                            text = { Text("Edit triage") },
                            leadingIcon = { Icon(Icons.Default.Tune, contentDescription = null) },
                            onClick = {
                                menuOpen = false
                                onEditTriage()
                            },
                        )
                    }
                    if (onRename != null) {
                        DropdownMenuItem(
                            text = { Text("Rename") },
                            leadingIcon = { Icon(Icons.Default.Edit, contentDescription = null) },
                            onClick = {
                                menuOpen = false
                                onRename()
                            },
                        )
                    }
                    if (onArchive != null) {
                        DropdownMenuItem(
                            text = { Text("Archive") },
                            leadingIcon = { Icon(Icons.Default.Archive, contentDescription = null) },
                            onClick = {
                                menuOpen = false
                                onArchive()
                            },
                        )
                    }
                    if (onUnarchive != null) {
                        DropdownMenuItem(
                            text = { Text("Restore") },
                            leadingIcon = { Icon(Icons.Default.Unarchive, contentDescription = null) },
                            onClick = {
                                menuOpen = false
                                onUnarchive()
                            },
                        )
                    }
                    if (onDelete != null) {
                        DropdownMenuItem(
                            text = { Text("Delete", color = MaterialTheme.colorScheme.error) },
                            leadingIcon = {
                                Icon(
                                    Icons.Default.Delete,
                                    contentDescription = null,
                                    tint = MaterialTheme.colorScheme.error,
                                )
                            },
                            onClick = {
                                menuOpen = false
                                onDelete()
                            },
                        )
                    }
                }
            }
        }
    }
}
