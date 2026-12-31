// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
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
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.AgySessionCoordinator
import io.github.segfawlt.gravityzilla.app.AppUiState
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSpacing
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.motion.rememberReduceMotion
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.ui.readableColumn
import kotlinx.coroutines.launch
import kotlin.math.PI
import kotlin.math.sin

@Composable
fun MainScaffold(
    state: AppUiState,
    coordinator: AgySessionCoordinator,
) {
    val colors = OpenCodeTheme.colors
    var searchQuery by rememberSaveable { mutableStateOf("") }
    var drawerOpen by remember { mutableStateOf(false) }
    var btwDrawerOpen by remember { mutableStateOf(false) }
    var showSettings by rememberSaveable { mutableStateOf(false) }
    var bgExpanded by rememberSaveable { mutableStateOf(false) }
    var usesSidebarLayout by remember { mutableStateOf(false) }
    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val focusManager = LocalFocusManager.current

    val projection = remember(state, searchQuery) {
        OpenCodeScreenProjector.project(state = state, searchQuery = searchQuery)
    }

    val transcriptVisible = !showSettings && !btwDrawerOpen && (usesSidebarLayout || !drawerOpen)
    LaunchedEffect(transcriptVisible) {
        coordinator.setTranscriptVisible(transcriptVisible)
    }

    LaunchedEffect(state.viewedSessionId) {
        btwDrawerOpen = false
    }

    var wasAnyDrawerOpen by remember { mutableStateOf(false) }
    LaunchedEffect(drawerOpen, btwDrawerOpen) {
        val anyOpen = drawerOpen || btwDrawerOpen
        if (anyOpen != wasAnyDrawerOpen) {
            wasAnyDrawerOpen = anyOpen
            focusManager.clearFocus()
        }
    }

    if (showSettings) {
        BackHandler(enabled = true) { showSettings = false }
        SettingsView(
            serverUrl = state.serverUrl,
            connectionStatus = state.connectionStatus,
            connectionMessage = state.connectionMessage,
            appTheme = state.appTheme,
            appearance = state.appearanceColorScheme,
            verbosity = state.transcriptVerbosity,
            onConnect = { coordinator.connect(it) },
            onDisconnect = { coordinator.disconnect() },
            onAppThemeChange = { coordinator.setAppTheme(it) },
            onAppearanceChange = { coordinator.setAppearanceColorScheme(it) },
            onVerbosityChange = { coordinator.setTranscriptVerbosity(it) },
            onBack = { showSettings = false },
            modifier = Modifier
                .statusBarsPadding()
                .navigationBarsPadding()
                .imePadding(),
        )
        return
    }

    LaunchedEffect(state.snackbarMessage) {
        val msg = state.snackbarMessage
        if (!msg.isNullOrBlank()) {
            snackbarHostState.showSnackbar(msg)
            coordinator.clearSnackbar()
        }
    }

    // Registered before SessionDrawerContainer so drawer BackHandler runs with higher precedence.
    BackHandler(enabled = bgExpanded) { bgExpanded = false }

    val viewed = state.viewedSessionId?.let { state.replica.sessions[it] } ?: state.replica.activeDetail?.summary

    Scaffold(
        containerColor = colors.canvas,
        snackbarHost = { SnackbarHost(hostState = snackbarHostState) },
    ) { innerPadding ->
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            SessionDrawerContainer(
                drawerOpen = drawerOpen,
                onDrawerOpenChange = { open ->
                    drawerOpen = open
                    if (open) btwDrawerOpen = false
                },
                drawerSlice = projection.drawer,
                viewedSessionId = state.viewedSessionId,
                serverUrl = state.serverUrl,
                connectionStatus = state.connectionStatus,
                hasConnectionError = projection.header.hasConnectionError,
                searchQuery = searchQuery,
                folderCandidates = state.folderCandidates,
                loadingFolders = state.loadingFolders,
                defaultCwd = viewed?.cwd,
                onSearchQueryChange = { searchQuery = it },
                onSelectSession = { coordinator.selectSession(it) },
                onOpenSettings = { showSettings = true },
                onRenameSession = { id, title -> coordinator.renameSession(id, title) },
                onArchiveSession = { coordinator.archiveSession(it) },
                onUnarchiveSession = { coordinator.unarchiveSession(it) },
                onDeleteSession = { coordinator.deleteSession(it) },
                onPatchTriage = { id, parked, cluster, waitingOn ->
                    coordinator.patchTriage(
                        sessionId = id,
                        parked = parked,
                        cluster = cluster,
                        waitingOn = waitingOn,
                    )
                },
                onRefreshFolders = { coordinator.refreshFolders(it) },
                onLaunchSession = { cwd, title ->
                    coordinator.launchOrCreateSession(rawFolderInput = cwd, title = title)
                },
                rightDrawerOpen = btwDrawerOpen,
                onRightDrawerOpenChange = { open ->
                    btwDrawerOpen = open
                    if (open) drawerOpen = false
                },
                rightDrawerEnabled = viewed != null,
                rightDrawerContent = {
                    SideQuestionDrawerContent(
                        slice = projection.sideQuestions,
                        draft = state.currentBtwDraft(),
                        onDraftChange = { coordinator.updateBtwDraft(it) },
                        onSubmitPrompt = { coordinator.submitBtwPrompt() },
                        onAction = { coordinator.runBtwAction(it) },
                        onDismissSummaryNotice = { coordinator.clearBtwSummaryNotice() },
                        onClose = { btwDrawerOpen = false },
                    )
                },
            ) { usesSidebar ->
                LaunchedEffect(usesSidebar) {
                    usesSidebarLayout = usesSidebar
                }
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(colors.canvas)
                        .imePadding(),
                ) {
                    SessionHeaderBar(
                        header = projection.header,
                        usesSidebar = usesSidebar,
                        needsDecisionBadgeCount = projection.drawer.needsDecisionBadgeCount,
                        onOpenDrawer = {
                            btwDrawerOpen = false
                            drawerOpen = true
                        },
                        onOpenSettings = { showSettings = true },
                    )

                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(1.dp)
                            .background(colors.border),
                    )

                    if (state.connectionStatus == ConnectionStatus.DISCONNECTED && state.replica.sessions.isEmpty()) {
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxWidth()
                                .padding(24.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Text(
                                text = "Not connected to host",
                                style = OpenCodeTextStyles.headline,
                                color = colors.text,
                            )
                            Text(
                                text = "Open Settings to enter your Tailscale HTTPS host URL.",
                                style = OpenCodeTextStyles.footnote,
                                color = colors.secondaryText,
                                modifier = Modifier.padding(top = 6.dp, bottom = 14.dp),
                            )
                            if (projection.header.hasConnectionError && !projection.header.connectionErrorMessage.isNullOrBlank()) {
                                Text(
                                    text = projection.header.connectionErrorMessage,
                                    style = OpenCodeTextStyles.caption1,
                                    color = colors.destructive,
                                    modifier = Modifier.padding(bottom = 12.dp),
                                )
                            }
                            io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton(onClick = { showSettings = true }) { Text("Open Settings") }
                        }
                    } else {
                        SessionTranscriptView(
                            sessionId = viewed?.id?.value,
                            transcript = projection.transcript,
                            errorText = projection.header.connectionErrorMessage,
                            unreadDone = viewed?.unreadDone == true,
                            onLoadOlder = { coordinator.loadOlderMessages() },
                            modifier = Modifier.weight(1f),
                        )
                    }

                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = OpenCodeSpacing.s16, vertical = OpenCodeSpacing.s8),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        BackgroundWorkPanel(
                            slice = projection.backgroundWork,
                            expanded = bgExpanded,
                            onToggleExpanded = { bgExpanded = !bgExpanded },
                            modifier = Modifier.readableColumn(),
                        )
                        RequestDockView(
                            slice = projection.requestDock,
                            onReplyDialog = { reqId, choice -> coordinator.replyDialog(reqId, choice) },
                            onReplyElicitation = { reqId, action, values ->
                                coordinator.replyElicitation(reqId, action, values)
                            },
                            onToastAction = { tid, aid, token -> coordinator.triggerToastAction(tid, aid, token) },
                            modifier = Modifier.readableColumn(),
                        )
                        SessionViewComposer(
                            sessionId = viewed?.id?.value,
                            draft = state.currentPromptDraft(),
                            attachments = state.currentAttachments(),
                            availableCommands = state.replica.availableCommands,
                            models = state.replica.models,
                            pinnedModelIds = state.replica.pinnedModelIds,
                            activeModelId = viewed?.modelId,
                            activeModelName = projection.header.modelName,
                            activeProviderSlug = projection.header.providerSlug,
                            activeEffort = viewed?.effectiveEffort ?: viewed?.desiredEffort,
                            isWorking = projection.transcript.isWorking,
                            pendingOutbox = state.pendingOutbox,
                            onDraftChange = { coordinator.updatePromptDraft(it) },
                            onAddAttachment = { coordinator.addAttachment(it) },
                            onRemoveAttachment = { coordinator.removeAttachment(it) },
                            onAttachmentError = { msg -> scope.launch { snackbarHostState.showSnackbar(msg) } },
                            onSend = { delivery -> coordinator.sendCurrentPrompt(delivery) },
                            onCancelTurn = { coordinator.cancelActiveTurn() },
                            onRetryOutbox = { coordinator.retryFailedPrompt() },
                            onDismissOutbox = { coordinator.dismissFailedPrompt() },
                            onOpenBtw = {
                                drawerOpen = false
                                btwDrawerOpen = true
                            },
                            onSelectModel = { id, eff ->
                                coordinator.patchSessionModel(modelId = id, desiredEffort = eff)
                            },
                            onTogglePinModel = { coordinator.togglePinModel(it) },
                            modifier = Modifier.readableColumn(),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SessionHeaderBar(
    header: OpenCodeHeaderSlice,
    usesSidebar: Boolean,
    needsDecisionBadgeCount: Int,
    onOpenDrawer: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        val titleShape = RoundedCornerShape(OpenCodeRadius.control)
        val titleModifier = if (!usesSidebar) {
            Modifier
                .weight(1f)
                .openCodeTapTarget()
                .clip(titleShape)
                .semantics(mergeDescendants = true) {
                    contentDescription = buildString {
                        append(header.title)
                        if (header.subtitle.isNotBlank()) {
                            append(", ")
                            append(header.subtitle)
                        }
                        if (needsDecisionBadgeCount > 0) {
                            val noun = if (needsDecisionBadgeCount == 1) "session needs" else "sessions need"
                            append(", ")
                            append(needsDecisionBadgeCount)
                            append(" ")
                            append(noun)
                            append(" attention")
                        }
                        append(". Open sessions sidebar")
                    }
                    role = Role.Button
                }
                .clickable { onOpenDrawer() }
                .padding(horizontal = 6.dp, vertical = 4.dp)
        } else {
            Modifier
                .weight(1f)
                .padding(horizontal = 6.dp, vertical = 4.dp)
        }

        Row(
            modifier = titleModifier,
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            AgentActivityOrb(
                activity = header.activity,
            )

            Column(modifier = Modifier.weight(1f, fill = false)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = header.title,
                        style = OpenCodeTextStyles.headline,
                        color = colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (!usesSidebar && needsDecisionBadgeCount > 0) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(colors.accent),
                        )
                    }
                }
                if (header.subtitle.isNotBlank()) {
                    Text(
                        text = header.subtitle,
                        style = OpenCodeTextStyles.caption2,
                        color = colors.secondaryText,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }

        if (header.hasConnectionError) {
            ServerConnectionPill(
                status = header.connectionStatus,
                onClick = onOpenSettings,
            )
        }
    }
}

@Composable
private fun AgentActivityOrb(
    activity: AgentActivityState,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    val reduceMotion = rememberReduceMotion()
    val animating = !reduceMotion && (
        activity == AgentActivityState.Thinking ||
            activity == AgentActivityState.RunningTool ||
            activity == AgentActivityState.WaitingPermission
        )
    val pulsePhase = if (animating) {
        val transition = rememberInfiniteTransition(label = "agent_orb")
        val phase by transition.animateFloat(
            initialValue = 0f,
            targetValue = (2.0 * PI).toFloat(),
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 1600, easing = LinearEasing),
                repeatMode = RepeatMode.Restart,
            ),
            label = "orb_phase",
        )
        phase
    } else {
        0f
    }

    val coreColor = when (activity) {
        AgentActivityState.Thinking -> colors.accent
        AgentActivityState.RunningTool -> colors.accent
        AgentActivityState.WaitingPermission -> colors.warning
        AgentActivityState.Error -> colors.destructive
        AgentActivityState.Done -> colors.diffAddedText
        AgentActivityState.Idle -> colors.secondaryText
    }

    Canvas(modifier = modifier.size(20.dp)) {
        val center = Offset(size.width / 2f, size.height / 2f)
        val pulse = if (animating) 0.78f + 0.22f * ((sin(pulsePhase) + 1f) * 0.5f) else 1f
        val dotRadius = 1.15.dp.toPx()
        val spacing = size.minDimension / 4f
        for (gx in -1..1) {
            for (gy in -1..1) {
                val distSq = (gx * gx + gy * gy).toFloat()
                val alphaFactor = when {
                    gx == 0 && gy == 0 -> 1f
                    distSq <= 1f -> 0.7f * pulse
                    else -> 0.35f * pulse
                }
                drawCircle(
                    color = coreColor.copy(alpha = alphaFactor.coerceIn(0.15f, 1f)),
                    radius = if (gx == 0 && gy == 0) dotRadius * 1.4f else dotRadius,
                    center = Offset(center.x + gx * spacing, center.y + gy * spacing),
                )
            }
        }
    }
}

@Composable
private fun ServerConnectionPill(
    status: ConnectionStatus,
    onClick: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val label = if (status == ConnectionStatus.AUTH_ERROR) "Auth error" else "Connection error"
    val pillShape = RoundedCornerShape(OpenCodeRadius.control)
    Row(
        modifier = Modifier
            .openCodeTapTarget()
            .clip(pillShape)
            .background(colors.codeBand)
            .openCodeHairline(pillShape)
            .semantics(mergeDescendants = true) {
                role = Role.Button
                contentDescription = "$label. Open Settings"
            }
            .clickable { onClick() }
            .padding(horizontal = 8.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Box(
            modifier = Modifier
                .size(6.dp)
                .clip(CircleShape)
                .background(colors.destructive),
        )
        Text(
            text = label,
            style = OpenCodeTextStyles.caption2,
            color = colors.destructive,
            maxLines = 1,
        )
    }
}
