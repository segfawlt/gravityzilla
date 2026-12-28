package io.github.segfawlt.gravityzilla.wire

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
enum class TriageBucket {
    @SerialName("needs_decision") NEEDS_DECISION,
    @SerialName("running") RUNNING,
    @SerialName("parked") PARKED,
    @SerialName("idle") IDLE,
}

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("kind")
sealed class TriageAlert {
    @Serializable
    @SerialName("unblocked_by")
    data class UnblockedBy(
        @SerialName("session_id") val sessionId: SessionId,
    ) : TriageAlert()

    @Serializable
    @SerialName("blocker_failed")
    data class BlockerFailed(
        @SerialName("session_id") val sessionId: SessionId,
    ) : TriageAlert()
}

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("type")
sealed class TriageActor {
    @Serializable
    @SerialName("manual_tui")
    data object ManualTui : TriageActor()

    @Serializable
    @SerialName("remote_client")
    data object RemoteClient : TriageActor()

    @Serializable
    @SerialName("organizer_agent")
    data class OrganizerAgent(
        @SerialName("caller_session_id") val callerSessionId: SessionId,
    ) : TriageActor()

    @Serializable
    @SerialName("system_dag")
    data object SystemDag : TriageActor()
}

@Serializable
data class TriageMeta(
    val rev: Long = 1L,
    val cluster: String? = null,
    @SerialName("waiting_on") val waitingOn: Set<SessionId> = emptySet(),
    val alert: TriageAlert? = null,
    @SerialName("updated_by") val updatedBy: TriageActor = TriageActor.ManualTui,
    @SerialName("updated_at_ms") val updatedAtMs: Long = 0L,
)

fun deriveTriageBucketWithOutcome(
    lifecycle: LifecycleStateDto,
    phase: SessionPhase,
    hasPendingPrompt: Boolean,
    unreadDone: Boolean,
    hasBgTasks: Boolean,
    alert: TriageAlert?,
    outcomeKind: String? = null,
): TriageBucket? {
    val active = lifecycle as? LifecycleStateDto.Active ?: return null
    if (hasPendingPrompt ||
        phase == SessionPhase.WAITING_INPUT ||
        phase == SessionPhase.FAILED ||
        alert is TriageAlert.BlockerFailed
    ) {
        return TriageBucket.NEEDS_DECISION
    }
    if (phase == SessionPhase.WORKING || hasBgTasks) {
        return TriageBucket.RUNNING
    }
    if (active.parked) {
        return TriageBucket.PARKED
    }
    if (unreadDone ||
        alert is TriageAlert.UnblockedBy ||
        (phase == SessionPhase.IDLE && (outcomeKind == "needs_input" || outcomeKind == "blocked"))
    ) {
        return TriageBucket.NEEDS_DECISION
    }
    return TriageBucket.IDLE
}
