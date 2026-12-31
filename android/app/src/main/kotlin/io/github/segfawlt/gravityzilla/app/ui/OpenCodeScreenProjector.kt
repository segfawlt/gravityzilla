// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.runtime.Immutable
import io.github.segfawlt.gravityzilla.app.AppUiState
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.ui.markdown.DiffPreviewLines
import io.github.segfawlt.gravityzilla.wire.BgTaskInfo
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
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

@Immutable
data class ProjectedToolRow(
    val call: ToolCallView,
    val displayTitle: String,
    val diffLines: List<DiffPreviewLines.Line>,
    val isDiff: Boolean,
    val isFailed: Boolean,
    val isRunning: Boolean,
)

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
        val isStreamingThought: Boolean,
        val isStreamingText: Boolean,
        val tools: List<ProjectedToolRow>,
    ) : TranscriptEntry

    data class ToolGroup(
        override val stableKey: String,
        val tools: List<ProjectedToolRow>,
        val summary: String,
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
    ): OpenCodeTranscriptSlice {
        val entries = ArrayList<TranscriptEntry>(messages.size)
        val lastIdx = messages.lastIndex

        messages.forEachIndexed { idx, msg ->
            when (msg.role) {
                MessageRole.USER -> {
                    entries += TranscriptEntry.UserMessage(stableKey = "u-${msg.id}", message = msg)
                }
                MessageRole.SYSTEM -> {
                    entries += TranscriptEntry.SystemMessage(stableKey = "s-${msg.id}", text = msg.text)
                }
                MessageRole.ASSISTANT, MessageRole.TOOL -> {
                    val projectedTools = msg.toolCalls.map(::projectTool)
                    val isLast = idx == lastIdx
                    val isStreamingThought = isWorking && msg.id == liveThinkingMsgId
                    val isStreamingText = isWorking && isLast && msg.role == MessageRole.ASSISTANT

                    if (verbosity == TranscriptVerbosity.Compact &&
                        msg.text.isBlank() &&
                        msg.thought.isNullOrBlank() &&
                        projectedTools.size >= 2 &&
                        projectedTools.all { !it.isDiff && !it.isFailed && !it.isRunning }
                    ) {
                        entries += TranscriptEntry.ToolGroup(
                            stableKey = "tg-${msg.id}",
                            tools = projectedTools,
                            summary = "${projectedTools.size} completed tool calls",
                        )
                    } else {
                        entries += TranscriptEntry.AssistantMessage(
                            stableKey = "a-${msg.id}",
                            message = msg,
                            isStreamingThought = isStreamingThought,
                            isStreamingText = isStreamingText,
                            tools = projectedTools,
                        )
                    }
                }
            }
        }
        return OpenCodeTranscriptSlice(
            entries = entries,
            hasOlder = hasOlder,
            loadingOlder = loadingOlder,
            isWorking = isWorking,
        )
    }

    fun projectTool(call: ToolCallView): ProjectedToolRow {
        val raw = call.rawOutput.orEmpty()
        val looksLikeDiff = raw.contains("@@ ") ||
            (raw.contains("\n+") && raw.contains("\n-")) ||
            raw.startsWith("--- ") ||
            raw.startsWith("+++ ")
        val diffLines = if (looksLikeDiff) DiffPreviewLines.parse(raw, limit = 80) else emptyList()
        val isRunning = isRunningTool(call.status)
        val isFailed = call.status.equals("error", ignoreCase = true) ||
            call.status.equals("failed", ignoreCase = true) ||
            !call.errorPreview.isNullOrBlank()
        val verb = if (isRunning) call.verbActive.ifBlank { call.verbDone } else call.verbDone.ifBlank { call.verbActive }
        val title = listOf(verb, call.target)
            .filter { it.isNotBlank() }
            .joinToString(" ")
            .ifBlank { call.kind.ifBlank { "Tool call" } }
        return ProjectedToolRow(
            call = call,
            displayTitle = title,
            diffLines = diffLines,
            isDiff = diffLines.any { it.kind == DiffPreviewLines.Kind.Added || it.kind == DiffPreviewLines.Kind.Removed },
            isFailed = isFailed,
            isRunning = isRunning,
        )
    }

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
