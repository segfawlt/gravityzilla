package io.github.segfawlt.gravityzilla.replica

import io.github.segfawlt.gravityzilla.wire.SessionId
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.isActive

const val DEFAULT_FRAME_COALESCE_MS: Long = 16L

data class UiPatch(
    val dirtySessions: Set<SessionId>,
    val dirtyMessages: Set<String>,
    val structureDirty: Boolean,
)

class FrameCoalescer {
    private val lock = Any()
    private var latestSnapshot: ReplicaSnapshot? = null
    private val dirtySessions = LinkedHashSet<SessionId>()
    private val dirtyMessages = LinkedHashSet<String>()
    private var structureDirty: Boolean = false
    private var hasPending: Boolean = false

    fun recordDirty(
        snapshot: ReplicaSnapshot,
        sessionId: SessionId? = null,
        messageId: String? = null,
        structureDirty: Boolean = false,
    ) {
        synchronized(lock) {
            latestSnapshot = snapshot
            sessionId?.let { dirtySessions.add(it) }
            messageId?.let { dirtyMessages.add(it) }
            if (structureDirty) {
                this.structureDirty = true
            }
            hasPending = true
        }
    }

    fun recordStructureDirty(snapshot: ReplicaSnapshot) {
        recordDirty(snapshot = snapshot, structureDirty = true)
    }

    fun drainPatch(): Pair<ReplicaSnapshot, UiPatch>? {
        synchronized(lock) {
            if (!hasPending) return null
            val snap = latestSnapshot ?: return null
            val patch = UiPatch(
                dirtySessions = dirtySessions.toSet(),
                dirtyMessages = dirtyMessages.toSet(),
                structureDirty = structureDirty,
            )
            dirtySessions.clear()
            dirtyMessages.clear()
            structureDirty = false
            hasPending = false
            return snap to patch
        }
    }

    fun coalescedFlow(intervalMs: Long = DEFAULT_FRAME_COALESCE_MS): Flow<Pair<ReplicaSnapshot, UiPatch>> =
        channelFlow {
            val clampedInterval = intervalMs.coerceIn(8L, 64L)
            while (isActive) {
                drainPatch()?.let { send(it) }
                delay(clampedInterval)
            }
        }
}
