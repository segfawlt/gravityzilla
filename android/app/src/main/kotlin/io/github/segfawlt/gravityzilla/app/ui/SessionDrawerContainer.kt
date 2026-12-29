// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.ui.OpenCodeAlertDialog
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSearchField
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeSheetHandle
import io.github.segfawlt.gravityzilla.ui.OpenCodeSwitch
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextField
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.motion.MotionSpring
import io.github.segfawlt.gravityzilla.ui.motion.rememberReduceMotion
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.wire.FolderCandidateDto
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.TriState
import io.github.segfawlt.gravityzilla.wire.parseFolderInput
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

enum class DrawerDragTarget {
    NONE,
    IGNORE,
    LEFT,
    RIGHT,
}

const val RIGHT_EDGE_EXCLUSION_DP = 28f
const val DRAWER_COMMIT_FRACTION = 0.28f
const val DRAWER_FLING_VELOCITY_DP_PER_SEC = 520f

fun resolveInitialDrawerDragTarget(
    startX: Float,
    dragDeltaX: Float,
    containerWidthPx: Float,
    rightEdgeExclusionPx: Float,
    leftOpen: Boolean,
    rightOpen: Boolean,
    leftEnabled: Boolean,
    rightEnabled: Boolean,
): DrawerDragTarget {
    if (leftOpen) return if (leftEnabled) DrawerDragTarget.LEFT else DrawerDragTarget.IGNORE
    if (rightOpen) return if (rightEnabled) DrawerDragTarget.RIGHT else DrawerDragTarget.IGNORE
    if (dragDeltaX > 0f) {
        return if (leftEnabled) DrawerDragTarget.LEFT else DrawerDragTarget.IGNORE
    }
    if (dragDeltaX < 0f) {
        if (!rightEnabled) return DrawerDragTarget.IGNORE
        return if (startX >= containerWidthPx - rightEdgeExclusionPx) {
            DrawerDragTarget.IGNORE
        } else {
            DrawerDragTarget.RIGHT
        }
    }
    return DrawerDragTarget.NONE
}

fun stepDrawerDrag(
    target: DrawerDragTarget,
    currentOffsetPx: Float,
    dragAmountX: Float,
    leftWidthPx: Float,
    rightWidthPx: Float,
): Float = when (target) {
    DrawerDragTarget.LEFT -> (currentOffsetPx + dragAmountX).coerceIn(-leftWidthPx, 0f)
    DrawerDragTarget.RIGHT -> (currentOffsetPx - dragAmountX).coerceIn(0f, rightWidthPx)
    DrawerDragTarget.NONE,
    DrawerDragTarget.IGNORE,
    -> currentOffsetPx
}

fun settleDrawerDrag(
    target: DrawerDragTarget,
    offsetPx: Float,
    leftWidthPx: Float,
    rightWidthPx: Float,
    wasOpen: Boolean = false,
    velocityX: Float = 0f,
    flingVelocityPxPerSec: Float = 1560f,
    commitFraction: Float = DRAWER_COMMIT_FRACTION,
): Boolean = when (target) {
    DrawerDragTarget.LEFT -> when {
        velocityX >= flingVelocityPxPerSec -> true
        velocityX <= -flingVelocityPxPerSec -> false
        wasOpen -> offsetPx > -leftWidthPx * commitFraction
        else -> offsetPx >= -leftWidthPx * (1f - commitFraction)
    }
    DrawerDragTarget.RIGHT -> when {
        velocityX <= -flingVelocityPxPerSec -> true
        velocityX >= flingVelocityPxPerSec -> false
        wasOpen -> offsetPx > rightWidthPx * (1f - commitFraction)
        else -> offsetPx >= rightWidthPx * commitFraction
    }
    DrawerDragTarget.NONE,
    DrawerDragTarget.IGNORE,
    -> false
}

@Composable
fun SessionDrawerContainer(
    drawerOpen: Boolean,
    onDrawerOpenChange: (Boolean) -> Unit,
    drawerSlice: OpenCodeDrawerSlice,
    viewedSessionId: SessionId?,
    serverUrl: String,
    connectionStatus: ConnectionStatus,
    hasConnectionError: Boolean = false,
    searchQuery: String,
    folderCandidates: List<FolderCandidateDto>,
    loadingFolders: Boolean,
    onSearchQueryChange: (String) -> Unit,
    onSelectSession: (SessionId) -> Unit,
    onOpenSettings: () -> Unit,
    onRenameSession: (SessionId, String) -> Unit,
    onArchiveSession: (SessionId) -> Unit,
    onUnarchiveSession: (SessionId) -> Unit,
    onDeleteSession: (SessionId) -> Unit,
    onPatchTriage: (SessionId, Boolean?, TriState<String>, Set<SessionId>?) -> Unit,
    onRefreshFolders: (String) -> Unit,
    onLaunchSession: (cwd: String, title: String?) -> Unit,
    rightDrawerOpen: Boolean = false,
    onRightDrawerOpenChange: (Boolean) -> Unit = {},
    rightDrawerEnabled: Boolean = false,
    rightDrawerContent: @Composable () -> Unit = {},
    content: @Composable (usesSidebar: Boolean) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    var renameTarget by remember { mutableStateOf<SessionSummaryLite?>(null) }
    var triageTarget by remember { mutableStateOf<SessionSummaryLite?>(null) }
    var showArchivedSheet by remember { mutableStateOf(false) }
    var showNewSessionSheet by remember { mutableStateOf(false) }

    BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
        val usesSidebar = maxWidth >= 840.dp
        val drawerWidth = 308.dp
        val rightDrawerWidth = minOf(360.dp, (maxWidth - 36.dp).coerceAtLeast(260.dp))
        val density = LocalDensity.current
        val scope = rememberCoroutineScope()
        val reduceMotion = rememberReduceMotion()
        val drawerSpringSpec = remember(reduceMotion) {
            MotionSpring(duration = 0.28, bounce = 0.0).animation<Float>(
                reduceMotion = reduceMotion,
                visibilityThreshold = 0.5f,
            )
        }
        val containerWidthPx = with(density) { maxWidth.toPx() }
        val drawerWidthPx = with(density) { drawerWidth.toPx() }
        val rightDrawerWidthPx = with(density) { rightDrawerWidth.toPx() }
        val rightEdgeExclusionPx = with(density) { RIGHT_EDGE_EXCLUSION_DP.dp.toPx() }
        val flingVelocityPx = with(density) { DRAWER_FLING_VELOCITY_DP_PER_SEC.dp.toPx() }

        val leftOffsetAnim = remember { Animatable(if (drawerOpen) 0f else -drawerWidthPx) }
        val rightRevealAnim = remember {
            Animatable(if (rightDrawerOpen && rightDrawerEnabled) rightDrawerWidthPx else 0f)
        }
        var leftInitialized by remember { mutableStateOf(drawerWidthPx > 0f) }
        var rightInitialized by remember { mutableStateOf(rightDrawerWidthPx > 0f) }
        var lastLeftWidthPx by remember { mutableFloatStateOf(drawerWidthPx) }
        var lastRightWidthPx by remember { mutableFloatStateOf(rightDrawerWidthPx) }
        var isDraggingLeft by remember { mutableStateOf(false) }
        var isDraggingRight by remember { mutableStateOf(false) }
        val pendingVelocities = remember { FloatArray(2) }

        val currentDrawerOpen by rememberUpdatedState(drawerOpen)
        val currentRightDrawerOpen by rememberUpdatedState(rightDrawerOpen)
        val currentRightDrawerEnabled by rememberUpdatedState(rightDrawerEnabled)
        val currentOnDrawerOpenChange by rememberUpdatedState(onDrawerOpenChange)
        val currentOnRightDrawerOpenChange by rememberUpdatedState(onRightDrawerOpenChange)
        val currentReduceMotion by rememberUpdatedState(reduceMotion)
        val currentSpringSpec by rememberUpdatedState(drawerSpringSpec)

        LaunchedEffect(drawerOpen, drawerWidthPx, usesSidebar, reduceMotion) {
            if (drawerWidthPx <= 0f) return@LaunchedEffect
            val initVel = pendingVelocities[0]
            pendingVelocities[0] = 0f
            val widthChanged = drawerWidthPx != lastLeftWidthPx
            lastLeftWidthPx = drawerWidthPx
            leftOffsetAnim.updateBounds(lowerBound = -drawerWidthPx, upperBound = 0f)
            val target = if (drawerOpen) 0f else -drawerWidthPx
            if (!leftInitialized || usesSidebar || widthChanged) {
                leftOffsetAnim.snapTo(target)
                leftInitialized = true
                return@LaunchedEffect
            }
            if (!isDraggingLeft && leftOffsetAnim.targetValue != target) {
                leftOffsetAnim.animateTo(
                    targetValue = target,
                    animationSpec = drawerSpringSpec,
                    initialVelocity = initVel,
                )
            }
        }

        LaunchedEffect(rightDrawerOpen, rightDrawerEnabled, rightDrawerWidthPx, reduceMotion) {
            if (rightDrawerWidthPx <= 0f) return@LaunchedEffect
            val initVel = pendingVelocities[1]
            pendingVelocities[1] = 0f
            val widthChanged = rightDrawerWidthPx != lastRightWidthPx
            lastRightWidthPx = rightDrawerWidthPx
            rightRevealAnim.updateBounds(lowerBound = 0f, upperBound = rightDrawerWidthPx)
            val target = if (rightDrawerOpen && rightDrawerEnabled) rightDrawerWidthPx else 0f
            if (!rightInitialized || widthChanged) {
                rightRevealAnim.snapTo(target)
                rightInitialized = true
                return@LaunchedEffect
            }
            if (!isDraggingRight && rightRevealAnim.targetValue != target) {
                rightRevealAnim.animateTo(
                    targetValue = target,
                    animationSpec = drawerSpringSpec,
                    initialVelocity = initVel,
                )
            }
        }

        val leftVisible by remember(drawerWidthPx) {
            derivedStateOf { drawerOpen || leftOffsetAnim.value > -drawerWidthPx + 0.5f }
        }
        val rightVisible by remember {
            derivedStateOf { (rightDrawerOpen && rightDrawerEnabled) || rightRevealAnim.value > 0.5f }
        }

        BackHandler(enabled = rightDrawerOpen) {
            onRightDrawerOpenChange(false)
        }
        BackHandler(enabled = !usesSidebar && drawerOpen) {
            onDrawerOpenChange(false)
        }

        if (usesSidebar) {
            Row(modifier = Modifier.fillMaxSize()) {
                DrawerPanelContent(
                    drawerSlice = drawerSlice,
                    viewedSessionId = viewedSessionId,
                    serverUrl = serverUrl,
                    connectionStatus = connectionStatus,
                    hasConnectionError = hasConnectionError,
                    searchQuery = searchQuery,
                    onSearchQueryChange = onSearchQueryChange,
                    onSelectSession = onSelectSession,
                    onOpenSettings = onOpenSettings,
                    onOpenNewSession = { showNewSessionSheet = true },
                    onOpenArchived = { showArchivedSheet = true },
                    onRequestRename = { renameTarget = it },
                    onRequestTriage = { triageTarget = it },
                    onParkSession = { onPatchTriage(it, true, TriState.Unchanged, null) },
                    onArchiveSession = onArchiveSession,
                    onDeleteSession = onDeleteSession,
                    modifier = Modifier
                        .width(drawerWidth)
                        .fillMaxHeight()
                        .background(colors.codeBand),
                )
                Box(
                    modifier = Modifier
                        .width(1.dp)
                        .fillMaxHeight()
                        .background(colors.border),
                )
                val mainPaneWidthPx = (containerWidthPx - drawerWidthPx).coerceAtLeast(0f)
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .pointerInput(drawerWidthPx, rightDrawerWidthPx, mainPaneWidthPx, rightEdgeExclusionPx, flingVelocityPx) {
                            var dragStartX = 0f
                            var dragTarget = DrawerDragTarget.NONE
                            var dragOffsetPx = 0f
                            var velocityTracker = VelocityTracker()
                            detectHorizontalDragGestures(
                                onDragStart = { start ->
                                    dragStartX = start.x
                                    dragTarget = DrawerDragTarget.NONE
                                    pendingVelocities[1] = 0f
                                    velocityTracker = VelocityTracker()
                                },
                                onHorizontalDrag = { change, dragAmount ->
                                    velocityTracker.addPosition(change.uptimeMillis, change.position)
                                    if (dragTarget == DrawerDragTarget.NONE) {
                                        dragTarget = resolveInitialDrawerDragTarget(
                                            startX = dragStartX,
                                            dragDeltaX = dragAmount,
                                            containerWidthPx = mainPaneWidthPx,
                                            rightEdgeExclusionPx = rightEdgeExclusionPx,
                                            leftOpen = false,
                                            rightOpen = currentRightDrawerOpen,
                                            leftEnabled = false,
                                            rightEnabled = currentRightDrawerEnabled,
                                        )
                                        if (dragTarget == DrawerDragTarget.RIGHT) {
                                            dragOffsetPx = rightRevealAnim.value
                                        }
                                    }
                                    if (dragTarget == DrawerDragTarget.RIGHT && rightDrawerWidthPx > 0f) {
                                        change.consume()
                                        isDraggingRight = true
                                        dragOffsetPx = stepDrawerDrag(
                                            target = dragTarget,
                                            currentOffsetPx = dragOffsetPx,
                                            dragAmountX = dragAmount,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                        )
                                        val snapped = dragOffsetPx
                                        scope.launch { rightRevealAnim.snapTo(snapped) }
                                    }
                                },
                                onDragEnd = {
                                    if (dragTarget == DrawerDragTarget.RIGHT && rightDrawerWidthPx > 0f) {
                                        val vx = velocityTracker.calculateVelocity().x
                                        val wasOpen = currentRightDrawerOpen
                                        val open = settleDrawerDrag(
                                            target = dragTarget,
                                            offsetPx = dragOffsetPx,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                            wasOpen = wasOpen,
                                            velocityX = vx,
                                            flingVelocityPxPerSec = flingVelocityPx,
                                        )
                                        isDraggingRight = false
                                        val target = if (open) rightDrawerWidthPx else 0f
                                        val initVel = if (currentReduceMotion) 0f else -vx
                                        if (open != wasOpen) {
                                            pendingVelocities[1] = initVel
                                            currentOnRightDrawerOpenChange(open)
                                        } else {
                                            pendingVelocities[1] = 0f
                                            scope.launch {
                                                rightRevealAnim.animateTo(
                                                    targetValue = target,
                                                    animationSpec = currentSpringSpec,
                                                    initialVelocity = initVel,
                                                )
                                            }
                                        }
                                    }
                                    dragTarget = DrawerDragTarget.NONE
                                },
                                onDragCancel = {
                                    isDraggingRight = false
                                    pendingVelocities[1] = 0f
                                    if (dragTarget == DrawerDragTarget.RIGHT && rightDrawerWidthPx > 0f) {
                                        val target = if (currentRightDrawerOpen && currentRightDrawerEnabled) rightDrawerWidthPx else 0f
                                        scope.launch {
                                            rightRevealAnim.animateTo(
                                                targetValue = target,
                                                animationSpec = currentSpringSpec,
                                            )
                                        }
                                    }
                                    dragTarget = DrawerDragTarget.NONE
                                },
                            )
                        },
                ) {
                    content(true)

                    if (rightVisible) {
                        RightDrawerOverlay(
                            rightDrawerWidth = rightDrawerWidth,
                            rightDrawerWidthPx = rightDrawerWidthPx,
                            rightRevealPxProvider = { rightRevealAnim.value },
                            onDismiss = { onRightDrawerOpenChange(false) },
                            content = rightDrawerContent,
                        )
                    }
                }
            }
        } else {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .pointerInput(drawerWidthPx, rightDrawerWidthPx, containerWidthPx, rightEdgeExclusionPx, flingVelocityPx) {
                        var dragStartX = 0f
                        var dragTarget = DrawerDragTarget.NONE
                        var dragOffsetPx = 0f
                        var velocityTracker = VelocityTracker()
                        detectHorizontalDragGestures(
                            onDragStart = { start ->
                                dragStartX = start.x
                                dragTarget = DrawerDragTarget.NONE
                                pendingVelocities[0] = 0f
                                pendingVelocities[1] = 0f
                                velocityTracker = VelocityTracker()
                            },
                            onHorizontalDrag = { change, dragAmount ->
                                velocityTracker.addPosition(change.uptimeMillis, change.position)
                                if (dragTarget == DrawerDragTarget.NONE) {
                                    dragTarget = resolveInitialDrawerDragTarget(
                                        startX = dragStartX,
                                        dragDeltaX = dragAmount,
                                        containerWidthPx = containerWidthPx,
                                        rightEdgeExclusionPx = rightEdgeExclusionPx,
                                        leftOpen = currentDrawerOpen,
                                        rightOpen = currentRightDrawerOpen,
                                        leftEnabled = true,
                                        rightEnabled = currentRightDrawerEnabled,
                                    )
                                    dragOffsetPx = when (dragTarget) {
                                        DrawerDragTarget.LEFT -> leftOffsetAnim.value
                                        DrawerDragTarget.RIGHT -> rightRevealAnim.value
                                        DrawerDragTarget.NONE,
                                        DrawerDragTarget.IGNORE,
                                        -> 0f
                                    }
                                }
                                when (dragTarget) {
                                    DrawerDragTarget.LEFT -> if (drawerWidthPx > 0f) {
                                        change.consume()
                                        isDraggingLeft = true
                                        dragOffsetPx = stepDrawerDrag(
                                            target = dragTarget,
                                            currentOffsetPx = dragOffsetPx,
                                            dragAmountX = dragAmount,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                        )
                                        val snapped = dragOffsetPx
                                        scope.launch { leftOffsetAnim.snapTo(snapped) }
                                    }
                                    DrawerDragTarget.RIGHT -> if (rightDrawerWidthPx > 0f) {
                                        change.consume()
                                        isDraggingRight = true
                                        dragOffsetPx = stepDrawerDrag(
                                            target = dragTarget,
                                            currentOffsetPx = dragOffsetPx,
                                            dragAmountX = dragAmount,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                        )
                                        val snapped = dragOffsetPx
                                        scope.launch { rightRevealAnim.snapTo(snapped) }
                                    }
                                    DrawerDragTarget.NONE,
                                    DrawerDragTarget.IGNORE,
                                    -> Unit
                                }
                            },
                            onDragEnd = {
                                val vx = velocityTracker.calculateVelocity().x
                                when (dragTarget) {
                                    DrawerDragTarget.LEFT -> if (drawerWidthPx > 0f) {
                                        val wasOpen = currentDrawerOpen
                                        val open = settleDrawerDrag(
                                            target = dragTarget,
                                            offsetPx = dragOffsetPx,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                            wasOpen = wasOpen,
                                            velocityX = vx,
                                            flingVelocityPxPerSec = flingVelocityPx,
                                        )
                                        isDraggingLeft = false
                                        val target = if (open) 0f else -drawerWidthPx
                                        val initVel = if (currentReduceMotion) 0f else vx
                                        if (open != wasOpen) {
                                            pendingVelocities[0] = initVel
                                            currentOnDrawerOpenChange(open)
                                        } else {
                                            pendingVelocities[0] = 0f
                                            scope.launch {
                                                leftOffsetAnim.animateTo(
                                                    targetValue = target,
                                                    animationSpec = currentSpringSpec,
                                                    initialVelocity = initVel,
                                                )
                                            }
                                        }
                                    }
                                    DrawerDragTarget.RIGHT -> if (rightDrawerWidthPx > 0f) {
                                        val wasOpen = currentRightDrawerOpen
                                        val open = settleDrawerDrag(
                                            target = dragTarget,
                                            offsetPx = dragOffsetPx,
                                            leftWidthPx = drawerWidthPx,
                                            rightWidthPx = rightDrawerWidthPx,
                                            wasOpen = wasOpen,
                                            velocityX = vx,
                                            flingVelocityPxPerSec = flingVelocityPx,
                                        )
                                        isDraggingRight = false
                                        val target = if (open) rightDrawerWidthPx else 0f
                                        val initVel = if (currentReduceMotion) 0f else -vx
                                        if (open != wasOpen) {
                                            pendingVelocities[1] = initVel
                                            currentOnRightDrawerOpenChange(open)
                                        } else {
                                            pendingVelocities[1] = 0f
                                            scope.launch {
                                                rightRevealAnim.animateTo(
                                                    targetValue = target,
                                                    animationSpec = currentSpringSpec,
                                                    initialVelocity = initVel,
                                                )
                                            }
                                        }
                                    }
                                    DrawerDragTarget.NONE,
                                    DrawerDragTarget.IGNORE,
                                    -> Unit
                                }
                                dragTarget = DrawerDragTarget.NONE
                            },
                            onDragCancel = {
                                isDraggingLeft = false
                                isDraggingRight = false
                                when (dragTarget) {
                                    DrawerDragTarget.LEFT -> if (drawerWidthPx > 0f) {
                                        pendingVelocities[0] = 0f
                                        val leftTarget = if (currentDrawerOpen) 0f else -drawerWidthPx
                                        scope.launch {
                                            leftOffsetAnim.animateTo(
                                                targetValue = leftTarget,
                                                animationSpec = currentSpringSpec,
                                            )
                                        }
                                    }
                                    DrawerDragTarget.RIGHT -> if (rightDrawerWidthPx > 0f) {
                                        pendingVelocities[1] = 0f
                                        val rightTarget = if (currentRightDrawerOpen && currentRightDrawerEnabled) rightDrawerWidthPx else 0f
                                        scope.launch {
                                            rightRevealAnim.animateTo(
                                                targetValue = rightTarget,
                                                animationSpec = currentSpringSpec,
                                            )
                                        }
                                    }
                                    DrawerDragTarget.NONE,
                                    DrawerDragTarget.IGNORE,
                                    -> Unit
                                }
                                dragTarget = DrawerDragTarget.NONE
                            },
                        )
                    },
            ) {
                content(false)

                if (leftVisible) {
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer {
                                alpha = if (drawerWidthPx > 0f) {
                                    ((drawerWidthPx + leftOffsetAnim.value) / drawerWidthPx).coerceIn(0f, 1f) * 0.45f
                                } else {
                                    0f
                                }
                            }
                            .background(colors.canvas)
                            .clickable(
                                interactionSource = remember { MutableInteractionSource() },
                                indication = null,
                                onClickLabel = "Close sessions sidebar",
                            ) { onDrawerOpenChange(false) },
                    )
                    DrawerPanelContent(
                        drawerSlice = drawerSlice,
                        viewedSessionId = viewedSessionId,
                        serverUrl = serverUrl,
                        connectionStatus = connectionStatus,
                        hasConnectionError = hasConnectionError,
                        searchQuery = searchQuery,
                        onSearchQueryChange = onSearchQueryChange,
                        onSelectSession = {
                            onSelectSession(it)
                            onDrawerOpenChange(false)
                        },
                        onOpenSettings = {
                            onOpenSettings()
                            onDrawerOpenChange(false)
                        },
                        onOpenNewSession = {
                            showNewSessionSheet = true
                            onDrawerOpenChange(false)
                        },
                        onOpenArchived = {
                            showArchivedSheet = true
                            onDrawerOpenChange(false)
                        },
                        onRequestRename = { renameTarget = it },
                        onRequestTriage = { triageTarget = it },
                        onParkSession = { onPatchTriage(it, true, TriState.Unchanged, null) },
                        onArchiveSession = onArchiveSession,
                        onDeleteSession = onDeleteSession,
                        modifier = Modifier
                            .graphicsLayer { translationX = leftOffsetAnim.value }
                            .width(drawerWidth)
                            .fillMaxHeight()
                            .background(colors.codeBand)
                            .pointerInput(Unit) { detectTapGestures {} },
                    )
                }

                if (rightVisible) {
                    RightDrawerOverlay(
                        rightDrawerWidth = rightDrawerWidth,
                        rightDrawerWidthPx = rightDrawerWidthPx,
                        rightRevealPxProvider = { rightRevealAnim.value },
                        onDismiss = { onRightDrawerOpenChange(false) },
                        content = rightDrawerContent,
                    )
                }
            }
        }
    }

    renameTarget?.let { target ->
        var text by remember(target.id) { mutableStateOf(target.title) }
        OpenCodeAlertDialog(
            onDismissRequest = { renameTarget = null },
            title = { Text("Rename session") },
            text = {
                OpenCodeTextField(
                    value = text,
                    onValueChange = { text = it },
                    placeholder = "Session title",
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                OpenCodePrimaryButton(onClick = {
                    if (text.isNotBlank()) onRenameSession(target.id, text.trim())
                    renameTarget = null
                }) { Text("Save") }
            },
            dismissButton = {
                OpenCodeSecondaryButton(onClick = { renameTarget = null }) { Text("Cancel") }
            },
        )
    }

    triageTarget?.let { target ->
        TriageEditorSheet(
            summary = target,
            onDismiss = { triageTarget = null },
            onSave = { parked, cluster, waitingOn ->
                onPatchTriage(target.id, parked, cluster, waitingOn)
                triageTarget = null
            },
        )
    }

    if (showArchivedSheet) {
        ArchivedSessionsSheet(
            archived = drawerSlice.archived,
            onDismiss = { showArchivedSheet = false },
            onUnarchive = {
                onUnarchiveSession(it)
                showArchivedSheet = false
            },
        )
    }

    if (showNewSessionSheet) {
        FolderBrowserSheet(
            candidates = folderCandidates,
            loading = loadingFolders,
            onDismiss = { showNewSessionSheet = false },
            onRefresh = onRefreshFolders,
            onLaunch = { cwd, title ->
                onLaunchSession(cwd, title)
                showNewSessionSheet = false
            },
        )
    }
}

@Composable
private fun BoxScope.RightDrawerOverlay(
    rightDrawerWidth: Dp,
    rightDrawerWidthPx: Float,
    rightRevealPxProvider: () -> Float,
    onDismiss: () -> Unit,
    content: @Composable () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    Box(
        modifier = Modifier
            .fillMaxSize()
            .graphicsLayer {
                alpha = if (rightDrawerWidthPx > 0f) {
                    (rightRevealPxProvider() / rightDrawerWidthPx).coerceIn(0f, 1f) * 0.45f
                } else {
                    0f
                }
            }
            .background(colors.canvas)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClickLabel = "Close side questions",
            ) { onDismiss() },
    )
    Row(
        modifier = Modifier
            .align(Alignment.CenterEnd)
            .graphicsLayer { translationX = rightDrawerWidthPx - rightRevealPxProvider() }
            .width(rightDrawerWidth)
            .fillMaxHeight()
            .background(colors.codeBand)
            .pointerInput(Unit) { detectTapGestures {} },
    ) {
        Box(
            modifier = Modifier
                .width(1.dp)
                .fillMaxHeight()
                .background(colors.border),
        )
        Box(modifier = Modifier.weight(1f).fillMaxHeight()) {
            content()
        }
    }
}

@Composable
private fun DrawerPanelContent(
    drawerSlice: OpenCodeDrawerSlice,
    viewedSessionId: SessionId?,
    serverUrl: String,
    connectionStatus: ConnectionStatus,
    hasConnectionError: Boolean = false,
    searchQuery: String,
    onSearchQueryChange: (String) -> Unit,
    onSelectSession: (SessionId) -> Unit,
    onOpenSettings: () -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenArchived: () -> Unit,
    onRequestRename: (SessionSummaryLite) -> Unit,
    onRequestTriage: (SessionSummaryLite) -> Unit,
    onParkSession: (SessionId) -> Unit,
    onArchiveSession: (SessionId) -> Unit,
    onDeleteSession: (SessionId) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    Column(
        modifier = modifier.padding(horizontal = 12.dp, vertical = 14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val hostLabel = serverUrl.ifBlank { "Connect host" }
            val pillShape = RoundedCornerShape(OpenCodeRadius.control)
            Row(
                modifier = Modifier
                    .weight(1f)
                    .openCodeTapTarget()
                    .clip(pillShape)
                    .background(colors.groupedCard)
                    .openCodeHairline(pillShape)
                    .semantics(mergeDescendants = true) {
                        role = Role.Button
                        contentDescription = if (hasConnectionError) {
                            "$hostLabel, connection error. Open Settings"
                        } else {
                            "$hostLabel. Open Settings"
                        }
                    }
                    .clickable { onOpenSettings() }
                    .padding(horizontal = 10.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
            ) {
                if (hasConnectionError) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .clip(CircleShape)
                            .background(colors.destructive),
                    )
                }
                Text(
                    text = hostLabel,
                    style = OpenCodeTextStyles.caption2,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Box(
                modifier = Modifier
                    .openCodeTapTarget()
                    .size(34.dp)
                    .clip(CircleShape)
                    .background(colors.groupedCard)
                    .openCodeHairline(CircleShape)
                    .semantics {
                        role = Role.Button
                        contentDescription = "New session"
                    }
                    .clickable { onOpenNewSession() },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.SquareAndPencil,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.text,
                )
            }
        }

        OpenCodeSearchField(
            value = searchQuery,
            onValueChange = onSearchQueryChange,
            placeholder = "Search sessions...",
            modifier = Modifier.fillMaxWidth(),
        )

        LazyColumn(
            modifier = Modifier.weight(1f),
            contentPadding = PaddingValues(vertical = 4.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (drawerSlice.catchUpItems.isNotEmpty() && searchQuery.isBlank()) {
                item(key = "catch-up") {
                    CatchUpStack(
                        items = drawerSlice.catchUpItems,
                        onOpen = onSelectSession,
                        onPark = onParkSession,
                    )
                }
            }

            if (drawerSlice.needsDecision.isNotEmpty()) {
                item(key = "hdr-needs") {
                    BucketHeader("Needs Decision", drawerSlice.needsDecision.size)
                }
                items(drawerSlice.needsDecision, key = { "nd-${it.id.value}" }) { row ->
                    SessionDrawerRowItem(
                        row = row,
                        selected = row.id == viewedSessionId,
                        onClick = { onSelectSession(row.id) },
                        onRename = { onRequestRename(row.summary) },
                        onTriage = { onRequestTriage(row.summary) },
                        onArchive = { onArchiveSession(row.id) },
                        onDelete = { onDeleteSession(row.id) },
                    )
                }
            }

            if (drawerSlice.running.isNotEmpty()) {
                item(key = "hdr-running") {
                    BucketHeader("Running", drawerSlice.running.size)
                }
                items(drawerSlice.running, key = { "run-${it.id.value}" }) { row ->
                    SessionDrawerRowItem(
                        row = row,
                        selected = row.id == viewedSessionId,
                        onClick = { onSelectSession(row.id) },
                        onRename = { onRequestRename(row.summary) },
                        onTriage = { onRequestTriage(row.summary) },
                        onArchive = { onArchiveSession(row.id) },
                        onDelete = { onDeleteSession(row.id) },
                    )
                }
            }

            if (drawerSlice.idle.isNotEmpty()) {
                item(key = "hdr-idle") {
                    BucketHeader("Idle", drawerSlice.idle.size)
                }
                items(drawerSlice.idle, key = { "idle-${it.id.value}" }) { row ->
                    SessionDrawerRowItem(
                        row = row,
                        selected = row.id == viewedSessionId,
                        onClick = { onSelectSession(row.id) },
                        onRename = { onRequestRename(row.summary) },
                        onTriage = { onRequestTriage(row.summary) },
                        onArchive = { onArchiveSession(row.id) },
                        onDelete = { onDeleteSession(row.id) },
                    )
                }
            }

            if (drawerSlice.parked.isNotEmpty()) {
                item(key = "hdr-parked") {
                    BucketHeader("Parked", drawerSlice.parked.size)
                }
                items(drawerSlice.parked, key = { "park-${it.id.value}" }) { row ->
                    SessionDrawerRowItem(
                        row = row,
                        selected = row.id == viewedSessionId,
                        onClick = { onSelectSession(row.id) },
                        onRename = { onRequestRename(row.summary) },
                        onTriage = { onRequestTriage(row.summary) },
                        onArchive = { onArchiveSession(row.id) },
                        onDelete = { onDeleteSession(row.id) },
                    )
                }
            }
        }

        if (drawerSlice.quotaGroups.isNotEmpty()) {
            DrawerQuotaCard(groups = drawerSlice.quotaGroups)
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OpenCodeSecondaryButton(
                onClick = onOpenArchived,
                modifier = Modifier.weight(1f),
            ) { Text("Archived (${drawerSlice.archived.size})") }
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(OpenCodeRadius.control))
                    .background(colors.groupedCard)
                    .openCodeHairline(RoundedCornerShape(OpenCodeRadius.control))
                    .clickable { onOpenSettings() },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.Gearshape,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.text,
                )
            }
        }
    }
}

@Composable
private fun DrawerQuotaCard(
    groups: List<DrawerQuotaGroupItem>,
) {
    val colors = OpenCodeTheme.colors
    val cardShape = RoundedCornerShape(OpenCodeRadius.card)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(cardShape)
            .background(colors.groupedCard)
            .openCodeHairline(cardShape)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        groups.forEach { group ->
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = group.label,
                    style = OpenCodeTextStyles.caption2,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.width(56.dp),
                )
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    group.buckets.chunked(2).forEach { pair ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            pair.forEach { bucket ->
                                val barColor = when (bucket.tint) {
                                    QuotaBarTint.Destructive -> colors.destructive
                                    QuotaBarTint.Warning -> colors.warning
                                    QuotaBarTint.Normal -> colors.accent
                                    QuotaBarTint.Disabled -> colors.border
                                }
                                val valueColor = when (bucket.tint) {
                                    QuotaBarTint.Destructive,
                                    QuotaBarTint.Warning,
                                    -> barColor
                                    QuotaBarTint.Normal,
                                    QuotaBarTint.Disabled,
                                    -> colors.secondaryText
                                }
                                Column(
                                    modifier = Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.Start),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = bucket.windowLabel,
                                            style = OpenCodeTextStyles.caption2,
                                            color = colors.secondaryText,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            modifier = Modifier.weight(1f),
                                        )
                                        Text(
                                            text = bucket.statusLabel,
                                            style = OpenCodeTextStyles.caption2,
                                            color = valueColor,
                                            maxLines = 1,
                                        )
                                    }
                                    Box(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .height(4.dp)
                                            .clip(CircleShape)
                                            .background(colors.border),
                                    ) {
                                        if (bucket.fillFraction > 0f) {
                                            Box(
                                                modifier = Modifier
                                                    .fillMaxWidth(bucket.fillFraction)
                                                    .height(4.dp)
                                                    .clip(CircleShape)
                                                    .background(barColor),
                                            )
                                        }
                                    }
                                }
                            }
                            if (pair.size == 1) {
                                Spacer(modifier = Modifier.weight(1f))
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CatchUpStack(
    items: List<CatchUpItem>,
    onOpen: (SessionId) -> Unit,
    onPark: (SessionId) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val reduceMotion = rememberReduceMotion()
    val density = LocalDensity.current
    val swipeThresholdPx = with(density) { 88.dp.toPx() }
    val itemIdsKey = remember(items) { items.map { it.sessionId.value }.toSet() }
    var dismissedIds by remember(itemIdsKey) { mutableStateOf(emptySet<String>()) }
    val remaining = remember(items, dismissedIds) { items.filterNot { it.sessionId.value in dismissedIds } }
    if (remaining.isEmpty()) return

    val top = remaining.first()
    val peek = remaining.getOrNull(1)
    var offsetX by remember(top.sessionId.value) { mutableFloatStateOf(0f) }
    val currentRemaining by rememberUpdatedState(remaining)
    val currentDismissedIds by rememberUpdatedState(dismissedIds)
    val currentOnOpen by rememberUpdatedState(onOpen)
    val currentOnPark by rememberUpdatedState(onPark)
    val cardShape = RoundedCornerShape(OpenCodeRadius.card)

    Box(modifier = Modifier.fillMaxWidth()) {
        if (peek != null) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 6.dp, vertical = 4.dp)
                    .offset(y = 6.dp)
                    .alpha(0.55f)
                    .clip(cardShape)
                    .background(colors.groupedCard)
                    .openCodeHairline(cardShape)
                    .height(64.dp),
            )
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .offset { IntOffset(if (reduceMotion) 0 else offsetX.roundToInt(), 0) }
                .clip(cardShape)
                .background(colors.accent.copy(alpha = 0.12f))
                .openCodeHairline(cardShape)
                .pointerInput(top.sessionId.value) {
                    detectHorizontalDragGestures(
                        onHorizontalDrag = { change, dragAmount ->
                            change.consume()
                            if (!reduceMotion) offsetX += dragAmount
                        },
                        onDragEnd = {
                            when {
                                offsetX >= swipeThresholdPx -> currentOnOpen(top.sessionId)
                                offsetX <= -swipeThresholdPx && currentRemaining.size > 1 -> {
                                    dismissedIds = currentDismissedIds + top.sessionId.value
                                }
                            }
                            offsetX = 0f
                        },
                        onDragCancel = { offsetX = 0f },
                    )
                }
                .clickable { currentOnOpen(top.sessionId) }
                .padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "Catch up (${remaining.size})",
                    style = OpenCodeTextStyles.caption2,
                    color = colors.accent,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (remaining.size > 1) {
                        Text(
                            text = "Next",
                            style = OpenCodeTextStyles.caption2,
                            color = colors.secondaryText,
                            modifier = Modifier
                                .openCodeTapTarget()
                                .clip(RoundedCornerShape(OpenCodeRadius.control))
                                .background(colors.groupedCard)
                                .semantics { role = Role.Button }
                                .clickable { dismissedIds = dismissedIds + top.sessionId.value }
                                .padding(horizontal = 8.dp, vertical = 2.dp),
                        )
                    }
                    Text(
                        text = "Park",
                        style = OpenCodeTextStyles.caption2,
                        color = colors.secondaryText,
                        modifier = Modifier
                            .openCodeTapTarget()
                            .clip(RoundedCornerShape(OpenCodeRadius.control))
                            .background(colors.groupedCard)
                            .semantics { role = Role.Button }
                            .clickable {
                                currentOnPark(top.sessionId)
                                dismissedIds = dismissedIds + top.sessionId.value
                            }
                            .padding(horizontal = 8.dp, vertical = 2.dp),
                    )
                }
            }
            Text(
                text = top.title,
                style = OpenCodeTextStyles.headline,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = top.reason,
                style = OpenCodeTextStyles.caption2,
                color = colors.secondaryText,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun BucketHeader(label: String, count: Int) {
    val colors = OpenCodeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 6.dp, bottom = 2.dp, start = 4.dp, end = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = label,
            style = OpenCodeTextStyles.caption1.copy(fontWeight = FontWeight.SemiBold),
            color = colors.text,
        )
        Text(
            text = count.toString(),
            style = OpenCodeTextStyles.caption2,
            color = colors.secondaryText,
        )
    }
}

@Composable
private fun SessionDrawerRowItem(
    row: DrawerSessionRow,
    selected: Boolean,
    onClick: () -> Unit,
    onRename: () -> Unit,
    onTriage: () -> Unit,
    onArchive: () -> Unit,
    onDelete: () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    var menuOpen by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(OpenCodeRadius.control)

    Box {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(shape)
                .background(if (selected) colors.groupedCard else colors.codeBand)
                .then(if (selected) Modifier.openCodeHairline(shape) else Modifier)
                .clickable { onClick() }
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val dotColor = when {
                row.hasPendingPrompt -> colors.warning
                row.phase == SessionPhase.WORKING -> colors.accent
                row.phase == SessionPhase.FAILED -> colors.destructive
                row.unreadDone -> colors.diffAddedText
                else -> colors.secondaryText.copy(alpha = 0.45f)
            }
            Box(
                modifier = Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(dotColor),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = row.title,
                    style = OpenCodeTextStyles.subheadline,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = listOfNotNull(row.projectLabel, row.cluster).joinToString(" · "),
                    style = OpenCodeTextStyles.caption2,
                    color = colors.secondaryText,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Box(
                modifier = Modifier
                    .openCodeTapTarget()
                    .clip(CircleShape)
                    .semantics {
                        role = Role.Button
                        contentDescription = "Session options"
                    }
                    .clickable { menuOpen = true },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.Ellipsis,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.secondaryText,
                )
            }
        }

        DropdownMenu(
            expanded = menuOpen,
            onDismissRequest = { menuOpen = false },
            containerColor = colors.groupedCard,
        ) {
            DropdownMenuItem(text = { Text("Rename", color = colors.text) }, onClick = { menuOpen = false; onRename() })
            DropdownMenuItem(text = { Text("Triage", color = colors.text) }, onClick = { menuOpen = false; onTriage() })
            DropdownMenuItem(text = { Text("Archive", color = colors.text) }, onClick = { menuOpen = false; onArchive() })
            DropdownMenuItem(text = { Text("Delete", color = colors.destructive) }, onClick = { menuOpen = false; onDelete() })
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun TriageEditorSheet(
    summary: SessionSummaryLite,
    onDismiss: () -> Unit,
    onSave: (parked: Boolean, cluster: TriState<String>, waitingOn: Set<SessionId>?) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    var parked by remember(summary.id) { mutableStateOf(summary.lifecycle.isParked) }
    var cluster by remember(summary.id) { mutableStateOf(summary.triage.cluster.orEmpty()) }
    var clusterEdited by remember(summary.id) { mutableStateOf(false) }
    var waitingOnText by remember(summary.id) {
        mutableStateOf(summary.triage.waitingOn.joinToString(", ") { it.value })
    }
    var waitingOnEdited by remember(summary.id) { mutableStateOf(false) }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.groupedCard,
        dragHandle = { OpenCodeSheetHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(text = "Triage: ${summary.title}", style = OpenCodeTextStyles.headline, color = colors.text)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(text = "Parked", style = OpenCodeTextStyles.body, color = colors.text)
                OpenCodeSwitch(checked = parked, onCheckedChange = { parked = it })
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OpenCodeTextField(
                    value = cluster,
                    onValueChange = {
                        cluster = it
                        clusterEdited = true
                    },
                    placeholder = "Cluster label (optional)",
                    modifier = Modifier.weight(1f),
                )
                if (cluster.isNotEmpty() || clusterEdited) {
                    OpenCodeSecondaryButton(onClick = {
                        cluster = ""
                        clusterEdited = true
                    }) { Text("Clear") }
                }
            }
            if (!clusterEdited && !summary.triage.cluster.isNullOrBlank()) {
                Text(
                    text = "Cluster unchanged (${summary.triage.cluster})",
                    style = OpenCodeTextStyles.caption2,
                    color = colors.secondaryText,
                )
            }
            OpenCodeTextField(
                value = waitingOnText,
                onValueChange = {
                    waitingOnText = it
                    waitingOnEdited = true
                },
                placeholder = "Waiting on session IDs (comma-separated)",
                modifier = Modifier.fillMaxWidth(),
            )
            OpenCodePrimaryButton(
                onClick = {
                    val trimmedCluster = cluster.trim()
                    val tri = when {
                        !clusterEdited -> TriState.Unchanged
                        trimmedCluster.isEmpty() -> TriState.Clear
                        else -> TriState.Set(trimmedCluster)
                    }
                    val waitingOn = if (waitingOnEdited) {
                        waitingOnText
                            .split(',')
                            .map { it.trim() }
                            .filter { it.isNotEmpty() }
                            .map { SessionId(it) }
                            .toSet()
                    } else {
                        null
                    }
                    onSave(parked, tri, waitingOn)
                },
                modifier = Modifier.fillMaxWidth(),
            ) { Text("Save triage") }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ArchivedSessionsSheet(
    archived: List<SessionSummaryLite>,
    onDismiss: () -> Unit,
    onUnarchive: (SessionId) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val uniqueArchived = remember(archived) { archived.distinctBy { it.id.value } }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.groupedCard,
        dragHandle = { OpenCodeSheetHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(text = "Archived sessions", style = OpenCodeTextStyles.headline, color = colors.text)
            if (uniqueArchived.isEmpty()) {
                Text(text = "No archived sessions.", style = OpenCodeTextStyles.footnote, color = colors.secondaryText)
            } else {
                LazyColumn(modifier = Modifier.heightIn(max = 320.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    items(uniqueArchived, key = { it.id.value }) { s ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(OpenCodeRadius.control))
                                .background(colors.canvas)
                                .padding(10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(text = s.title, style = OpenCodeTextStyles.subheadline, color = colors.text, maxLines = 1)
                                Text(text = s.repoGroup, style = OpenCodeTextStyles.caption2, color = colors.secondaryText)
                            }
                            OpenCodeSecondaryButton(onClick = { onUnarchive(s.id) }) { Text("Restore") }
                        }
                    }
                }
            }
            Spacer(modifier = Modifier.height(8.dp))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FolderBrowserSheet(
    candidates: List<FolderCandidateDto>,
    loading: Boolean,
    onDismiss: () -> Unit,
    onRefresh: (String) -> Unit,
    onLaunch: (cwd: String, title: String?) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    var pathQuery by rememberSaveable { mutableStateOf("") }
    var worktreeSlug by rememberSaveable { mutableStateOf("") }
    var title by rememberSaveable { mutableStateOf("") }
    val uniqueCandidates = remember(candidates) { candidates.distinctBy { it.cwd } }
    val composedLaunchInput = remember(pathQuery, worktreeSlug) {
        val base = pathQuery.trim()
        val wt = worktreeSlug.trim().removePrefix("@")
        if (base.isNotEmpty() && wt.isNotEmpty() && !base.contains(" @")) "$base @$wt" else base
    }
    val parsedPreview = remember(composedLaunchInput) {
        if (composedLaunchInput.isNotBlank()) parseFolderInput(composedLaunchInput) else null
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.groupedCard,
        dragHandle = { OpenCodeSheetHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(text = "New session", style = OpenCodeTextStyles.headline, color = colors.text)
            OpenCodeSearchField(
                value = pathQuery,
                onValueChange = {
                    pathQuery = it
                    onRefresh(it)
                },
                placeholder = "Folder path or repo name...",
                modifier = Modifier.fillMaxWidth(),
            )
            OpenCodeTextField(
                value = worktreeSlug,
                onValueChange = { worktreeSlug = it },
                placeholder = "@worktree slug (optional)",
                modifier = Modifier.fillMaxWidth(),
            )
            parsedPreview?.let { preview ->
                val wt = preview.worktreeSlug
                if (!wt.isNullOrBlank()) {
                    Text(
                        text = "Worktree: @$wt · ${preview.pathQuery}",
                        style = OpenCodeTextStyles.caption2,
                        color = colors.accent,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .clip(RoundedCornerShape(OpenCodeRadius.control))
                            .background(colors.accent.copy(alpha = 0.12f))
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
            }
            OpenCodeTextField(
                value = title,
                onValueChange = { title = it },
                placeholder = "Optional title",
                modifier = Modifier.fillMaxWidth(),
            )
            AnimatedVisibility(visible = loading) {
                Text(text = "Searching folders...", style = OpenCodeTextStyles.caption2, color = colors.secondaryText)
            }
            LazyColumn(modifier = Modifier.heightIn(max = 220.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                items(uniqueCandidates, key = { it.cwd }) { c ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(OpenCodeRadius.control))
                            .background(colors.canvas)
                            .clickable {
                                val wt = worktreeSlug.trim().removePrefix("@")
                                val target = if (wt.isNotEmpty()) "${c.cwd} @$wt" else c.cwd
                                onLaunch(target, title.takeIf { it.isNotBlank() })
                            }
                            .padding(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OpenCodeIcon(symbol = SFSymbol.Folder, size = OpenCodeIconSize.Small.dp, tint = colors.accent, contentDescription = null)
                        Column {
                            Text(text = c.name, style = OpenCodeTextStyles.subheadline, color = colors.text)
                            Text(text = c.displayPath.ifBlank { c.cwd }, style = OpenCodeTextStyles.caption2, color = colors.secondaryText, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                    }
                }
            }
            OpenCodePrimaryButton(
                onClick = { onLaunch(composedLaunchInput, title.takeIf { it.isNotBlank() }) },
                enabled = pathQuery.isNotBlank(),
                modifier = Modifier.fillMaxWidth(),
            ) { Text("Start session") }
        }
    }
}
