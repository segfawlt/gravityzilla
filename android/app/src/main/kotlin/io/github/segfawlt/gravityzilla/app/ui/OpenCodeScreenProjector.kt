// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.runtime.Immutable
import io.github.segfawlt.gravityzilla.app.AppUiState
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.ui.markdown.DiffPreviewLines
import io.github.segfawlt.gravityzilla.ui.markdown.stripAnsiAndControls
import io.github.segfawlt.gravityzilla.wire.BgTaskInfo
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.SubagentStatus
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToolCallView
import io.github.segfawlt.gravityzilla.wire.TriageAlert
import io.github.segfawlt.gravityzilla.wire.TriageBucket
import java.util.Locale

enum class AgentActivityState {
    Idle,
    Thinking,
    RunningTool,
    WaitingPermission,
    Error,
    Done,
}

enum class ContextRingTint {
    Normal,
    Warning,
    Destructive,
}

enum class QuotaBarTint {
    Normal,
    Warning,
    Destructive,
    Disabled,
}

@Immutable
data class DrawerQuotaBucketItem(
    val id: String,
    val windowLabel: String,
    val remainingPct: Int,
    val statusLabel: String,
    val fillFraction: Float,
    val tint: QuotaBarTint,
)

@Immutable
data class DrawerQuotaGroupItem(
    val key: String,
    val label: String,
    val buckets: List<DrawerQuotaBucketItem>,
)

enum class SessionRowTone {
    Neutral,
    Working,
    UnreadDone,
    Warning,
    Destructive,
}

@Immutable
data class DrawerSessionRow(
    val id: SessionId,
    val title: String,
    val projectLabel: String,
    val cluster: String?,
    val bucket: TriageBucket,
    val phase: SessionPhase,
    val unreadDone: Boolean,
    val parked: Boolean,
    val hasPendingPrompt: Boolean,
    val summary: SessionSummaryLite,
    val tone: SessionRowTone = SessionRowTone.Neutral,
    val statusLabel: String? = null,
)

@Immutable
data class OpenCodeDrawerSlice(
    val needsDecision: List<DrawerSessionRow>,
    val running: List<DrawerSessionRow>,
    val idle: List<DrawerSessionRow>,
    val parked: List<DrawerSessionRow>,
    val archived: List<SessionSummaryLite>,
    val needsDecisionBadgeCount: Int,
    val quotaGroups: List<DrawerQuotaGroupItem> = emptyList(),
)

@Immutable
data class OpenCodeHeaderSlice(
    val title: String,
    val subtitle: String,
    val activity: AgentActivityState,
    val contextFraction: Double,
    val contextTint: ContextRingTint,
    val contextLabel: String,
    val bgWorkCount: Int,
    val sideQuestionCount: Int,
    val sideQuestionWorking: Boolean = false,
    val connectionStatus: ConnectionStatus,
    val hasConnectionError: Boolean = false,
    val connectionErrorMessage: String? = null,
    val providerSlug: String,
    val modelName: String,
)

enum class ToolGroupBucket {
    Explore,
    Edit,
    Agent,
    Command,
}

@Immutable
data class ProjectedToolRow(
    val call: ToolCallView,
    val bucket: ToolGroupBucket?,
    val verb: String,
    val compactTarget: String,
    val shortTarget: String,
    val lineRangeSuffix: String,
    val displayTitle: String,
    val diffLines: List<DiffPreviewLines.Line>,
    val diffOverflowCount: Int,
    val outputPreview: String?,
    val outputOverflowCount: Int,
    val isDiff: Boolean,
    val isFailed: Boolean,
    val isRunning: Boolean,
    val hasPayload: Boolean,
    val defaultExpanded: Boolean,
)

@Immutable
sealed interface TranscriptToolItem {
    val stableKey: String

    data class Single(
        override val stableKey: String,
        val tool: ProjectedToolRow,
    ) : TranscriptToolItem

    data class Group(
        override val stableKey: String,
        val bucket: ToolGroupBucket,
        val summary: String,
        val preview: String,
        val totalAdded: Int,
        val totalRemoved: Int,
        val isRunning: Boolean,
        val tools: List<ProjectedToolRow>,
    ) : TranscriptToolItem
}

@Immutable
data class TurnActivitySummary(
    val isWorking: Boolean,
    val initialElapsedMs: Long,
    val turnAnchorKey: String,
    val durationMs: Long?,
    val totalToolCount: Int,
    val failedToolCount: Int,
    val hasThought: Boolean,
    val hasExpandableDetails: Boolean,
) {
    fun formatHeaderLabel(liveElapsedMs: Long = initialElapsedMs): String = when {
        isWorking -> "Working ${OpenCodeScreenProjector.formatTurnDuration(liveElapsedMs)}"
        durationMs != null -> "Worked ${OpenCodeScreenProjector.formatTurnDuration(durationMs)}"
        totalToolCount > 0 -> {
            val noun = if (totalToolCount == 1) "tool" else "tools"
            "Worked · $totalToolCount $noun"
        }
        else -> "Thought"
    }

    val failureSuffix: String?
        get() = if (failedToolCount > 0) " · $failedToolCount failed" else null
}

@Immutable
sealed interface TranscriptEntry {
    val stableKey: String

    data class UserMessage(
        override val stableKey: String,
        val message: ChatMessage,
    ) : TranscriptEntry

    data class AssistantMessage(
        override val stableKey: String,
        val message: ChatMessage,
        val thoughtSummary: String?,
        val isStreamingThought: Boolean,
        val isStreamingText: Boolean,
        val toolItems: List<TranscriptToolItem>,
        val turnActivity: TurnActivitySummary? = null,
    ) : TranscriptEntry

    data class SystemMessage(
        override val stableKey: String,
        val text: String,
    ) : TranscriptEntry
}

@Immutable
data class OpenCodeTranscriptSlice(
    val entries: List<TranscriptEntry>,
    val hasOlder: Boolean,
    val loadingOlder: Boolean,
    val isWorking: Boolean,
    val activeTurnInitialElapsedMs: Long = 0L,
    val activeTurnAnchorKey: String = "",
)

@Immutable
data class SideQuestionCapabilities(
    val canCreateTab: Boolean = true,
    val canSwitchTab: Boolean = true,
    val canCloseTab: Boolean = true,
    val canClearTab: Boolean = true,
    val canAsk: Boolean = true,
    val canCancel: Boolean = true,
    val canInject: Boolean = true,
    val canPromote: Boolean = true,
    val canRetry: Boolean = true,
)

@Immutable
data class OpenCodeSideQuestionSlice(
    val tabs: List<BtwTab>,
    val activeTabId: String?,
    val activeTab: BtwTab?,
    val capabilities: SideQuestionCapabilities,
    val summaryNotice: String?,
)

@Immutable
data class OpenCodeBackgroundWorkSlice(
    val bgTasks: List<BgTaskInfo>,
    val subagents: List<SubagentStatus>,
    val totalCount: Int,
    val runningCount: Int,
)

@Immutable
data class OpenCodeRequestDockSlice(
    val pendingDialogs: List<DialogRequest>,
    val pendingElicitations: List<ElicitationRequest>,
    val activeToasts: List<ToastRecord>,
) {
    val hasAny: Boolean
        get() = pendingDialogs.isNotEmpty() || pendingElicitations.isNotEmpty() || activeToasts.isNotEmpty()
}

@Immutable
data class OpenCodeScreenProjection(
    val drawer: OpenCodeDrawerSlice,
    val header: OpenCodeHeaderSlice,
    val transcript: OpenCodeTranscriptSlice,
    val sideQuestions: OpenCodeSideQuestionSlice,
    val backgroundWork: OpenCodeBackgroundWorkSlice,
    val requestDock: OpenCodeRequestDockSlice,
)

object OpenCodeScreenProjector {
    const val CONTEXT_WARNING_THRESHOLD = 0.80
    const val CONTEXT_DESTRUCTIVE_THRESHOLD = 0.95

    fun project(
        state: AppUiState,
        searchQuery: String = "",
    ): OpenCodeScreenProjection {
        val snap = state.replica
        val viewed = state.viewedSessionId?.let { snap.sessions[it] } ?: snap.activeDetail?.summary
        val detail = snap.activeDetail?.takeIf { state.viewedSessionId == null || it.summary.id == state.viewedSessionId }

        val buckets = snap.sessionsByTriageBucket()
        val filter = searchQuery.trim().lowercase(Locale.ROOT)
        fun matches(s: SessionSummaryLite): Boolean {
            if (filter.isEmpty()) return true
            return s.title.lowercase(Locale.ROOT).contains(filter) ||
                s.repoGroup.lowercase(Locale.ROOT).contains(filter) ||
                s.cwd.lowercase(Locale.ROOT).contains(filter) ||
                (s.triage.cluster?.lowercase(Locale.ROOT)?.contains(filter) == true)
        }

        fun toRow(s: SessionSummaryLite, bucket: TriageBucket): DrawerSessionRow {
            val hasDialog = snap.pendingDialogs.any { it.sessionId == s.id.value }
            val hasElicit = snap.pendingElicitations.any { it.sessionId == s.id.value }
            val outcomeKind = s.marginPreview.outcomeKind?.trim()?.lowercase(Locale.ROOT)
            val isRunning = s.phase == SessionPhase.WORKING || s.bgTasks.any { it.running }
            val (tone, statusLabel) = when {
                hasDialog -> SessionRowTone.Warning to "Approval"
                hasElicit -> SessionRowTone.Warning to "Question"
                s.hasPendingPrompt || s.phase == SessionPhase.WAITING_INPUT -> SessionRowTone.Warning to "Waiting"
                s.phase == SessionPhase.FAILED -> SessionRowTone.Destructive to "Failed"
                s.triage.alert is TriageAlert.BlockerFailed -> SessionRowTone.Destructive to "Blocker failed"
                isRunning -> SessionRowTone.Working to null
                !s.lifecycle.isParked && s.phase == SessionPhase.IDLE && outcomeKind == "blocked" ->
                    SessionRowTone.Destructive to "Blocked"
                !s.lifecycle.isParked && s.phase == SessionPhase.IDLE && outcomeKind == "needs_input" ->
                    SessionRowTone.Warning to "Needs input"
                !s.lifecycle.isParked && s.triage.alert is TriageAlert.UnblockedBy ->
                    SessionRowTone.UnreadDone to "Unblocked"
                s.unreadDone -> SessionRowTone.UnreadDone to "New"
                else -> SessionRowTone.Neutral to null
            }
            return DrawerSessionRow(
                id = s.id,
                title = s.title.ifBlank { "Untitled session" },
                projectLabel = s.repoGroup.ifBlank { s.cwd.substringAfterLast('/').ifBlank { "Workspace" } },
                cluster = s.triage.cluster?.takeIf { it.isNotBlank() },
                bucket = bucket,
                phase = s.phase,
                unreadDone = s.unreadDone,
                parked = s.lifecycle.isParked,
                hasPendingPrompt = s.hasPendingPrompt || hasDialog || hasElicit,
                summary = s,
                tone = tone,
                statusLabel = statusLabel,
            )
        }

        val needsDecisionRows = buckets[TriageBucket.NEEDS_DECISION].orEmpty().filter(::matches).map { toRow(it, TriageBucket.NEEDS_DECISION) }
        val runningRows = buckets[TriageBucket.RUNNING].orEmpty().filter(::matches).map { toRow(it, TriageBucket.RUNNING) }
        val idleRows = buckets[TriageBucket.IDLE].orEmpty().filter(::matches).map { toRow(it, TriageBucket.IDLE) }
        val parkedRows = buckets[TriageBucket.PARKED].orEmpty().filter(::matches).map { toRow(it, TriageBucket.PARKED) }
        val archivedRows = snap.archivedSessionsSorted().filter(::matches)

        val quotaGroups = snap.quota.groups.mapNotNull { group ->
            val buckets = group.buckets.map { bucket ->
                if (bucket.disabled) {
                    DrawerQuotaBucketItem(
                        id = bucket.id,
                        windowLabel = formatQuotaWindowLabel(bucket.window),
                        remainingPct = 0,
                        statusLabel = "Off",
                        fillFraction = 0f,
                        tint = QuotaBarTint.Disabled,
                    )
                } else {
                    val left = bucket.remainingPct.coerceIn(0, 100)
                    val tint = when {
                        left <= 25 -> QuotaBarTint.Destructive
                        left <= 50 -> QuotaBarTint.Warning
                        else -> QuotaBarTint.Normal
                    }
                    DrawerQuotaBucketItem(
                        id = bucket.id,
                        windowLabel = formatQuotaWindowLabel(bucket.window),
                        remainingPct = left,
                        statusLabel = "$left% left",
                        fillFraction = left / 100f,
                        tint = tint,
                    )
                }
            }
            if (buckets.isEmpty()) {
                null
            } else {
                DrawerQuotaGroupItem(
                    key = group.key,
                    label = group.shortName.ifBlank { group.name }.ifBlank { group.key },
                    buckets = buckets,
                )
            }
        }

        val drawer = OpenCodeDrawerSlice(
            needsDecision = needsDecisionRows,
            running = runningRows,
            idle = idleRows,
            parked = parkedRows,
            archived = archivedRows,
            needsDecisionBadgeCount = snap.needsDecisionCountExcluding(state.viewedSessionId),
            quotaGroups = quotaGroups,
        )

        val maxCtx = viewed?.maxContextTokens ?: 0L
        val usedCtx = viewed?.contextTokens ?: 0L
        val fraction = if (maxCtx > 0L) (usedCtx.toDouble() / maxCtx.toDouble()).coerceIn(0.0, 1.0) else 0.0
        val ringTint = when {
            fraction >= CONTEXT_DESTRUCTIVE_THRESHOLD -> ContextRingTint.Destructive
            fraction >= CONTEXT_WARNING_THRESHOLD -> ContextRingTint.Warning
            else -> ContextRingTint.Normal
        }
        val contextLabel = if (maxCtx > 0L) {
            "${formatCompactTokens(usedCtx)} / ${formatCompactTokens(maxCtx)}"
        } else {
            ""
        }

        val hasPendingForViewed = viewed != null && (
            snap.pendingDialogs.any { it.sessionId == viewed.id.value } ||
                snap.pendingElicitations.any { it.sessionId == viewed.id.value }
            )
        val activity = when {
            viewed == null -> AgentActivityState.Idle
            hasPendingForViewed || viewed.phase == SessionPhase.WAITING_INPUT -> AgentActivityState.WaitingPermission
            viewed.phase == SessionPhase.FAILED -> AgentActivityState.Error
            viewed.phase == SessionPhase.WORKING -> {
                if (detail?.messages?.lastOrNull()?.toolCalls?.any { isRunningTool(it.status) } == true) {
                    AgentActivityState.RunningTool
                } else {
                    AgentActivityState.Thinking
                }
            }
            viewed.unreadDone -> AgentActivityState.Done
            else -> AgentActivityState.Idle
        }

        val bgTasks = viewed?.bgTasks.orEmpty()
        val subagents = viewed?.gwStatus?.subagents.orEmpty()
        val bgSlice = OpenCodeBackgroundWorkSlice(
            bgTasks = bgTasks,
            subagents = subagents,
            totalCount = bgTasks.size + subagents.size,
            runningCount = bgTasks.count { it.running } + subagents.count { it.running },
        )

        val btwTabs = detail?.btwTabs.orEmpty()
        val activeBtwId = detail?.activeBtwTab ?: btwTabs.firstOrNull()?.id
        val activeBtw = btwTabs.firstOrNull { it.id == activeBtwId } ?: btwTabs.firstOrNull()
        val sideSlice = OpenCodeSideQuestionSlice(
            tabs = btwTabs,
            activeTabId = activeBtw?.id,
            activeTab = activeBtw,
            capabilities = SideQuestionCapabilities(
                canCreateTab = viewed != null,
                canSwitchTab = btwTabs.size > 1,
                canCloseTab = activeBtw != null,
                canClearTab = activeBtw != null && activeBtw.messages.isNotEmpty(),
                canAsk = viewed != null,
                canCancel = activeBtw?.working == true,
                canInject = activeBtw != null && activeBtw.messages.any { it.role == MessageRole.ASSISTANT },
                canRetry = activeBtw != null && activeBtw.messages.isNotEmpty() && !activeBtw.working,
                canPromote = activeBtw != null && activeBtw.messages.isNotEmpty() && !activeBtw.working,
            ),
            summaryNotice = state.btwSummaryNotice,
        )

        val hasConnError = isConnectionErrorState(state.connectionStatus, state.connectionMessage)
        val header = OpenCodeHeaderSlice(
            title = viewed?.title?.ifBlank { "Untitled session" } ?: "Sessions",
            subtitle = viewed?.let { s ->
                val repo = s.repoGroup.ifBlank { s.cwd.substringAfterLast('/') }
                val branch = s.git.branch?.takeIf { it.isNotBlank() }
                if (branch != null) "$repo · $branch" else repo
            }.orEmpty(),
            activity = activity,
            contextFraction = fraction,
            contextTint = ringTint,
            contextLabel = contextLabel,
            bgWorkCount = bgSlice.runningCount,
            sideQuestionCount = btwTabs.size,
            sideQuestionWorking = btwTabs.any { it.working },
            connectionStatus = state.connectionStatus,
            hasConnectionError = hasConnError,
            connectionErrorMessage = state.connectionMessage?.takeIf { hasConnError },
            providerSlug = viewed?.effectiveProviderSlug().orEmpty(),
            modelName = viewed?.modelName?.ifBlank { viewed.modelId }.orEmpty(),
        )

        val transcript = projectTranscript(
            messages = detail?.messages.orEmpty(),
            liveThinkingMsgId = snap.liveThinkingMsgId,
            isWorking = viewed?.phase == SessionPhase.WORKING,
            hasOlder = detail?.hasOlder == true,
            loadingOlder = state.loadingOlder,
            verbosity = state.transcriptVerbosity,
            sessionCwd = viewed?.cwd,
            hostHomeDir = snap.hostHomeDir,
            viewed = viewed,
            fullMargin = detail?.fullMargin,
            snap = snap,
        )

        val viewedId = viewed?.id?.value
        val scopedDialogs = if (viewedId != null) {
            snap.pendingDialogs.filter { it.sessionId == viewedId }
        } else {
            emptyList()
        }
        val scopedElicitations = if (viewedId != null) {
            snap.pendingElicitations.filter { it.sessionId == viewedId }
        } else {
            emptyList()
        }
        val coveredToastIds = buildSet {
            snap.pendingDialogs.forEach { if (it.toastId.isNotBlank()) add(it.toastId) }
            snap.pendingElicitations.forEach { if (it.toastId.isNotBlank()) add(it.toastId) }
        }
        val visibleToasts = snap.activeToasts.filterNot { toast ->
            val isUndoToast = toast.dedupeKey?.startsWith("undo:") == true ||
                toast.actions.any { it.undoToken != null }
            toast.resolved ||
                toast.id in coveredToastIds ||
                toast.actions.any { it.dialogRequestId != null } ||
                toast.dedupeKey?.startsWith("dialog:") == true ||
                toast.dedupeKey?.startsWith("elicit:") == true ||
                (!isUndoToast && !toast.sessionId.isNullOrBlank() && toast.sessionId != viewedId)
        }
        val dock = OpenCodeRequestDockSlice(
            pendingDialogs = scopedDialogs,
            pendingElicitations = scopedElicitations,
            activeToasts = visibleToasts,
        )

        return OpenCodeScreenProjection(
            drawer = drawer,
            header = header,
            transcript = transcript,
            sideQuestions = sideSlice,
            backgroundWork = bgSlice,
            requestDock = dock,
        )
    }

    private fun projectTranscript(
        messages: List<ChatMessage>,
        liveThinkingMsgId: String?,
        isWorking: Boolean,
        hasOlder: Boolean,
        loadingOlder: Boolean,
        verbosity: TranscriptVerbosity,
        sessionCwd: String?,
        hostHomeDir: String?,
        viewed: SessionSummaryLite?,
        fullMargin: MarginSummary?,
        snap: io.github.segfawlt.gravityzilla.replica.ReplicaSnapshot,
    ): OpenCodeTranscriptSlice {
        val entries = ArrayList<TranscriptEntry>(messages.size)
        val lastIdx = messages.lastIndex
        val activeInitialElapsedMs: Long
        val activeAnchorKey: String
        if (isWorking) {
            val startHostMs = viewed?.startedWorkAtMs
                ?: messages.lastOrNull()?.takeIf { it.role == MessageRole.ASSISTANT }?.createdAtMs?.takeIf { it > 0L }
            val latestHostMs = maxOf(viewed?.updatedAtMs ?: 0L, fullMargin?.lastStepAtMs ?: 0L)
            activeInitialElapsedMs = if (startHostMs != null && startHostMs > 0L && latestHostMs >= startHostMs) {
                latestHostMs - startHostMs
            } else {
                0L
            }
            val lastUserId = messages.lastOrNull { it.role == MessageRole.USER }?.id
            activeAnchorKey = "${viewed?.id?.value.orEmpty()}:${lastUserId ?: viewed?.startedWorkAtMs ?: ""}"
        } else {
            activeInitialElapsedMs = 0L
            activeAnchorKey = ""
        }

        messages.forEachIndexed { idx, msg ->
            when (msg.role) {
                MessageRole.USER -> {
                    entries += TranscriptEntry.UserMessage(stableKey = "u-${msg.id}", message = msg)
                }
                MessageRole.SYSTEM -> {
                    entries += TranscriptEntry.SystemMessage(stableKey = "s-${msg.id}", text = msg.text)
                }
                MessageRole.ASSISTANT, MessageRole.TOOL -> {
                    val projectedTools = msg.toolCalls.map {
                        projectTool(
                            call = it,
                            sessionCwd = sessionCwd,
                            hostHomeDir = hostHomeDir,
                            verbosity = verbosity,
                        )
                    }
                    val toolItems = if (verbosity == TranscriptVerbosity.Compact) {
                        groupToolCalls(msg.id, projectedTools)
                    } else {
                        projectedTools.mapIndexed { tcIdx, tool ->
                            TranscriptToolItem.Single(
                                stableKey = "tool-${msg.id}-$tcIdx-${tool.call.id}",
                                tool = tool,
                            )
                        }
                    }
                    val thought = msg.thought
                    val hasThought = !thought.isNullOrBlank()
                    val isLast = idx == lastIdx
                    val isLastAssistantActive = isWorking && isLast
                    val isStreamingThought = isWorking && msg.id == liveThinkingMsgId
                    val isStreamingText = isLastAssistantActive && msg.role == MessageRole.ASSISTANT
                    val totalTools = projectedTools.size
                    val failedTools = projectedTools.count { it.isFailed }
                    val turnActivity = if (
                        verbosity == TranscriptVerbosity.Compact &&
                        (isLastAssistantActive || hasThought || totalTools > 0)
                    ) {
                        val resolvedDurationMs = if (!isLastAssistantActive) {
                            viewed?.id?.let { snap.turnDurationMsFor(it, msg) }
                        } else {
                            null
                        }
                        TurnActivitySummary(
                            isWorking = isLastAssistantActive,
                            initialElapsedMs = if (isLastAssistantActive) activeInitialElapsedMs else 0L,
                            turnAnchorKey = if (isLastAssistantActive) activeAnchorKey else "done-${msg.id}",
                            durationMs = resolvedDurationMs,
                            totalToolCount = totalTools,
                            failedToolCount = failedTools,
                            hasThought = hasThought,
                            hasExpandableDetails = hasThought || toolItems.isNotEmpty(),
                        )
                    } else {
                        null
                    }

                    entries += TranscriptEntry.AssistantMessage(
                        stableKey = "a-${msg.id}",
                        message = msg,
                        thoughtSummary = thought?.takeIf { it.isNotBlank() }?.let(::extractThoughtSummary),
                        isStreamingThought = isStreamingThought,
                        isStreamingText = isStreamingText,
                        toolItems = toolItems,
                        turnActivity = turnActivity,
                    )
                }
            }
        }
        return OpenCodeTranscriptSlice(
            entries = entries,
            hasOlder = hasOlder,
            loadingOlder = loadingOlder,
            isWorking = isWorking,
            activeTurnInitialElapsedMs = activeInitialElapsedMs,
            activeTurnAnchorKey = activeAnchorKey,
        )
    }

    fun projectTool(
        call: ToolCallView,
        sessionCwd: String? = null,
        hostHomeDir: String? = null,
        verbosity: TranscriptVerbosity = TranscriptVerbosity.Compact,
    ): ProjectedToolRow {
        val rawOut = call.rawOutput
        val errOut = call.errorPreview
        val lr = call.lineRange
        val isRunning = isRunningTool(call.status)
        val isFailed = call.status.equals("error", ignoreCase = true) ||
            call.status.equals("failed", ignoreCase = true) ||
            !errOut.isNullOrBlank()
        val kindLower = call.kind.lowercase(Locale.ROOT)
        val isReadLike = kindLower.contains("read") ||
            kindLower.contains("view") ||
            call.verbDone == "Read" ||
            call.verbDone == "Analyzed"
        val bucket = toolGroupBucket(call)
        val verb = normalizeToolVerb(call, isRunning)
        val compactTarget = compactToolTarget(call.target, sessionCwd, hostHomeDir)
        val shortTarget = shortTargetBasename(compactTarget, maxChars = 24)
        val lineRangeSuffix = formatLineRangeSuffix(lr)
        val displayTitle = if (compactTarget.isNotEmpty()) {
            "$verb $compactTarget$lineRangeSuffix"
        } else {
            "$verb$lineRangeSuffix".ifBlank { call.kind.ifBlank { "Tool call" } }
        }

        var diffLines: List<DiffPreviewLines.Line> = emptyList()
        var diffOverflowCount = 0
        var outputPreview: String? = null
        var outputOverflowCount = 0
        var isDiff = false

        when {
            isFailed -> {
                val chosen = errOut?.takeIf { it.isNotBlank() } ?: rawOut?.takeIf { it.isNotBlank() }
                if (chosen != null) {
                    val maxLines = if (verbosity == TranscriptVerbosity.Compact) 20 else 80
                    val capped = capOutputLines(chosen, maxLines, maxChars = 4_000)
                    outputPreview = capped.first
                    outputOverflowCount = capped.second
                }
            }
            !isReadLike -> {
                val cleanedRaw = rawOut
                    ?.let(::stripAnsiAndControls)
                    ?.replace("\r\n", "\n")
                    ?.replace('\r', '\n')
                    ?.takeIf { it.isNotBlank() }
                if (cleanedRaw != null) {
                    if (bucket == ToolGroupBucket.Edit) {
                        val limit = if (verbosity == TranscriptVerbosity.Compact) 24 else 80
                        val parsed = DiffPreviewLines.parse(cleanedRaw, limit = limit)
                        if (parsed.any { it.kind == DiffPreviewLines.Kind.Added || it.kind == DiffPreviewLines.Kind.Removed }) {
                            val totalLines = DiffPreviewLines.count(cleanedRaw)
                            diffLines = parsed
                            diffOverflowCount = (totalLines - parsed.size).coerceAtLeast(0)
                            isDiff = true
                        }
                    }
                    if (!isDiff) {
                        val maxLines = if (verbosity == TranscriptVerbosity.Compact) 12 else 80
                        val capped = capOutputLines(cleanedRaw, maxLines, maxChars = 4_000)
                        outputPreview = capped.first
                        outputOverflowCount = capped.second
                    }
                }
            }
        }

        val hasPayload = diffLines.isNotEmpty() || !outputPreview.isNullOrBlank()
        val defaultExpanded = isFailed ||
            call.expanded ||
            (verbosity == TranscriptVerbosity.Expanded && isDiff && hasPayload)

        return ProjectedToolRow(
            call = call,
            bucket = bucket,
            verb = verb,
            compactTarget = compactTarget,
            shortTarget = shortTarget,
            lineRangeSuffix = lineRangeSuffix,
            displayTitle = displayTitle,
            diffLines = diffLines,
            diffOverflowCount = diffOverflowCount,
            outputPreview = outputPreview,
            outputOverflowCount = outputOverflowCount,
            isDiff = isDiff,
            isFailed = isFailed,
            isRunning = isRunning,
            hasPayload = hasPayload,
            defaultExpanded = defaultExpanded,
        )
    }

    private fun groupToolCalls(
        msgId: String,
        tools: List<ProjectedToolRow>,
    ): List<TranscriptToolItem> {
        val out = ArrayList<TranscriptToolItem>(tools.size)
        var curBucket: ToolGroupBucket? = null
        val curItems = ArrayList<Pair<Int, ProjectedToolRow>>()

        fun flush() {
            val bucket = curBucket ?: return
            curBucket = null
            if (curItems.size == 1) {
                val (tcIdx, tool) = curItems[0]
                out += TranscriptToolItem.Single(
                    stableKey = "tool-$msgId-$tcIdx-${tool.call.id}",
                    tool = tool,
                )
            } else if (curItems.size >= 2) {
                val firstIdx = curItems[0].first
                val firstId = curItems[0].second.call.id
                val rows = curItems.map { it.second }
                val anyRunning = rows.any { it.isRunning }
                val preview = if (anyRunning) {
                    rows.lastOrNull { it.isRunning }
                        ?.shortTarget
                        ?.takeIf { it.isNotEmpty() }
                        ?.let { "($it)" }
                        .orEmpty()
                } else {
                    formatPreviewList(rows.map { it.shortTarget }, maxShown = 3)
                }
                val (summary, totalAdded, totalRemoved) = when (bucket) {
                    ToolGroupBucket.Explore -> Triple(exploreSummaryText(rows, anyRunning), 0, 0)
                    ToolGroupBucket.Edit -> {
                        val uniq = rows.map { it.compactTarget }.filter { it.isNotEmpty() }.distinct()
                        val fileCount = if (uniq.isEmpty()) rows.size else uniq.size
                        val verb = if (anyRunning) "Editing" else "Edited"
                        val text = if (fileCount == 1) {
                            "$verb 1 file (${rows.size} edits)"
                        } else {
                            "$verb $fileCount files"
                        }
                        Triple(
                            text,
                            rows.sumOf { it.call.added },
                            rows.sumOf { it.call.removed },
                        )
                    }
                    ToolGroupBucket.Agent -> {
                        val verb = if (anyRunning) "Delegating" else "Delegated"
                        Triple("$verb ${rows.size} subagents", 0, 0)
                    }
                    ToolGroupBucket.Command -> {
                        val allMcp = rows.all {
                            it.call.kind.equals("mcp", ignoreCase = true) || it.call.verbDone == "Used"
                        }
                        val text = if (allMcp) {
                            "${if (anyRunning) "Using" else "Used"} ${rows.size} tools"
                        } else {
                            "${if (anyRunning) "Running" else "Ran"} ${rows.size} commands"
                        }
                        Triple(text, 0, 0)
                    }
                }
                out += TranscriptToolItem.Group(
                    stableKey = "toolgrp-$msgId-$firstIdx-$firstId",
                    bucket = bucket,
                    summary = summary,
                    preview = preview,
                    totalAdded = totalAdded,
                    totalRemoved = totalRemoved,
                    isRunning = anyRunning,
                    tools = rows,
                )
            }
            curItems.clear()
        }

        tools.forEachIndexed { idx, tool ->
            val bucket = tool.bucket
            if (tool.isFailed || bucket == null) {
                flush()
                out += TranscriptToolItem.Single(
                    stableKey = "tool-$msgId-$idx-${tool.call.id}",
                    tool = tool,
                )
            } else if (curBucket == bucket) {
                curItems += idx to tool
            } else {
                flush()
                curBucket = bucket
                curItems += idx to tool
            }
        }
        flush()
        return out
    }

    private fun exploreSummaryText(rows: List<ProjectedToolRow>, anyRunning: Boolean): String {
        var reads = 0
        var searches = 0
        var fetches = 0
        for (row in rows) {
            val k = row.call.kind.lowercase(Locale.ROOT)
            val v = row.call.verbDone
            when {
                k.contains("search") || k.contains("grep") || k.contains("find") || k.contains("glob") || v == "Searched" -> searches++
                k.contains("fetch") || k.contains("web") || k.contains("browse") || v == "Fetched" -> fetches++
                else -> reads++
            }
        }
        val clauses = ArrayList<String>(3)
        if (reads > 0) {
            val verb = if (anyRunning) "Reading" else "Read"
            val noun = if (reads == 1) "file" else "files"
            clauses += "$verb $reads $noun"
        }
        if (searches > 0) {
            val verb = when {
                anyRunning && clauses.isEmpty() -> "Searching"
                anyRunning -> "searching"
                clauses.isEmpty() -> "Searched"
                else -> "searched"
            }
            val noun = if (searches == 1) "pattern" else "patterns"
            clauses += "$verb $searches $noun"
        }
        if (fetches > 0) {
            val verb = when {
                anyRunning && clauses.isEmpty() -> "Fetching"
                anyRunning -> "fetching"
                clauses.isEmpty() -> "Fetched"
                else -> "fetched"
            }
            val noun = if (fetches == 1) "source" else "sources"
            clauses += "$verb $fetches $noun"
        }
        return clauses.joinToString(", ")
    }

    private fun toolGroupBucket(call: ToolCallView): ToolGroupBucket? {
        val k = call.kind.lowercase(Locale.ROOT)
        val v = call.verbDone
        return when {
            call.added > 0 || call.removed > 0 ||
                k.contains("edit") || k.contains("write") || k.contains("patch") ||
                k.contains("delete") || k.contains("remove") || k.contains("move") || k.contains("rename") ||
                v == "Edited" || v == "Deleted" || v == "Moved" -> ToolGroupBucket.Edit
            k.contains("read") || k.contains("view") ||
                k.contains("search") || k.contains("grep") || k.contains("find") || k.contains("glob") ||
                k.contains("fetch") || k.contains("web") || k.contains("browse") ||
                v == "Read" || v == "Analyzed" || v == "Searched" || v == "Fetched" -> ToolGroupBucket.Explore
            k.contains("subagent") || v == "Delegated" -> ToolGroupBucket.Agent
            k.contains("think") || k.contains("switch") || k.contains("mode") ||
                v == "Thought" || v == "Switched" -> null
            else -> ToolGroupBucket.Command
        }
    }

    private fun normalizeToolVerb(call: ToolCallView, isRunning: Boolean): String {
        val raw = if (isRunning) call.verbActive else call.verbDone
        return when (raw to isRunning) {
            "Analyzed" to false, "Read" to false -> "Read"
            "Analyzing" to true, "Reading" to true -> "Reading"
            "Edited" to false -> "Edited"
            "Editing" to true -> "Editing"
            "Deleted" to false -> "Deleted"
            "Deleting" to true -> "Deleting"
            "Moved" to false -> "Moved"
            "Moving" to true -> "Moving"
            "Searched" to false -> "Searched"
            "Searching" to true -> "Searching"
            "Fetched" to false -> "Fetched"
            "Fetching" to true -> "Fetching"
            "Delegated" to false -> "Delegated"
            "Delegating" to true -> "Delegating"
            "Thought" to false -> "Thought"
            "Thinking" to true -> "Thinking"
            "Switched" to false -> "Switched"
            "Switching" to true -> "Switching"
            "Used" to false -> "Used"
            "Using" to true -> "Using"
            "Ran" to false -> "Ran"
            "Running" to true -> "Running"
            else -> {
                val k = call.kind.lowercase(Locale.ROOT)
                when {
                    k.contains("read") || k.contains("view") -> if (isRunning) "Reading" else "Read"
                    k.contains("edit") || k.contains("write") || k.contains("patch") -> if (isRunning) "Editing" else "Edited"
                    k.contains("delete") || k.contains("remove") -> if (isRunning) "Deleting" else "Deleted"
                    k.contains("move") || k.contains("rename") -> if (isRunning) "Moving" else "Moved"
                    k.contains("search") || k.contains("grep") || k.contains("find") || k.contains("glob") -> if (isRunning) "Searching" else "Searched"
                    k.contains("fetch") || k.contains("web") || k.contains("browse") -> if (isRunning) "Fetching" else "Fetched"
                    k.contains("subagent") -> if (isRunning) "Delegating" else "Delegated"
                    k == "mcp" -> if (isRunning) "Using" else "Used"
                    else -> if (isRunning) "Running" else "Ran"
                }
            }
        }
    }

    private fun compactToolTarget(
        rawTarget: String,
        sessionCwd: String?,
        hostHomeDir: String?,
    ): String {
        val cleaned = stripAnsiAndControls(rawTarget)
        val collapsed = cleaned.split(WHITESPACE_REGEX).filter { it.isNotEmpty() }.joinToString(" ")
        val stripped = collapsed
            .removePrefix("File ")
            .removePrefix("MCP Tool ")
            .trim()
        if (stripped.isEmpty()) return ""
        if (stripped.startsWith("/")) {
            stripBasePathPrefix(stripped, sessionCwd, exactReplacement = ".", childPrefix = "")?.let { return it }
            stripBasePathPrefix(stripped, hostHomeDir, exactReplacement = "~", childPrefix = "~/")?.let { return it }
        }
        return stripped
    }

    private fun stripBasePathPrefix(
        path: String,
        base: String?,
        exactReplacement: String,
        childPrefix: String,
    ): String? {
        val cleanBase = base?.trim()?.let { if (it.length > 1) it.trimEnd('/') else it }
        if (cleanBase.isNullOrEmpty()) return null
        if (path == cleanBase) return exactReplacement
        val prefix = if (cleanBase == "/") "/" else "$cleanBase/"
        if (!path.startsWith(prefix)) return null
        val rel = path.removePrefix(prefix)
        return if (rel.isEmpty()) exactReplacement else "$childPrefix$rel"
    }

    private fun shortTargetBasename(compactTarget: String, maxChars: Int): String {
        if (compactTarget.isEmpty()) return ""
        val label = if (compactTarget.contains('/') && !compactTarget.contains(' ')) {
            compactTarget.trimEnd('/').substringAfterLast('/').ifEmpty { compactTarget }
        } else {
            compactTarget
        }
        return if (label.length > maxChars) {
            truncateSurrogateSafe(label, (maxChars - 1).coerceAtLeast(1)) + "…"
        } else {
            label
        }
    }

    private fun formatLineRangeSuffix(lineRange: String?): String {
        val cleaned = lineRange?.trim()?.trimStart('#')?.takeIf { it.isNotEmpty() } ?: return ""
        return "#$cleaned"
    }

    private fun formatPreviewList(labels: List<String>, maxShown: Int): String {
        val distinct = labels.filter { it.isNotEmpty() }.distinct()
        if (distinct.isEmpty()) return ""
        val shown = distinct.take(maxShown)
        val rest = (distinct.size - shown.size).coerceAtLeast(0)
        return if (rest > 0) {
            "(${shown.joinToString(", ")}, +$rest)"
        } else {
            "(${shown.joinToString(", ")})"
        }
    }

    private fun capOutputLines(raw: String, maxLines: Int, maxChars: Int): Pair<String?, Int> {
        val cleaned = stripAnsiAndControls(raw).replace("\r\n", "\n").replace('\r', '\n').trimEnd('\n')
        if (cleaned.isBlank()) return null to 0
        val allLines = cleaned.split('\n')
        val overflow = (allLines.size - maxLines).coerceAtLeast(0)
        val joined = allLines.take(maxLines).joinToString("\n")
        val finalText = if (joined.length > maxChars) {
            truncateSurrogateSafe(joined, (maxChars - 1).coerceAtLeast(1)) + "…"
        } else {
            joined
        }
        return finalText to overflow
    }

    internal fun extractThoughtSummary(thought: String, maxChars: Int = 72): String? {
        val cleaned = stripAnsiAndControls(thought).replace("\r\n", "\n").replace('\r', '\n')
        for (line in cleaned.split('\n')) {
            val trimmed = line.trim()
            if (trimmed.isEmpty() || trimmed.startsWith("```") || trimmed.startsWith("~~~")) continue
            val stripped = trimmed
                .trimStart('#', '>', ' ', '\t')
                .removePrefix("- ")
                .removePrefix("* ")
                .replace("*", "")
                .replace("_", "")
                .split(WHITESPACE_REGEX)
                .filter { it.isNotEmpty() }
                .joinToString(" ")
            if (stripped.isNotEmpty()) {
                return if (stripped.length > maxChars) {
                    truncateSurrogateSafe(stripped, (maxChars - 1).coerceAtLeast(1)) + "…"
                } else {
                    stripped
                }
            }
        }
        return null
    }

    private fun truncateSurrogateSafe(text: String, maxChars: Int): String {
        if (text.length <= maxChars) return text
        var end = maxChars.coerceAtLeast(0)
        if (end > 0 && end < text.length && Character.isHighSurrogate(text[end - 1])) {
            end--
        }
        return text.substring(0, end)
    }

    private val WHITESPACE_REGEX = Regex("\\s+")

    private fun isRunningTool(status: String): Boolean =
        status.equals("running", ignoreCase = true) ||
            status.equals("pending", ignoreCase = true) ||
            status.equals("in_progress", ignoreCase = true)

    fun formatQuotaWindowLabel(window: String): String {
        val trimmed = window.trim()
        val lower = trimmed.lowercase(Locale.ROOT)
        return when {
            lower.contains("5h") -> "5h"
            lower.contains("week") || lower == "wk" -> "wk"
            else -> trimmed
        }
    }

    fun formatTurnDuration(durationMs: Long): String {
        val totalSec = durationMs.coerceAtLeast(0L) / 1_000L
        return when {
            totalSec < 60L -> "${totalSec}s"
            totalSec < 3_600L -> {
                val m = totalSec / 60L
                val s = totalSec % 60L
                if (s == 0L) "${m}m" else "${m}m ${s}s"
            }
            else -> {
                val h = totalSec / 3_600L
                val m = (totalSec % 3_600L) / 60L
                if (m == 0L) "${h}h" else "${h}h ${m}m"
            }
        }
    }

    fun formatCompactTokens(tokens: Long): String {
        if (tokens < 1_000L) return tokens.toString()
        val k = tokens / 1_000.0
        return if (k >= 100.0) {
            String.format(Locale.US, "%.0fk", k)
        } else {
            String.format(Locale.US, "%.1fk", k).replace(".0k", "k")
        }
    }
}

internal fun isConnectionErrorState(status: ConnectionStatus, message: String?): Boolean =
    status == ConnectionStatus.AUTH_ERROR ||
        ((status == ConnectionStatus.RECONNECTING || status == ConnectionStatus.DISCONNECTED) &&
            !message.isNullOrBlank() &&
            message != "Disconnected" &&
            message != "Reconnecting live stream...")
