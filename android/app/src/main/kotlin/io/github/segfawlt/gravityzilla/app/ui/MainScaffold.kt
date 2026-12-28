package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.VerticalDivider
import androidx.compose.material3.rememberDrawerState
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
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.ActiveWorkspaceTab
import io.github.segfawlt.gravityzilla.app.AgySessionCoordinator
import io.github.segfawlt.gravityzilla.app.AppUiState
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import kotlinx.coroutines.launch

@Composable
fun MainScaffold(
    state: AppUiState,
    coordinator: AgySessionCoordinator,
) {
    val snackbarHostState = remember { SnackbarHostState() }
    val drawerState = rememberDrawerState(initialValue = DrawerValue.Closed)
    val uiScope = rememberCoroutineScope()

    var showConnectionSheet by rememberSaveable { mutableStateOf(false) }
    var autoPromptedConnection by rememberSaveable { mutableStateOf(false) }
    var showModelSheet by rememberSaveable { mutableStateOf(false) }
    var showFolderSheet by rememberSaveable { mutableStateOf(false) }
    var triageTarget by remember { mutableStateOf<SessionSummaryLite?>(null) }
    var renameTarget by remember { mutableStateOf<SessionSummaryLite?>(null) }
    var deleteTarget by remember { mutableStateOf<SessionSummaryLite?>(null) }

    LaunchedEffect(state.serverUrl, state.connectionStatus) {
        if (!autoPromptedConnection &&
            state.serverUrl.isBlank() &&
            state.connectionStatus == ConnectionStatus.DISCONNECTED
        ) {
            autoPromptedConnection = true
            showConnectionSheet = true
        }
    }

    LaunchedEffect(state.snackbarMessage) {
        val msg = state.snackbarMessage ?: return@LaunchedEffect
        snackbarHostState.showSnackbar(msg)
        coordinator.clearSnackbar()
    }

    val currentSummary: SessionSummaryLite? = state.viewedSessionId?.let { state.replica.sessions[it] }
        ?: state.replica.activeDetail?.summary

    BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
        val expandedWindow = maxWidth >= 840.dp

        val drawerBody: @Composable (Modifier) -> Unit = { mod ->
            TriageDrawerContent(
                replica = state.replica,
                viewedSessionId = state.viewedSessionId,
                serverUrl = state.serverUrl,
                connectionStatus = state.connectionStatus,
                onSelectSession = { sid ->
                    coordinator.selectSession(sid)
                    if (!expandedWindow) {
                        uiScope.launch { drawerState.close() }
                    }
                },
                onOpenNewSession = {
                    if (!expandedWindow) {
                        uiScope.launch { drawerState.close() }
                    }
                    showFolderSheet = true
                },
                onOpenConnection = {
                    if (!expandedWindow) {
                        uiScope.launch { drawerState.close() }
                    }
                    showConnectionSheet = true
                },
                onTogglePark = { session ->
                    coordinator.patchTriage(
                        sessionId = session.id,
                        parked = !session.lifecycle.isParked,
                    )
                },
                onOpenTriageEditor = { session -> triageTarget = session },
                onRenameSession = { session -> renameTarget = session },
                onArchiveSession = { session -> coordinator.archiveSession(session.id) },
                onUnarchiveSession = { session -> coordinator.unarchiveSession(session.id) },
                onDeleteSession = { session -> deleteTarget = session },
                modifier = mod,
            )
        }

        val workspaceContent: @Composable (Modifier) -> Unit = { mod ->
            WorkspacePane(
                state = state,
                currentSummary = currentSummary,
                expandedWindow = expandedWindow,
                snackbarHostState = snackbarHostState,
                onOpenDrawer = { uiScope.launch { drawerState.open() } },
                onOpenConnection = { showConnectionSheet = true },
                onOpenModelPicker = {
                    if (currentSummary != null) {
                        showModelSheet = true
                    } else {
                        showConnectionSheet = true
                    }
                },
                onNotice = { msg -> uiScope.launch { snackbarHostState.showSnackbar(msg) } },
                coordinator = coordinator,
                modifier = mod,
            )
        }

        if (expandedWindow) {
            Row(modifier = Modifier.fillMaxSize()) {
                drawerBody(Modifier.width(320.dp).fillMaxHeight())
                VerticalDivider(color = MaterialTheme.colorScheme.outline)
                workspaceContent(Modifier.weight(1f).fillMaxHeight())
            }
        } else {
            ModalNavigationDrawer(
                drawerState = drawerState,
                drawerContent = {
                    ModalDrawerSheet(modifier = Modifier.width(320.dp)) {
                        drawerBody(Modifier.fillMaxSize())
                    }
                },
            ) {
                workspaceContent(Modifier.fillMaxSize())
            }
        }
    }

    if (showConnectionSheet) {
        ConnectionSheet(
            currentUrl = state.serverUrl,
            status = state.connectionStatus,
            statusMessage = state.connectionMessage,
            preferDarkTheme = state.preferDarkTheme,
            onConnect = coordinator::connect,
            onDisconnect = coordinator::disconnect,
            onToggleDarkTheme = coordinator::setThemePreference,
            onDismiss = { showConnectionSheet = false },
        )
    }

    if (showModelSheet && currentSummary != null) {
        ModelPickerSheet(
            summary = currentSummary,
            models = state.replica.models,
            pinnedModelIds = state.replica.pinnedModelIds,
            quota = state.replica.quota,
            onPatchModel = { modelId, effort, mode, locked, forceInterrupt ->
                coordinator.patchSessionModel(
                    modelId = modelId,
                    desiredEffort = effort,
                    mode = mode,
                    locked = locked,
                    forceInterrupt = forceInterrupt,
                )
            },
            onTogglePin = coordinator::togglePinModel,
            onDismiss = { showModelSheet = false },
        )
    }

    if (showFolderSheet) {
        FolderLauncherSheet(
            candidates = state.folderCandidates,
            loading = state.loadingFolders,
            initialCwd = currentSummary?.cwd.orEmpty(),
            onRefresh = coordinator::refreshFolders,
            onLaunch = { rawInput, title ->
                coordinator.launchOrCreateSession(rawFolderInput = rawInput, title = title)
            },
            onDismiss = { showFolderSheet = false },
        )
    }

    triageTarget?.let { target ->
        val freshTarget = state.replica.sessions[target.id] ?: target
        TriageEditorSheet(
            target = freshTarget,
            activeSessions = state.replica.activeSessionsSorted(),
            onSave = { parked, cluster, waitingOn ->
                coordinator.patchTriage(
                    sessionId = freshTarget.id,
                    parked = parked,
                    cluster = cluster,
                    waitingOn = waitingOn,
                )
            },
            onDismiss = { triageTarget = null },
        )
    }

    renameTarget?.let { target ->
        RenameSessionDialog(
            target = target,
            onConfirm = { newTitle -> coordinator.renameSession(target.id, newTitle) },
            onDismiss = { renameTarget = null },
        )
    }

    deleteTarget?.let { target ->
        DeleteSessionDialog(
            target = target,
            onConfirm = { coordinator.deleteSession(target.id) },
            onDismiss = { deleteTarget = null },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun WorkspacePane(
    state: AppUiState,
    currentSummary: SessionSummaryLite?,
    expandedWindow: Boolean,
    snackbarHostState: SnackbarHostState,
    onOpenDrawer: () -> Unit,
    onOpenConnection: () -> Unit,
    onOpenModelPicker: () -> Unit,
    onNotice: (String) -> Unit,
    coordinator: AgySessionCoordinator,
    modifier: Modifier = Modifier,
) {
    val dux = LocalDuxColors.current
    val otherNeedsDecisionCount = remember(state.replica.sessions, state.viewedSessionId) {
        state.replica.needsDecisionCountExcluding(state.viewedSessionId)
    }
    val detail = state.replica.activeDetail
        ?.takeIf { it.summary.id == state.viewedSessionId }

    Scaffold(
        modifier = modifier,
        snackbarHost = { SnackbarHost(hostState = snackbarHostState) },
        topBar = {
            Column {
                TopAppBar(
                    navigationIcon = {
                        if (!expandedWindow) {
                            IconButton(onClick = onOpenDrawer) {
                                BadgedBox(
                                    badge = {
                                        if (otherNeedsDecisionCount > 0) {
                                            Badge(
                                                containerColor = dux.alertAmber,
                                                modifier = Modifier.semantics {
                                                    contentDescription = "$otherNeedsDecisionCount other sessions need a decision"
                                                },
                                            ) {
                                                Text(otherNeedsDecisionCount.toString())
                                            }
                                        }
                                    },
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.Menu,
                                        contentDescription = "Open sessions drawer",
                                    )
                                }
                            }
                        }
                    },
                    title = {
                        Column {
                            Text(
                                text = currentSummary?.title?.ifBlank { "Untitled session" }
                                    ?: "gravityzilla",
                                style = MaterialTheme.typography.titleMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            val subtitle = buildHeaderSubtitle(currentSummary, state.connectionStatus)
                            if (subtitle.isNotEmpty()) {
                                Text(
                                    text = subtitle,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    },
                    actions = {
                        if (currentSummary != null) {
                            FilledTonalButton(
                                onClick = onOpenModelPicker,
                                modifier = Modifier.padding(end = 8.dp),
                            ) {
                                Icon(Icons.Default.Tune, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                val shortModel = currentSummary.modelName
                                    .ifBlank { currentSummary.modelId }
                                    .ifBlank { "Model" }
                                    .take(16)
                                Text("$shortModel · ${currentSummary.mode.label()}")
                            }
                        } else {
                            val dotColor = when (state.connectionStatus) {
                                ConnectionStatus.LIVE -> dux.alertGreen
                                ConnectionStatus.CONNECTING,
                                ConnectionStatus.RECONNECTING -> dux.alertAmber
                                ConnectionStatus.AUTH_ERROR -> dux.alertRed
                                ConnectionStatus.DISCONNECTED -> MaterialTheme.colorScheme.outline
                            }
                            FilledTonalButton(
                                onClick = onOpenConnection,
                                modifier = Modifier.padding(end = 8.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(8.dp)
                                        .clip(CircleShape)
                                        .background(dotColor),
                                )
                                Spacer(Modifier.width(6.dp))
                                Text("Host")
                            }
                        }
                    },
                )

                // Workspace tabs: strictly Session and /btw (Margin tab deferred per operator scope)
                val tabIndex = when (state.activeTab) {
                    ActiveWorkspaceTab.SESSION -> 0
                    ActiveWorkspaceTab.BTW -> 1
                }
                TabRow(selectedTabIndex = tabIndex) {
                    Tab(
                        selected = state.activeTab == ActiveWorkspaceTab.SESSION,
                        onClick = { coordinator.setActiveTab(ActiveWorkspaceTab.SESSION) },
                        text = { Text("Session") },
                    )
                    Tab(
                        selected = state.activeTab == ActiveWorkspaceTab.BTW,
                        onClick = { coordinator.setActiveTab(ActiveWorkspaceTab.BTW) },
                        text = {
                            val btwCount = detail?.btwTabs?.size ?: 0
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Text("/btw")
                                if (btwCount > 0) {
                                    Badge(
                                        modifier = Modifier.semantics {
                                            contentDescription = "$btwCount active /btw tabs"
                                        },
                                    ) {
                                        Text(btwCount.toString())
                                    }
                                }
                            }
                        },
                    )
                }
                HorizontalDivider(color = MaterialTheme.colorScheme.outline)
            }
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            ApprovalOverlayColumn(
                viewedSessionId = state.viewedSessionId,
                dialogs = state.replica.pendingDialogs,
                elicitations = state.replica.pendingElicitations,
                toasts = state.replica.activeToasts,
                onSelectSession = coordinator::selectSession,
                onReplyDialog = coordinator::replyDialog,
                onReplyElicitation = coordinator::replyElicitation,
                onToastAction = coordinator::triggerToastAction,
            )

            when (state.activeTab) {
                ActiveWorkspaceTab.SESSION -> {
                    SessionTranscriptTab(
                        detail = detail,
                        liveThinkingMsgId = state.replica.liveThinkingMsgId,
                        loadingDetail = state.loadingDetail,
                        loadingOlder = state.loadingOlder,
                        onLoadOlder = coordinator::loadOlderMessages,
                        onCopiedNotice = onNotice,
                        modifier = Modifier.weight(1f),
                    )
                    ComposerBar(
                        enabled = state.viewedSessionId != null &&
                            state.connectionStatus == ConnectionStatus.LIVE,
                        draft = state.currentPromptDraft(),
                        attachments = state.currentAttachments(),
                        availableCommands = state.replica.availableCommands,
                        sessionPhase = currentSummary?.phase,
                        pendingOutbox = state.pendingOutbox?.takeIf { it.sessionId == state.viewedSessionId },
                        onDraftChange = coordinator::updatePromptDraft,
                        onAddAttachment = coordinator::addAttachment,
                        onAttachmentError = onNotice,
                        onRemoveAttachment = coordinator::removeAttachment,
                        onSendPrompt = coordinator::sendCurrentPrompt,
                        onCancelTurn = coordinator::cancelActiveTurn,
                        onRetryOutbox = coordinator::retryFailedPrompt,
                        onDismissOutbox = coordinator::dismissFailedPrompt,
                    )
                }

                ActiveWorkspaceTab.BTW -> {
                    BtwTabView(
                        detail = detail,
                        btwDraft = state.currentBtwDraft(),
                        summaryNotice = state.btwSummaryNotice,
                        onDraftChange = coordinator::updateBtwDraft,
                        onDismissSummary = coordinator::clearBtwSummaryNotice,
                        onBtwAction = coordinator::runBtwAction,
                        onCopiedNotice = onNotice,
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }
    }
}

private fun buildHeaderSubtitle(
    summary: SessionSummaryLite?,
    connectionStatus: ConnectionStatus,
): String {
    if (summary == null) {
        return when (connectionStatus) {
            ConnectionStatus.LIVE -> "Connected over Tailscale"
            ConnectionStatus.CONNECTING -> "Connecting..."
            ConnectionStatus.RECONNECTING -> "Reconnecting..."
            ConnectionStatus.AUTH_ERROR -> "Tailscale auth denied (403)"
            ConnectionStatus.DISCONNECTED -> "Not connected"
        }
    }
    return buildList {
        if (summary.repoGroup.isNotBlank()) add(summary.repoGroup)
        summary.git.branch?.takeIf { it.isNotBlank() }?.let { add(it) }
        if (summary.maxContextTokens > 0L) {
            val pct = ((summary.contextTokens * 100L) / summary.maxContextTokens).coerceIn(0L, 100L)
            add("${pct}% ctx")
        }
        if (connectionStatus == ConnectionStatus.RECONNECTING) {
            add("reconnecting")
        }
    }.joinToString(" · ")
}
