package io.github.segfawlt.gravityzilla.replica

import io.github.segfawlt.gravityzilla.wire.BootstrapResponse
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.EffortLevel
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.LifecycleStateDto
import io.github.segfawlt.gravityzilla.wire.MarginPreview
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.ModelEntry
import io.github.segfawlt.gravityzilla.wire.PublicRuntimeConfig
import io.github.segfawlt.gravityzilla.wire.QuotaSnapshot
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.ToastEvent
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.TriageAlert
import io.github.segfawlt.gravityzilla.wire.TriageBucket
import io.github.segfawlt.gravityzilla.wire.deriveTriageBucketWithOutcome
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

sealed interface ReplicaEffect {
    data object None : ReplicaEffect
    data object ResyncBootstrap : ReplicaEffect
    data class SessionRemoved(val sessionId: SessionId) : ReplicaEffect
    data object ToastUpdated : ReplicaEffect
    data object DialogChanged : ReplicaEffect
    data object ElicitationChanged : ReplicaEffect
}

data class MarkReadCommand(
    val sessionId: SessionId,
    val upToSeq: Long,
)

object OutboxValidator {
    const val MAX_ATTACHMENTS: Int = 4
    const val MAX_BASE64_UTF8_BYTES: Int = 14_000_000

    fun validatePrompt(req: SendPromptRequest): Result<SendPromptRequest> {
        if (req.clientMsgId.isBlank()) {
            return Result.failure(IllegalArgumentException("client_msg_id must not be blank"))
        }
        if (req.text.trim().isEmpty() && req.attachments.isEmpty()) {
            return Result.failure(IllegalArgumentException("Prompt text or attachment is required"))
        }
        if (req.attachments.size > MAX_ATTACHMENTS) {
            return Result.failure(
                IllegalArgumentException("Too many attachments (max $MAX_ATTACHMENTS)"),
            )
        }
        val totalBytes = req.attachments.sumOf { it.base64Data.encodeToByteArray().size.toLong() }
        if (totalBytes > MAX_BASE64_UTF8_BYTES) {
            return Result.failure(
                IllegalArgumentException(
                    "Attachments exceed ${MAX_BASE64_UTF8_BYTES} UTF-8 base64 byte limit",
                ),
            )
        }
        return Result.success(req)
    }
}

fun parseSnapshotCursorHeader(header: String?): Pair<Long, Long>? {
    val raw = header?.trim()?.takeIf { it.isNotEmpty() } ?: return null
    val idx = raw.indexOf(':')
    if (idx <= 0 || idx >= raw.length - 1) return null
    val epoch = raw.substring(0, idx).toLongOrNull() ?: return null
    val seq = raw.substring(idx + 1).toLongOrNull() ?: return null
    return if (epoch >= 0L && seq >= 0L) epoch to seq else null
}

private const val RECENT_DURATION_WINDOW_MS = 2_000L

private fun matchesRecentTurn(message: ChatMessage, startedAtMs: Long): Boolean =
    message.role == MessageRole.ASSISTANT &&
        message.createdAtMs > 0L &&
        kotlin.math.abs(message.createdAtMs - startedAtMs) <= RECENT_DURATION_WINDOW_MS

data class ReplicaSnapshot(
    val hubEpoch: Long = 0L,
    val lastSeq: Long = 0L,
    val sessions: Map<SessionId, SessionSummaryLite> = emptyMap(),
    val activeDetail: SessionDetailEnvelope? = null,
    val liveThinkingMsgId: String? = null,
    val models: List<ModelEntry> = emptyList(),
    val pinnedModelIds: List<String> = emptyList(),
    val quota: QuotaSnapshot = QuotaSnapshot(),
    val activeToasts: List<ToastRecord> = emptyList(),
    val toastInbox: List<ToastRecord> = emptyList(),
    val pendingDialogs: List<DialogRequest> = emptyList(),
    val pendingElicitations: List<ElicitationRequest> = emptyList(),
    val availableCommands: List<String> = emptyList(),
    val savedModelEfforts: Map<String, EffortLevel> = emptyMap(),
    val runtimeConfig: PublicRuntimeConfig = PublicRuntimeConfig(),
    val hostHomeDir: String? = null,
    val turnDurationsMs: Map<String, Long> = emptyMap(),
    val recentSessionTurnDurationsMs: Map<SessionId, Pair<Long, Long>> = emptyMap(),
) {
    fun turnDurationMsFor(sessionId: SessionId, message: ChatMessage): Long? {
        turnDurationsMs["${sessionId.value}:${message.id}"]?.let { return it }
        val recent = recentSessionTurnDurationsMs[sessionId]
        if (recent != null &&
            sessions[sessionId]?.phase != SessionPhase.WORKING &&
            sessions[sessionId]?.phase != SessionPhase.WAITING_INPUT &&
            matchesRecentTurn(message, recent.first)
        ) {
            return recent.second
        }
        return null
    }

    fun sseCursor(): String? = if (hubEpoch > 0L) "$hubEpoch:$lastSeq" else null

    fun activeSessionsSorted(): List<SessionSummaryLite> =
        sessions.values
            .filter { it.lifecycle.isActive }
            .sortedWith(
                compareBy<SessionSummaryLite> { it.lifecycle.slotNumberOrNull ?: Int.MAX_VALUE }
                    .thenBy { it.id.value },
            )

    fun archivedSessionsSorted(): List<SessionSummaryLite> =
        sessions.values
            .filter { it.lifecycle.isArchived }
            .sortedByDescending { it.updatedAtMs }

    fun deriveDrawerBucket(s: SessionSummaryLite): TriageBucket? {
        if (s.lifecycle !is LifecycleStateDto.Active) return null
        val hasLivePrompt = s.hasPendingPrompt ||
            pendingDialogs.any { it.sessionId == s.id.value } ||
            pendingElicitations.any { it.sessionId == s.id.value }
        val outcomeKind = s.marginPreview.outcomeKind?.trim()?.lowercase(java.util.Locale.ROOT)
        return when {
            hasLivePrompt ||
                s.phase == SessionPhase.WAITING_INPUT ||
                s.phase == SessionPhase.FAILED ||
                s.triage.alert is TriageAlert.BlockerFailed -> TriageBucket.NEEDS_DECISION
            s.phase == SessionPhase.WORKING || s.bgTasks.any { it.running } -> TriageBucket.RUNNING
            s.lifecycle.isParked -> TriageBucket.PARKED
            s.triage.alert is TriageAlert.UnblockedBy ||
                (s.phase == SessionPhase.IDLE && (outcomeKind == "needs_input" || outcomeKind == "blocked")) ->
                TriageBucket.NEEDS_DECISION
            else -> TriageBucket.IDLE
        }
    }

    fun sessionsByTriageBucket(): Map<TriageBucket, List<SessionSummaryLite>> =
        activeSessionsSorted()
            .mapNotNull { s -> deriveDrawerBucket(s)?.let { it to s } }
            .groupBy({ it.first }, { it.second })

    fun needsDecisionCountExcluding(viewedSessionId: SessionId?): Int =
        sessionsByTriageBucket()[TriageBucket.NEEDS_DECISION]
            .orEmpty()
            .count { it.id != viewedSessionId }
}

private fun SessionSummaryLite.withMarginPreview(preview: MarginPreview): SessionSummaryLite {
    val nextBucket = deriveTriageBucketWithOutcome(
        lifecycle = lifecycle,
        phase = phase,
        hasPendingPrompt = hasPendingPrompt,
        unreadDone = unreadDone,
        hasBgTasks = bgTasks.any { it.running },
        alert = triage.alert,
        outcomeKind = preview.outcomeKind,
    )
    return copy(marginPreview = preview, bucket = nextBucket)
}

class ReplicaStore(
    initial: ReplicaSnapshot = ReplicaSnapshot(),
    private val coalescer: FrameCoalescer? = null,
) {
    private val lock = Any()
    private val _snapshot = MutableStateFlow(initial)
    val snapshot: StateFlow<ReplicaSnapshot> = _snapshot.asStateFlow()

    private var hydratingSession: Pair<SessionId, MutableList<HubEnvelope>>? = null
    private var btwStateVersion: Long = 0L

    fun current(): ReplicaSnapshot = _snapshot.value

    fun btwStateVersion(): Long = synchronized(lock) { btwStateVersion }

    fun applyBootstrap(boot: BootstrapResponse) {
        synchronized(lock) {
            val cur = _snapshot.value
            val sessionMap = boot.sessions.associateBy { it.id }
            hydratingSession = null

            val prevDetail = cur.activeDetail
            val sameEpoch = (cur.hubEpoch != 0L && cur.hubEpoch == boot.hubEpoch) ||
                (prevDetail != null && prevDetail.hubEpoch == boot.hubEpoch)
            val liveSessionRawIds = if (sameEpoch) sessionMap.keys.mapTo(HashSet()) { it.value } else emptySet()
            val preservedTurnDurations = if (sameEpoch) {
                cur.turnDurationsMs.filterKeys { it.substringBefore(':') in liveSessionRawIds }
            } else {
                emptyMap()
            }
            val preservedRecentDurations = if (sameEpoch) {
                cur.recentSessionTurnDurationsMs.filterKeys { it in sessionMap }
            } else {
                emptyMap()
            }
            var nextDetail: SessionDetailEnvelope? = null
            var nextThinking = cur.liveThinkingMsgId
            if (prevDetail != null && prevDetail.hubEpoch == boot.hubEpoch) {
                val freshSummary = sessionMap[prevDetail.summary.id]
                if (freshSummary != null) {
                    if (freshSummary.phase != SessionPhase.WORKING) {
                        nextThinking = null
                    }
                    nextDetail = prevDetail.copy(summary = freshSummary)
                } else {
                    nextThinking = null
                }
            } else {
                nextThinking = null
            }

            var nextSnapshot = ReplicaSnapshot(
                hubEpoch = boot.hubEpoch,
                lastSeq = boot.snapshotSeq,
                sessions = sessionMap,
                activeDetail = nextDetail,
                liveThinkingMsgId = nextThinking,
                models = boot.models,
                pinnedModelIds = boot.pinnedModelIds,
                quota = boot.quota,
                activeToasts = boot.activeToasts.filterNot { it.resolved },
                toastInbox = boot.toastInbox,
                pendingDialogs = boot.pendingDialogs,
                pendingElicitations = boot.pendingElicitations,
                availableCommands = boot.availableCommands,
                savedModelEfforts = boot.savedModelEfforts,
                runtimeConfig = boot.runtimeConfig,
                hostHomeDir = boot.hostHomeDir,
                turnDurationsMs = preservedTurnDurations,
                recentSessionTurnDurationsMs = preservedRecentDurations,
            )
            if (sameEpoch) {
                for (freshSummary in boot.sessions) {
                    val prevMsgs = if (prevDetail?.summary?.id == freshSummary.id) prevDetail.messages else null
                    nextSnapshot = updateTurnDurations(
                        snap = nextSnapshot,
                        prevSummary = cur.sessions[freshSummary.id],
                        nextSummary = freshSummary,
                        detailMessages = prevMsgs,
                    )
                }
            }
            _snapshot.value = nextSnapshot
            btwStateVersion++
            coalescer?.recordStructureDirty(_snapshot.value)
        }
    }

    fun beginHydration(sessionId: SessionId, resetBuffer: Boolean = true) {
        synchronized(lock) {
            if (!resetBuffer && hydratingSession?.first == sessionId) {
                return
            }
            hydratingSession = sessionId to mutableListOf()
        }
    }

    fun cancelHydrationIf(sessionId: SessionId) {
        synchronized(lock) {
            if (hydratingSession?.first == sessionId) {
                hydratingSession = null
            }
        }
    }

    fun isHydrating(sessionId: SessionId): Boolean =
        synchronized(lock) { hydratingSession?.first == sessionId }

    fun finishHydration(
        envelope: SessionDetailEnvelope,
        headerCursor: String? = null,
        nowMs: Long = 0L,
    ): Boolean {
        synchronized(lock) {
            val cur = _snapshot.value
            if (cur.hubEpoch != 0L && envelope.hubEpoch != cur.hubEpoch) {
                return false
            }
            val pending = hydratingSession ?: return false
            if (pending.first != envelope.summary.id) {
                return false
            }
            hydratingSession = null

            val effectiveSeq = parseSnapshotCursorHeader(headerCursor)
                ?.takeIf { it.first == envelope.hubEpoch }
                ?.second
                ?.let { maxOf(it, envelope.snapshotSeq) }
                ?: envelope.snapshotSeq

            val nextEpoch = if (cur.hubEpoch == 0L) envelope.hubEpoch else cur.hubEpoch
            val priorSummary = cur.sessions[envelope.summary.id]
            val seedSummary = envelope.summary
            val nextThinking = if (seedSummary.phase != SessionPhase.WORKING) {
                null
            } else {
                cur.liveThinkingMsgId
            }

            _snapshot.value = cur.copy(
                hubEpoch = nextEpoch,
                lastSeq = maxOf(cur.lastSeq, effectiveSeq),
                sessions = cur.sessions + (envelope.summary.id to seedSummary),
                activeDetail = envelope.copy(summary = seedSummary, snapshotSeq = effectiveSeq),
                liveThinkingMsgId = nextThinking,
            )

            val newer = pending.second
                .filter { it.hubEpoch == envelope.hubEpoch && it.seq > effectiveSeq }
                .sortedBy { it.seq }

            for (bufferedEnv in newer) {
                applyDetailOrGlobalLocked(bufferedEnv.hubEpoch, bufferedEnv.seq, bufferedEnv.payload, nowMs)
            }

            _snapshot.value.activeDetail?.let { latestDetail ->
                val sid = latestDetail.summary.id
                val replayedSummary = _snapshot.value.sessions[sid] ?: latestDetail.summary
                val unifiedSummary = if (priorSummary != null && priorSummary.rev > replayedSummary.rev) {
                    priorSummary
                } else {
                    replayedSummary
                }
                var reconciled = updateTurnDurations(
                    snap = _snapshot.value,
                    prevSummary = replayedSummary,
                    nextSummary = unifiedSummary,
                    detailMessages = latestDetail.messages,
                )
                var nextTurnDurations = reconciled.turnDurationsMs
                var nextRecentDurations = reconciled.recentSessionTurnDurationsMs
                val recent = nextRecentDurations[sid]
                if (recent != null &&
                    unifiedSummary.phase != SessionPhase.WORKING &&
                    unifiedSummary.phase != SessionPhase.WAITING_INPUT
                ) {
                    val matchedMsg = latestDetail.messages.lastOrNull { matchesRecentTurn(it, recent.first) }
                    if (matchedMsg != null) {
                        val key = "${sid.value}:${matchedMsg.id}"
                        if (key !in nextTurnDurations) {
                            nextTurnDurations = putCapped(nextTurnDurations, key, recent.second)
                        }
                        nextRecentDurations = nextRecentDurations - sid
                    }
                }
                val finalThinking = if (unifiedSummary.phase != SessionPhase.WORKING) {
                    null
                } else {
                    reconciled.liveThinkingMsgId
                }
                reconciled = reconciled.copy(
                    sessions = reconciled.sessions + (sid to unifiedSummary),
                    activeDetail = latestDetail.copy(summary = unifiedSummary),
                    liveThinkingMsgId = finalThinking,
                    turnDurationsMs = nextTurnDurations,
                    recentSessionTurnDurationsMs = nextRecentDurations,
                )
                _snapshot.value = reconciled
            }
            btwStateVersion++
            coalescer?.recordDirty(_snapshot.value, sessionId = envelope.summary.id, structureDirty = true)
            return true
        }
    }

    fun applyEnvelope(env: HubEnvelope, nowMs: Long = 0L): ReplicaEffect {
        synchronized(lock) {
            val cur = _snapshot.value
            val isSnapshotRequired = env.payload is HubPayload.SnapshotRequired
            if (cur.hubEpoch != 0L && env.hubEpoch != cur.hubEpoch) {
                return ReplicaEffect.ResyncBootstrap
            }
            if (cur.hubEpoch != 0L &&
                env.hubEpoch == cur.hubEpoch &&
                env.seq <= cur.lastSeq &&
                !isSnapshotRequired
            ) {
                return ReplicaEffect.None
            }

            val nextSeq = if (!isSnapshotRequired && env.seq > cur.lastSeq) env.seq else cur.lastSeq
            _snapshot.value = cur.copy(hubEpoch = env.hubEpoch, lastSeq = nextSeq)

            val targetSid = payloadSessionId(env.payload)
            val hydrating = hydratingSession
            if (targetSid != null && hydrating != null && hydrating.first.value == targetSid) {
                when (val p = env.payload) {
                    is HubPayload.SessionUpsert -> {
                        val snapNow = _snapshot.value
                        val prev = snapNow.sessions[p.session.id]
                            ?: snapNow.activeDetail?.takeIf { it.summary.id == p.session.id }?.summary
                        val updatedSnap = updateTurnDurations(
                            snap = snapNow.copy(sessions = snapNow.sessions + (p.session.id to p.session)),
                            prevSummary = prev,
                            nextSummary = p.session,
                            detailMessages = null,
                        )
                        _snapshot.value = updatedSnap
                        hydrating.second.add(env)
                        coalescer?.recordDirty(_snapshot.value, sessionId = p.session.id)
                        return ReplicaEffect.None
                    }
                    is HubPayload.MarginUpdated -> {
                        val existing = _snapshot.value.sessions[p.sessionId]
                        if (existing != null) {
                            _snapshot.value = _snapshot.value.copy(
                                sessions = _snapshot.value.sessions +
                                    (p.sessionId to existing.withMarginPreview(p.margin.toPreview())),
                            )
                        }
                        hydrating.second.add(env)
                        coalescer?.recordDirty(_snapshot.value, sessionId = p.sessionId)
                        return ReplicaEffect.None
                    }
                    is HubPayload.MessageAppended,
                    is HubPayload.TurnDelta,
                    is HubPayload.BtwUpdated,
                    is HubPayload.BtwDelta -> {
                        hydrating.second.add(env)
                        return ReplicaEffect.None
                    }
                    is HubPayload.SessionRemoved -> {
                        hydratingSession = null
                    }
                    else -> Unit
                }
            }

            return applyDetailOrGlobalLocked(env.hubEpoch, env.seq, env.payload, nowMs)
        }
    }

    fun prependOlderPage(page: SessionDetailEnvelope): Int {
        synchronized(lock) {
            val cur = _snapshot.value
            if (cur.hubEpoch != 0L && page.hubEpoch != cur.hubEpoch) return 0
            val det = cur.activeDetail ?: return 0
            if (det.hubEpoch != page.hubEpoch || det.summary.id != page.summary.id) return 0

            val seen = det.messages.mapTo(HashSet()) { it.id }
            val prepended = page.messages.filter { seen.add(it.id) }
            if (prepended.isEmpty() && det.hasOlder == page.hasOlder) return 0

            val nextDetail = det.copy(
                messages = prepended + det.messages,
                hasOlder = page.hasOlder,
                totalMessages = maxOf(det.totalMessages, page.totalMessages),
            )
            _snapshot.value = cur.copy(activeDetail = nextDetail)
            coalescer?.recordDirty(_snapshot.value, sessionId = det.summary.id, structureDirty = true)
            return prepended.size
        }
    }

    fun updateSummary(summary: SessionSummaryLite) {
        synchronized(lock) {
            val cur = _snapshot.value
            val existing = cur.sessions[summary.id]
            if (existing != null && summary.rev < existing.rev) return
            val nextDetail = cur.activeDetail?.let { det ->
                if (det.summary.id == summary.id) det.copy(summary = summary) else det
            }
            val nextThinking = if (cur.activeDetail?.summary?.id == summary.id &&
                summary.phase != SessionPhase.WORKING
            ) {
                null
            } else {
                cur.liveThinkingMsgId
            }
            val detailMessages = if (cur.activeDetail?.summary?.id == summary.id) {
                cur.activeDetail.messages
            } else {
                null
            }
            val updatedSnap = updateTurnDurations(
                snap = cur.copy(
                    sessions = cur.sessions + (summary.id to summary),
                    activeDetail = nextDetail,
                    liveThinkingMsgId = nextThinking,
                ),
                prevSummary = existing,
                nextSummary = summary,
                detailMessages = detailMessages,
            )
            _snapshot.value = updatedSnap
            coalescer?.recordDirty(_snapshot.value, sessionId = summary.id)
        }
    }

    fun updateMargin(sessionId: SessionId, margin: MarginSummary) {
        synchronized(lock) {
            val cur = _snapshot.value
            val preview = margin.toPreview()
            val updatedSessions = cur.sessions[sessionId]?.let { s ->
                cur.sessions + (sessionId to s.withMarginPreview(preview))
            } ?: cur.sessions
            val nextDetail = cur.activeDetail?.let { det ->
                if (det.summary.id == sessionId) {
                    det.copy(
                        summary = det.summary.withMarginPreview(preview),
                        fullMargin = margin,
                    )
                } else {
                    det
                }
            }
            _snapshot.value = cur.copy(sessions = updatedSessions, activeDetail = nextDetail)
            coalescer?.recordDirty(_snapshot.value, sessionId = sessionId)
        }
    }

    fun updatePinnedModels(pinnedIds: List<String>) {
        synchronized(lock) {
            _snapshot.value = _snapshot.value.copy(pinnedModelIds = pinnedIds)
            coalescer?.recordStructureDirty(_snapshot.value)
        }
    }

    fun resolveToastLocal(toastId: String) {
        synchronized(lock) {
            val cur = _snapshot.value
            val nextActive = cur.activeToasts.filterNot { it.id == toastId }
            val nextInbox = cur.toastInbox.map {
                if (it.id == toastId && !it.resolved) it.copy(resolved = true) else it
            }
            if (nextActive.size == cur.activeToasts.size && nextInbox == cur.toastInbox) return
            _snapshot.value = cur.copy(activeToasts = nextActive, toastInbox = nextInbox)
            coalescer?.recordStructureDirty(_snapshot.value)
        }
    }

    fun resolveDialogLocal(requestId: String) {
        synchronized(lock) {
            val cur = _snapshot.value
            val removed = cur.pendingDialogs.firstOrNull { it.requestId == requestId } ?: return
            val nextDialogs = cur.pendingDialogs.filterNot { it.requestId == requestId }
            val updated = clearResolvedPromptIfNoneRemain(
                cur.copy(pendingDialogs = nextDialogs),
                removed.sessionId,
            )
            _snapshot.value = updated
            coalescer?.recordStructureDirty(updated)
        }
    }

    fun resolveElicitationLocal(requestId: String) {
        synchronized(lock) {
            val cur = _snapshot.value
            val removed = cur.pendingElicitations.firstOrNull { it.requestId == requestId } ?: return
            val nextElicitations = cur.pendingElicitations.filterNot { it.requestId == requestId }
            val updated = clearResolvedPromptIfNoneRemain(
                cur.copy(pendingElicitations = nextElicitations),
                removed.sessionId,
            )
            _snapshot.value = updated
            coalescer?.recordStructureDirty(updated)
        }
    }

    private fun clearResolvedPromptIfNoneRemain(snap: ReplicaSnapshot, rawSessionId: String): ReplicaSnapshot {
        val stillPending = snap.pendingDialogs.any { it.sessionId == rawSessionId } ||
            snap.pendingElicitations.any { it.sessionId == rawSessionId }
        if (stillPending) return snap
        val sid = SessionId(rawSessionId)
        val existing = snap.sessions[sid] ?: return snap
        val nextPhase = if (existing.phase == SessionPhase.WAITING_INPUT) SessionPhase.WORKING else existing.phase
        if (!existing.hasPendingPrompt && nextPhase == existing.phase) return snap
        val updatedSummary = existing.copy(hasPendingPrompt = false, phase = nextPhase)
        val nextDetail = snap.activeDetail?.let { det ->
            if (det.summary.id == sid) det.copy(summary = updatedSummary) else det
        }
        return snap.copy(
            sessions = snap.sessions + (sid to updatedSummary),
            activeDetail = nextDetail,
        )
    }

    fun updateBtwTabs(sessionId: SessionId, tabs: List<BtwTab>, activeTab: String?) {
        synchronized(lock) {
            val cur = _snapshot.value
            val det = cur.activeDetail ?: return
            if (det.summary.id != sessionId) return
            _snapshot.value = cur.copy(
                activeDetail = det.copy(btwTabs = tabs, activeBtwTab = activeTab),
            )
            btwStateVersion++
            coalescer?.recordDirty(_snapshot.value, sessionId = sessionId, structureDirty = true)
        }
    }

    fun updateBtwTabsIfUnchanged(
        sessionId: SessionId,
        tabs: List<BtwTab>,
        activeTab: String?,
        expectedBtwVersion: Long,
    ): Boolean {
        synchronized(lock) {
            if (btwStateVersion != expectedBtwVersion) return false
            val cur = _snapshot.value
            val det = cur.activeDetail ?: return false
            if (det.summary.id != sessionId) return false
            _snapshot.value = cur.copy(
                activeDetail = det.copy(btwTabs = tabs, activeBtwTab = activeTab),
            )
            btwStateVersion++
            coalescer?.recordDirty(_snapshot.value, sessionId = sessionId, structureDirty = true)
            return true
        }
    }

    fun computeMarkReadIfForeground(
        isAppForeground: Boolean,
        viewedSessionId: SessionId?,
        isTranscriptVisible: Boolean = true,
        minSeqFloor: Long = 0L,
    ): MarkReadCommand? {
        if (!isAppForeground || !isTranscriptVisible || viewedSessionId == null) return null
        synchronized(lock) {
            if (hydratingSession?.first == viewedSessionId) return null
            val cur = _snapshot.value
            val det = cur.activeDetail ?: return null
            if (det.summary.id != viewedSessionId || (cur.hubEpoch != 0L && det.hubEpoch != cur.hubEpoch)) {
                return null
            }
            val summary = cur.sessions[viewedSessionId] ?: det.summary
            if (summary.lifecycle.isArchived) return null
            val hasUnread = summary.unreadDone || summary.lastCompletedTurnSeq > summary.lastReadSeq
            if (!hasUnread) return null
            val upToSeq = maxOf(summary.lastCompletedTurnSeq, det.snapshotSeq, minSeqFloor)
            return MarkReadCommand(sessionId = viewedSessionId, upToSeq = upToSeq)
        }
    }

    private fun applyDetailOrGlobalLocked(
        hubEpoch: Long,
        seq: Long,
        payload: HubPayload,
        nowMs: Long,
    ): ReplicaEffect {
        val cur = _snapshot.value
        return when (payload) {
            is HubPayload.SnapshotRequired -> ReplicaEffect.ResyncBootstrap

            is HubPayload.SessionUpsert -> {
                val sid = payload.session.id
                val det = cur.activeDetail
                val prev = cur.sessions[sid] ?: det?.takeIf { it.summary.id == sid }?.summary
                val updateDet = det != null && det.summary.id == sid && !isStaleForDetail(det, hubEpoch, seq)
                val nextThinking = if (updateDet && payload.session.phase != SessionPhase.WORKING) {
                    null
                } else {
                    cur.liveThinkingMsgId
                }
                val detailMessages = if (det != null && det.summary.id == sid) det.messages else null
                _snapshot.value = updateTurnDurations(
                    snap = cur.copy(
                        sessions = cur.sessions + (sid to payload.session),
                        activeDetail = if (updateDet) det!!.copy(summary = payload.session) else det,
                        liveThinkingMsgId = nextThinking,
                    ),
                    prevSummary = prev,
                    nextSummary = payload.session,
                    detailMessages = detailMessages,
                )
                coalescer?.recordDirty(_snapshot.value, sessionId = sid)
                ReplicaEffect.None
            }

            is HubPayload.SessionRemoved -> {
                val sid = SessionId(payload.sessionId)
                if (hydratingSession?.first == sid) {
                    hydratingSession = null
                }
                val clearDetail = cur.activeDetail?.summary?.id == sid
                val removedPrefix = "${sid.value}:"
                _snapshot.value = cur.copy(
                    sessions = cur.sessions - sid,
                    activeDetail = if (clearDetail) null else cur.activeDetail,
                    liveThinkingMsgId = if (clearDetail) null else cur.liveThinkingMsgId,
                    turnDurationsMs = cur.turnDurationsMs.filterKeys { !it.startsWith(removedPrefix) },
                    recentSessionTurnDurationsMs = cur.recentSessionTurnDurationsMs - sid,
                )
                coalescer?.recordDirty(_snapshot.value, sessionId = sid, structureDirty = true)
                ReplicaEffect.SessionRemoved(sid)
            }

            is HubPayload.MarginUpdated -> {
                val sid = payload.sessionId
                val preview = payload.margin.toPreview()
                val updatedSessions = cur.sessions[sid]?.let { s ->
                    cur.sessions + (sid to s.withMarginPreview(preview))
                } ?: cur.sessions
                val det = cur.activeDetail
                val nextDetail = if (det != null && det.summary.id == sid && !isStaleForDetail(det, hubEpoch, seq)) {
                    det.copy(
                        summary = det.summary.withMarginPreview(preview),
                        fullMargin = payload.margin,
                    )
                } else {
                    det
                }
                _snapshot.value = cur.copy(sessions = updatedSessions, activeDetail = nextDetail)
                coalescer?.recordDirty(_snapshot.value, sessionId = sid)
                ReplicaEffect.None
            }

            is HubPayload.MessageAppended -> {
                val det = cur.activeDetail
                if (det != null && det.summary.id.value == payload.sessionId && !isStaleForDetail(det, hubEpoch, seq)) {
                    val idx = det.messages.indexOfFirst { it.id == payload.message.id }
                    val nextMessages = if (idx >= 0) {
                        val existing = det.messages[idx]
                        val nextText = if (payload.message.text.length >= existing.text.length) {
                            payload.message.text
                        } else {
                            existing.text
                        }
                        val nextThought = when {
                            payload.message.thought == null -> existing.thought
                            existing.thought == null ||
                                payload.message.thought!!.length >= existing.thought!!.length ->
                                payload.message.thought
                            else -> existing.thought
                        }
                        val nextCreatedAtMs = if (payload.message.createdAtMs > 0L) {
                            payload.message.createdAtMs
                        } else {
                            existing.createdAtMs
                        }
                        val merged = existing.copy(
                            text = nextText,
                            thought = nextThought,
                            createdAtMs = nextCreatedAtMs,
                            toolCalls = payload.message.toolCalls,
                            isRecovered = payload.message.isRecovered,
                        )
                        det.messages.toMutableList().apply { set(idx, merged) }
                    } else {
                        det.messages + payload.message
                    }
                    _snapshot.value = cur.copy(activeDetail = det.copy(messages = nextMessages))
                    coalescer?.recordDirty(
                        _snapshot.value,
                        sessionId = det.summary.id,
                        messageId = payload.message.id,
                    )
                }
                ReplicaEffect.None
            }

            is HubPayload.TurnDelta -> {
                val det = cur.activeDetail
                if (det != null && det.summary.id.value == payload.sessionId && !isStaleForDetail(det, hubEpoch, seq)) {
                    val nextThinking = when {
                        !payload.thoughtDelta.isNullOrEmpty() && payload.textDelta.isEmpty() ->
                            payload.messageId
                        payload.textDelta.isNotEmpty() && cur.liveThinkingMsgId == payload.messageId ->
                            null
                        else -> cur.liveThinkingMsgId
                    }
                    val idx = det.messages.indexOfFirst { it.id == payload.messageId }
                    val nextMessages = if (idx >= 0) {
                        val existing = det.messages[idx]
                        val nextThought = if (payload.thoughtDelta != null) {
                            (existing.thought ?: "") + payload.thoughtDelta!!
                        } else {
                            existing.thought
                        }
                        val updated = existing.copy(
                            text = existing.text + payload.textDelta,
                            thought = nextThought,
                        )
                        det.messages.toMutableList().apply { set(idx, updated) }
                    } else {
                        det.messages + ChatMessage(
                            id = payload.messageId,
                            role = MessageRole.ASSISTANT,
                            text = payload.textDelta,
                            thought = payload.thoughtDelta,
                            createdAtMs = nowMs,
                        )
                    }
                    _snapshot.value = cur.copy(
                        activeDetail = det.copy(messages = nextMessages),
                        liveThinkingMsgId = nextThinking,
                    )
                    coalescer?.recordDirty(
                        _snapshot.value,
                        sessionId = det.summary.id,
                        messageId = payload.messageId,
                    )
                }
                ReplicaEffect.None
            }

            is HubPayload.BtwUpdated -> {
                val det = cur.activeDetail
                if (det != null && det.summary.id.value == payload.sessionId && !isStaleForDetail(det, hubEpoch, seq)) {
                    _snapshot.value = cur.copy(
                        activeDetail = det.copy(
                            btwTabs = payload.tabs,
                            activeBtwTab = payload.activeTab,
                        ),
                    )
                    btwStateVersion++
                    coalescer?.recordDirty(_snapshot.value, sessionId = det.summary.id)
                }
                ReplicaEffect.None
            }

            is HubPayload.BtwDelta -> {
                val det = cur.activeDetail
                if (det != null && det.summary.id.value == payload.sessionId && !isStaleForDetail(det, hubEpoch, seq)) {
                    val tabIdx = det.btwTabs.indexOfFirst { it.id == payload.tabId }
                    if (tabIdx >= 0) {
                        val tab = det.btwTabs[tabIdx]
                        val hasUpdate = payload.textDelta.isNotEmpty() ||
                            !payload.thoughtDelta.isNullOrEmpty() ||
                            payload.toolCall != null
                        val msgIdx = tab.messages.indexOfFirst { it.id == payload.messageId }
                        val nextMsgs = when {
                            msgIdx >= 0 -> {
                                val ex = tab.messages[msgIdx]
                                val nextThought = if (payload.thoughtDelta != null) {
                                    (ex.thought ?: "") + payload.thoughtDelta!!
                                } else {
                                    ex.thought
                                }
                                val nextTools = payload.toolCall?.let { tc ->
                                    val tcIdx = ex.toolCalls.indexOfFirst { it.id == tc.id }
                                    if (tcIdx >= 0) {
                                        ex.toolCalls.toMutableList().apply { set(tcIdx, ex.toolCalls[tcIdx].mergeUpdate(tc)) }
                                    } else {
                                        ex.toolCalls + tc.withFallbacks()
                                    }
                                } ?: ex.toolCalls
                                tab.messages.toMutableList().apply {
                                    set(
                                        msgIdx,
                                        ex.copy(
                                            text = ex.text + payload.textDelta,
                                            thought = nextThought,
                                            toolCalls = nextTools,
                                        ),
                                    )
                                }
                            }
                            hasUpdate -> tab.messages + ChatMessage(
                                id = payload.messageId,
                                role = MessageRole.ASSISTANT,
                                text = payload.textDelta,
                                thought = payload.thoughtDelta,
                                createdAtMs = nowMs,
                                toolCalls = listOfNotNull(payload.toolCall?.withFallbacks()),
                            )
                            else -> tab.messages
                        }
                        val updatedTab = tab.copy(
                            messages = nextMsgs,
                            working = if (payload.done) false else tab.working,
                        )
                        val nextTabs = det.btwTabs.toMutableList().apply { set(tabIdx, updatedTab) }
                        _snapshot.value = cur.copy(activeDetail = det.copy(btwTabs = nextTabs))
                        btwStateVersion++
                        coalescer?.recordDirty(
                            _snapshot.value,
                            sessionId = det.summary.id,
                            messageId = payload.messageId,
                        )
                    }
                }
                ReplicaEffect.None
            }

            is HubPayload.Toast -> {
                when (val ev = payload.event) {
                    is ToastEvent.Upsert -> {
                        val rec = ev.record
                        val nextActive = if (rec.resolved) {
                            cur.activeToasts.filterNot { it.id == rec.id }
                        } else {
                            val pos = cur.activeToasts.indexOfFirst {
                                it.id == rec.id || (rec.dedupeKey != null && it.dedupeKey == rec.dedupeKey)
                            }
                            if (pos >= 0) {
                                cur.activeToasts.toMutableList().apply { set(pos, rec) }
                            } else {
                                cur.activeToasts + rec
                            }
                        }
                        val inboxPos = cur.toastInbox.indexOfFirst { it.id == rec.id }
                        val nextInbox = if (inboxPos >= 0) {
                            cur.toastInbox.toMutableList().apply { set(inboxPos, rec) }
                        } else {
                            (listOf(rec) + cur.toastInbox).take(200)
                        }
                        _snapshot.value = cur.copy(activeToasts = nextActive, toastInbox = nextInbox)
                    }
                    is ToastEvent.Resolve -> {
                        val nextActive = cur.activeToasts.filterNot { it.id == ev.toastId }
                        val nextInbox = cur.toastInbox.map {
                            if (it.id == ev.toastId) it.copy(resolved = true) else it
                        }
                        _snapshot.value = cur.copy(activeToasts = nextActive, toastInbox = nextInbox)
                    }
                    is ToastEvent.Snapshot -> {
                        _snapshot.value = cur.copy(
                            activeToasts = ev.active.filterNot { it.resolved },
                            toastInbox = ev.inbox,
                        )
                    }
                }
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.ToastUpdated
            }

            is HubPayload.DialogRequested -> {
                if (cur.pendingDialogs.none { it.requestId == payload.dialog.requestId }) {
                    _snapshot.value = cur.copy(pendingDialogs = cur.pendingDialogs + payload.dialog)
                    coalescer?.recordStructureDirty(_snapshot.value)
                }
                ReplicaEffect.DialogChanged
            }

            is HubPayload.DialogResolved -> {
                _snapshot.value = cur.copy(
                    pendingDialogs = cur.pendingDialogs.filterNot { it.requestId == payload.requestId },
                )
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.DialogChanged
            }

            is HubPayload.ElicitationRequested -> {
                if (cur.pendingElicitations.none { it.requestId == payload.elicitation.requestId }) {
                    _snapshot.value = cur.copy(
                        pendingElicitations = cur.pendingElicitations + payload.elicitation,
                    )
                    coalescer?.recordStructureDirty(_snapshot.value)
                }
                ReplicaEffect.ElicitationChanged
            }

            is HubPayload.ElicitationResolved -> {
                _snapshot.value = cur.copy(
                    pendingElicitations = cur.pendingElicitations.filterNot {
                        it.requestId == payload.requestId
                    },
                )
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.ElicitationChanged
            }

            is HubPayload.QuotaUpdated -> {
                _snapshot.value = cur.copy(quota = payload.quota)
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.None
            }

            is HubPayload.CatalogUpdated -> {
                _snapshot.value = cur.copy(
                    models = payload.models,
                    pinnedModelIds = payload.pinnedModelIds,
                )
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.None
            }

            is HubPayload.ConfigUpdated -> {
                _snapshot.value = cur.copy(runtimeConfig = payload.config)
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.None
            }

            is HubPayload.CommandsUpdated -> {
                _snapshot.value = cur.copy(availableCommands = payload.commands)
                coalescer?.recordStructureDirty(_snapshot.value)
                ReplicaEffect.None
            }

            is HubPayload.WebChatsUpdated -> ReplicaEffect.None
        }
    }

    private fun updateTurnDurations(
        snap: ReplicaSnapshot,
        prevSummary: SessionSummaryLite?,
        nextSummary: SessionSummaryLite,
        detailMessages: List<ChatMessage>?,
    ): ReplicaSnapshot {
        if (prevSummary == null || nextSummary.rev < prevSummary.rev) return snap
        val prevActive = prevSummary.phase == SessionPhase.WORKING || prevSummary.phase == SessionPhase.WAITING_INPUT
        val nextActive = nextSummary.phase == SessionPhase.WORKING || nextSummary.phase == SessionPhase.WAITING_INPUT
        if (!prevActive && nextSummary.phase == SessionPhase.WORKING) {
            return if (nextSummary.id in snap.recentSessionTurnDurationsMs) {
                snap.copy(recentSessionTurnDurationsMs = snap.recentSessionTurnDurationsMs - nextSummary.id)
            } else {
                snap
            }
        }
        val settled = prevActive && !nextActive && nextSummary.startedWorkAtMs == null
        if (!settled) return snap
        val startHostMs = prevSummary.startedWorkAtMs
            ?: detailMessages?.lastOrNull()?.takeIf { it.role == MessageRole.ASSISTANT }?.createdAtMs?.takeIf { it > 0L }
        val endHostMs = nextSummary.updatedAtMs
        if (startHostMs == null || startHostMs <= 0L || endHostMs < startHostMs) {
            return if (nextSummary.id in snap.recentSessionTurnDurationsMs) {
                snap.copy(recentSessionTurnDurationsMs = snap.recentSessionTurnDurationsMs - nextSummary.id)
            } else {
                snap
            }
        }
        val durationMs = endHostMs - startHostMs
        val lastAsst = detailMessages?.lastOrNull { it.role == MessageRole.ASSISTANT }
        return if (lastAsst != null) {
            snap.copy(
                turnDurationsMs = putCapped(snap.turnDurationsMs, "${nextSummary.id.value}:${lastAsst.id}", durationMs),
                recentSessionTurnDurationsMs = snap.recentSessionTurnDurationsMs - nextSummary.id,
            )
        } else {
            snap.copy(
                recentSessionTurnDurationsMs = putCapped(
                    snap.recentSessionTurnDurationsMs,
                    nextSummary.id,
                    startHostMs to durationMs,
                ),
            )
        }
    }

    private fun <K, V> putCapped(map: Map<K, V>, key: K, value: V, maxSize: Int = MAX_TRACKED_DURATIONS): Map<K, V> {
        val next = LinkedHashMap<K, V>(map.size + 1)
        next.putAll(map)
        next.remove(key)
        next[key] = value
        val iter = next.entries.iterator()
        while (next.size > maxSize && iter.hasNext()) {
            iter.next()
            iter.remove()
        }
        return next
    }

    private fun isStaleForDetail(det: SessionDetailEnvelope, hubEpoch: Long, seq: Long): Boolean =
        det.hubEpoch != hubEpoch || seq <= det.snapshotSeq

    private companion object {
        const val MAX_TRACKED_DURATIONS = 256
    }

    private fun payloadSessionId(payload: HubPayload): String? = when (payload) {
        is HubPayload.SessionUpsert -> payload.session.id.value
        is HubPayload.SessionRemoved -> payload.sessionId
        is HubPayload.MessageAppended -> payload.sessionId
        is HubPayload.TurnDelta -> payload.sessionId
        is HubPayload.BtwUpdated -> payload.sessionId
        is HubPayload.BtwDelta -> payload.sessionId
        is HubPayload.MarginUpdated -> payload.sessionId.value
        else -> null
    }
}
