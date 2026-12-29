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
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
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
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSpacing
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.motion.rememberReduceMotion
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.ui.readableColumn
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import kotlinx.coroutines.launch
import kotlin.math.PI
import kotlin.math.sin

@Composable
fun MainScaffold(
    state: AppUiState,
    coordinator: AgySessionCoordinator,
) {
    val colors = OpenCodeTheme.colors
    var searchQuery by remember { mutableStateOf("") }
    var drawerOpen by remember { mutableStateOf(false) }
    var btwDrawerOpen by remember { mutableStateOf(false) }
    var showSettings by remember { mutableStateOf(false) }
    var bgExpanded by remember { mutableStateOf(false) }
    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val focusManager = LocalFocusManager.current

    val projection = remember(state, searchQuery) {
        OpenCodeScreenProjector.project(state = state, searchQuery = searchQuery)
    }

    LaunchedEffect(state.viewedSessionId) {
        btwDrawerOpen = false
    }

    LaunchedEffect(drawerOpen, btwDrawerOpen) {
        focusManager.clearFocus()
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
                .navigationBarsPadding(),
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
                searchQuery = searchQuery,
                folderCandidates = state.folderCandidates,
                loadingFolders = state.loadingFolders,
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
                        hasActiveSession = viewed != null,
                        btwOpen = btwDrawerOpen,
                        onToggleBtw = {
                            val next = !btwDrawerOpen
                            btwDrawerOpen = next
                            if (next) drawerOpen = false
                        },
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
                                text = "Not connected to a GravityZilla host",
                                style = OpenCodeTextStyles.headline,
                                color = colors.text,
                            )
                            Text(
                                text = "Open Settings to enter your Tailscale HTTPS host URL.",
                                style = OpenCodeTextStyles.footnote,
                                color = colors.secondaryText,
                                modifier = Modifier.padding(top = 6.dp, bottom = 14.dp),
                            )
                            io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton(onClick = { showSettings = true }) { Text("Open Settings") }
                        }
                    } else {
                        SessionTranscriptView(
                            transcript = projection.transcript,
                            errorText = state.connectionMessage?.takeIf {
                                state.connectionStatus == ConnectionStatus.AUTH_ERROR ||
                                    (state.replica.sessions.isEmpty() && state.connectionStatus == ConnectionStatus.RECONNECTING)
                            },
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
                            quota = state.replica.quota,
                            activeModelId = viewed?.modelId,
                            activeModelName = projection.header.modelName,
                            activeProviderSlug = projection.header.providerSlug,
                            activeEffort = viewed?.effectiveEffort ?: viewed?.desiredEffort,
                            activeMode = viewed?.mode ?: PermissionMode.DEFAULT,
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
                            onSelectModel = { id, eff, mode ->
                                coordinator.patchSessionModel(modelId = id, desiredEffort = eff, mode = mode)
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
    hasActiveSession: Boolean,
    btwOpen: Boolean,
    onToggleBtw: () -> Unit,
    onOpenDrawer: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (!usesSidebar) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .clip(CircleShape)
                    .clickable { onOpenDrawer() },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.SidebarLeft,
                    contentDescription = "Open sessions drawer",
                    size = OpenCodeIconSize.Medium.dp,
                    tint = colors.text,
                )
                if (needsDecisionBadgeCount > 0) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .size(8.dp)
                            .clip(CircleShape)
                            .background(colors.accent),
                    )
                }
            }
        }

        AgentActivityOrb(
            activity = header.activity,
            isDark = colors.isDark,
        )

        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = header.title,
                style = OpenCodeTextStyles.headline,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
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

        ServerConnectionPill(
            status = header.connectionStatus,
            onClick = onOpenSettings,
        )

        if (header.contextFraction > 0.0) {
            val ringColor = when (header.contextTint) {
                ContextRingTint.Destructive -> colors.destructive
                ContextRingTint.Warning -> colors.warning
                ContextRingTint.Normal -> colors.accent
            }
            Canvas(modifier = Modifier.size(18.dp)) {
                val stroke = Stroke(width = 2.2.dp.toPx(), cap = StrokeCap.Round)
                drawArc(
                    color = colors.border,
                    startAngle = -90f,
                    sweepAngle = 360f,
                    useCenter = false,
                    style = stroke,
                )
                drawArc(
                    color = ringColor,
                    startAngle = -90f,
                    sweepAngle = (header.contextFraction.toFloat() * 360f).coerceIn(0f, 360f),
                    useCenter = false,
                    style = stroke,
                )
            }
        }

        if (hasActiveSession) {
            BtwToggleButton(
                count = header.sideQuestionCount,
                working = header.sideQuestionWorking,
                open = btwOpen,
                onClick = onToggleBtw,
            )
        }

        Box(
            modifier = Modifier
                .size(34.dp)
                .clip(CircleShape)
                .clickable { onOpenSettings() },
            contentAlignment = Alignment.Center,
        ) {
            OpenCodeIcon(
                symbol = SFSymbol.Gearshape,
                contentDescription = "Settings",
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
        }
    }
}

@Composable
private fun BtwToggleButton(
    count: Int,
    working: Boolean,
    open: Boolean,
    onClick: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val tint = if (open || working || count > 0) colors.accent else colors.secondaryText
    val label = buildString {
        append("Side questions (/btw)")
        if (count > 0) append(", $count tabs")
        if (working) append(", running")
    }
    if (count > 0 || open) {
        val pillShape = RoundedCornerShape(OpenCodeRadius.control)
        Row(
            modifier = Modifier
                .openCodeTapTarget()
                .clip(pillShape)
                .background(if (open) colors.accent.copy(alpha = 0.16f) else colors.codeBand)
                .openCodeHairline(pillShape)
                .semantics {
                    contentDescription = label
                    role = Role.Button
                }
                .clickable { onClick() }
                .padding(horizontal = 8.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (working) {
                CircularProgressIndicator(
                    modifier = Modifier.size(12.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            } else {
                OpenCodeIcon(
                    symbol = SFSymbol.BubbleLeft,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = tint,
                )
            }
            if (count > 0) {
                Text(
                    text = count.toString(),
                    style = OpenCodeTextStyles.caption2,
                    color = if (open || working) colors.accent else colors.text,
                    maxLines = 1,
                )
            }
        }
    } else {
        Box(
            modifier = Modifier
                .openCodeTapTarget()
                .clip(CircleShape)
                .semantics {
                    contentDescription = label
                    role = Role.Button
                }
                .clickable { onClick() },
            contentAlignment = Alignment.Center,
        ) {
            OpenCodeIcon(
                symbol = SFSymbol.BubbleLeft,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = tint,
            )
        }
    }
}

@Composable
private fun AgentActivityOrb(
    activity: AgentActivityState,
    isDark: Boolean,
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
    val glowAlphaBase = if (isDark) 0.42f else 0.28f

    Canvas(modifier = modifier.size(20.dp)) {
        val center = Offset(size.width / 2f, size.height / 2f)
        val pulse = if (animating) 0.78f + 0.22f * ((sin(pulsePhase) + 1f) * 0.5f) else 1f
        val maxRadius = size.minDimension * 0.5f

        drawCircle(
            brush = Brush.radialGradient(
                colors = listOf(coreColor.copy(alpha = glowAlphaBase * pulse), coreColor.copy(alpha = 0f)),
                center = center,
                radius = maxRadius,
            ),
            radius = maxRadius,
            center = center,
        )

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
    val dotColor = when (status) {
        ConnectionStatus.LIVE -> colors.diffAddedText
        ConnectionStatus.CONNECTING, ConnectionStatus.RECONNECTING -> colors.warning
        ConnectionStatus.AUTH_ERROR -> colors.destructive
        ConnectionStatus.DISCONNECTED -> colors.secondaryText
    }
    val label = when (status) {
        ConnectionStatus.LIVE -> "Live"
        ConnectionStatus.CONNECTING -> "Connecting"
        ConnectionStatus.RECONNECTING -> "Reconnecting"
        ConnectionStatus.AUTH_ERROR -> "Auth error"
        ConnectionStatus.DISCONNECTED -> "Offline"
    }
    val pillShape = RoundedCornerShape(OpenCodeRadius.control)
    Row(
        modifier = Modifier
            .clip(pillShape)
            .background(colors.codeBand)
            .openCodeHairline(pillShape)
            .clickable { onClick() }
            .padding(horizontal = 8.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Box(
            modifier = Modifier
                .size(6.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = label,
            style = OpenCodeTextStyles.caption2,
            color = colors.secondaryText,
            maxLines = 1,
        )
    }
}
