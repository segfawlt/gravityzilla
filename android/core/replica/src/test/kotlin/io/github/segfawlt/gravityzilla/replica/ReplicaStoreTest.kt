package io.github.segfawlt.gravityzilla.replica

import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import io.github.segfawlt.gravityzilla.wire.AttachmentPayload
import io.github.segfawlt.gravityzilla.wire.BootstrapResponse
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.LifecycleStateDto
import io.github.segfawlt.gravityzilla.wire.MarginOutcome
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import io.github.segfawlt.gravityzilla.wire.ToolCallView
import io.github.segfawlt.gravityzilla.wire.TriageAlert
import io.github.segfawlt.gravityzilla.wire.TriageBucket
import io.github.segfawlt.gravityzilla.wire.TriageMeta
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import kotlinx.serialization.builtins.ListSerializer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ReplicaStoreTest {
    private fun fixturePath(name: String): Path {
        val candidates = listOf(
            Paths.get("..", "..", "..", "shared", "wire-fixtures", name),
            Paths.get("..", "shared", "wire-fixtures", name),
            Paths.get("shared", "wire-fixtures", name),
        )
        return candidates.firstOrNull { Files.exists(it) }
            ?: error("Missing shared/wire-fixtures/$name")
    }

    private fun readFixture(name: String): String = Files.readString(fixturePath(name))

    private fun sampleSummary(
        id: String,
        slot: Int = 1,
        phase: SessionPhase = SessionPhase.WORKING,
        unreadDone: Boolean = false,
        lastCompletedSeq: Long = 0L,
        lastReadSeq: Long = 0L,
    ): SessionSummaryLite = SessionSummaryLite(
        id = SessionId(id),
        rev = 1L,
        title = "Session $id",
        repoGroup = "gravityzilla",
        cwd = "/tmp/proj",
        lifecycle = LifecycleStateDto.Active(slotNumber = slot, parked = false),
        phase = phase,
        unreadDone = unreadDone,
        lastCompletedTurnSeq = lastCompletedSeq,
        lastReadSeq = lastReadSeq,
        messageCount = 1,
        touched = true,
    )

    @Test
    fun hydrationBuffersNewerSseDropsStaleSeqAndRejectsPostRemove() {
        val store = ReplicaStore()
        val s1 = sampleSummary("s1", slot = 1, phase = SessionPhase.WORKING)
        store.applyEnvelope(
            HubEnvelope(hubEpoch = 4L, seq = 10L, payload = HubPayload.SessionUpsert(s1)),
            nowMs = 900L,
        )

        store.beginHydration(SessionId("s1"))
        assertTrue(store.isHydrating(SessionId("s1")))

        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 4L,
                seq = 11L,
                payload = HubPayload.TurnDelta(
                    sessionId = "s1",
                    messageId = "msg-1",
                    textDelta = "STALE_DELTA ",
                ),
            ),
            nowMs = 1_000L,
        )
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 4L,
                seq = 14L,
                payload = HubPayload.TurnDelta(
                    sessionId = "s1",
                    messageId = "msg-1",
                    textDelta = " NEW_TAIL",
                ),
            ),
            nowMs = 1_010L,
        )

        // Header x-agy-snapshot-seq: 4:13 overrides envelope snapshotSeq=12 so seq<=13 drops and seq=14 replays
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 4L,
                seq = 13L,
                payload = HubPayload.TurnDelta(
                    sessionId = "s1",
                    messageId = "msg-1",
                    textDelta = "HEADER_COVERED ",
                ),
            ),
            nowMs = 1_005L,
        )

        // Stale epoch must be rejected without clearing active hydration
        assertFalse(
            store.finishHydration(
                envelope = SessionDetailEnvelope(
                    hubEpoch = 3L,
                    snapshotSeq = 12L,
                    summary = s1,
                    messages = emptyList(),
                    btwTabs = emptyList(),
                ),
                headerCursor = "3:12",
                nowMs = 1_015L,
            ),
        )
        assertTrue(store.isHydrating(SessionId("s1")))

        val applied = store.finishHydration(
            envelope = SessionDetailEnvelope(
                hubEpoch = 4L,
                snapshotSeq = 12L,
                summary = s1,
                messages = listOf(
                    ChatMessage(
                        id = "msg-1",
                        role = MessageRole.ASSISTANT,
                        text = "SNAPSHOT_BASE",
                        createdAtMs = 950L,
                    ),
                ),
                btwTabs = emptyList(),
            ),
            headerCursor = "4:13",
            nowMs = 1_020L,
        )
        assertTrue(applied)
        assertFalse(store.isHydrating(SessionId("s1")))
        val detail = store.current().activeDetail!!
        assertEquals(1, detail.messages.size)
        assertEquals("SNAPSHOT_BASE NEW_TAIL", detail.messages[0].text)
        assertEquals("4:14", store.current().sseCursor())

        // Post-SessionRemoved resurrection check
        store.beginHydration(SessionId("s1"))
        val removedEffect = store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 4L,
                seq = 15L,
                payload = HubPayload.SessionRemoved(sessionId = "s1"),
            ),
            nowMs = 1_030L,
        )
        assertEquals(ReplicaEffect.SessionRemoved(SessionId("s1")), removedEffect)
        assertFalse(store.isHydrating(SessionId("s1")))
        assertFalse(
            store.finishHydration(
                envelope = SessionDetailEnvelope(
                    hubEpoch = 4L,
                    snapshotSeq = 14L,
                    summary = s1,
                    messages = emptyList(),
                    btwTabs = emptyList(),
                ),
                nowMs = 1_040L,
            ),
        )
        assertNull(store.current().activeDetail)
        assertFalse(store.current().sessions.containsKey(SessionId("s1")))
    }

    @Test
    fun messageAppendedMonotonicUpsertPreservesTextAndUpdatesToolCalls() {
        val boot = AgyWireJson.decodeFromString(BootstrapResponse.serializer(), readFixture("bootstrap.json"))
        val detail = AgyWireJson.decodeFromString(
            SessionDetailEnvelope.serializer(),
            readFixture("session_detail.json"),
        )
        val trace = AgyWireJson.decodeFromString(
            ListSerializer(HubEnvelope.serializer()),
            readFixture("sse_hydration_trace.json"),
        )

        val store = ReplicaStore()
        store.applyBootstrap(boot)
        store.beginHydration(SessionId("sess-1"))

        // Feed seq=21 (stale relative to detail snapshotSeq=22) and seq=23 (thought-only TurnDelta) during hydration
        store.applyEnvelope(trace[0], nowMs = 1_000L)
        store.applyEnvelope(trace[1], nowMs = 1_005L)

        assertTrue(store.finishHydration(detail, headerCursor = "9:22", nowMs = 1_010L))
        // Thought-only delta at seq=23 must arm liveThinkingMsgId while dropping seq=21
        assertEquals("a-1", store.current().liveThinkingMsgId)
        assertFalse(store.current().activeDetail!!.messages[1].text.contains("STALE_SHOULD_DROP"))

        // seq=24: same-ID MessageAppended with 2 tool calls; must upsert in place without duplicating message a-1
        store.applyEnvelope(trace[2], nowMs = 1_020L)
        val afterToolUpsert = store.current().activeDetail!!
        assertEquals(2, afterToolUpsert.messages.size)
        assertEquals(2, afterToolUpsert.messages[1].toolCalls.size)
        assertEquals("tc-2", afterToolUpsert.messages[1].toolCalls[1].id)

        // Ensure shorter incoming text on same-ID MessageAppended never truncates longer streamed text
        store.applyEnvelope(trace[3], nowMs = 1_025L) // seq=25 text delta -> clears liveThinkingMsgId
        assertNull(store.current().liveThinkingMsgId)
        val fullStreamedText = store.current().activeDetail!!.messages[1].text
        assertTrue(fullStreamedText.endsWith("All checks passed."))

        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 9L,
                seq = 25L, // duplicate seq ignored
                payload = HubPayload.TurnDelta("sess-1", "a-1", "DUP"),
            ),
        )
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 9L,
                seq = 26L,
                payload = HubPayload.MessageAppended(
                    sessionId = "sess-1",
                    message = ChatMessage(
                        id = "a-1",
                        role = MessageRole.ASSISTANT,
                        text = "short",
                        thought = "short",
                        createdAtMs = 1L,
                        toolCalls = listOf(ToolCallView(id = "tc-3", status = "running")),
                    ),
                ),
            ),
        )
        val preserved = store.current().activeDetail!!.messages[1]
        assertEquals(fullStreamedText, preserved.text)
        assertEquals("tc-3", preserved.toolCalls.single().id)

        // Second-step thought-only TurnDelta re-arms liveThinkingMsgId even after earlier text exists
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 9L,
                seq = 27L,
                payload = HubPayload.TurnDelta(
                    sessionId = "sess-1",
                    messageId = "a-1",
                    textDelta = "",
                    thoughtDelta = " Step 2 reasoning...",
                ),
            ),
        )
        assertEquals("a-1", store.current().liveThinkingMsgId)

        // SnapshotRequired triggers ResyncBootstrap without advancing lastSeq to 99
        val resync = store.applyEnvelope(trace.last(), nowMs = 1_050L)
        assertEquals(ReplicaEffect.ResyncBootstrap, resync)
        assertEquals(27L, store.current().lastSeq)
    }

    @Test
    fun markReadFiresStrictlyWhenForegroundAndViewed() {
        val store = ReplicaStore()
        val s1 = sampleSummary(
            id = "s1",
            phase = SessionPhase.IDLE,
            unreadDone = true,
            lastCompletedSeq = 30L,
            lastReadSeq = 20L,
        )
        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 2L,
                snapshotSeq = 32L,
                summary = s1,
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
            headerCursor = "2:32",
        )

        // Backgrounded phone MUST NEVER emit MarkReadCommand (protects desktop unread_done)
        assertNull(
            store.computeMarkReadIfForeground(
                isAppForeground = false,
                viewedSessionId = SessionId("s1"),
            ),
        )
        // Different viewed session MUST NEVER emit MarkReadCommand
        assertNull(
            store.computeMarkReadIfForeground(
                isAppForeground = true,
                viewedSessionId = SessionId("s2"),
            ),
        )
        // Foreground + matching hydrated session emits upToSeq = max(30, 32) = 32
        val cmd = store.computeMarkReadIfForeground(
            isAppForeground = true,
            viewedSessionId = SessionId("s1"),
        )
        assertNotNull(cmd)
        assertEquals(SessionId("s1"), cmd!!.sessionId)
        assertEquals(32L, cmd.upToSeq)
    }

    @Test
    fun outboxValidatorAndFrameCoalescerEnforceBounds() {
        assertTrue(
            OutboxValidator.validatePrompt(
                SendPromptRequest(clientMsgId = "", text = "hi"),
            ).isFailure,
        )
        assertTrue(
            OutboxValidator.validatePrompt(
                SendPromptRequest(
                    clientMsgId = "uuid-1",
                    text = "hi",
                    attachments = List(5) {
                        AttachmentPayload("f$it.png", "image/png", "YWJj")
                    },
                ),
            ).isFailure,
        )
        val huge = "A".repeat(7_000_001)
        assertTrue(
            OutboxValidator.validatePrompt(
                SendPromptRequest(
                    clientMsgId = "uuid-2",
                    text = "hi",
                    attachments = listOf(
                        AttachmentPayload("a.bin", "application/octet-stream", huge),
                        AttachmentPayload("b.bin", "application/octet-stream", huge),
                    ),
                ),
            ).isFailure,
        )
        assertTrue(
            OutboxValidator.validatePrompt(
                SendPromptRequest(clientMsgId = "uuid-3", text = "ship it"),
            ).isSuccess,
        )

        val coalescer = FrameCoalescer()
        val store = ReplicaStore(coalescer = coalescer)
        val s1 = sampleSummary("s1", phase = SessionPhase.WORKING)
        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 1L,
                snapshotSeq = 1L,
                summary = s1,
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
        )
        coalescer.drainPatch() // clear initial hydration patch

        for (seq in 2L..25L) {
            store.applyEnvelope(
                HubEnvelope(
                    hubEpoch = 1L,
                    seq = seq,
                    payload = HubPayload.TurnDelta("s1", "m-burst", "x"),
                ),
            )
        }
        val drained = coalescer.drainPatch()
        assertNotNull(drained)
        assertEquals(setOf(SessionId("s1")), drained!!.second.dirtySessions)
        assertEquals(setOf("m-burst"), drained.second.dirtyMessages)
        assertEquals(24, drained.first.activeDetail!!.messages.single().text.length)
        assertNull(coalescer.drainPatch())
    }

    @Test
    fun prependOlderPageDeduplicatesAndPreservesChronology() {
        val store = ReplicaStore()
        val s1 = sampleSummary("s1", phase = SessionPhase.IDLE)
        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 5L,
                snapshotSeq = 10L,
                summary = s1,
                messages = listOf(
                    ChatMessage("m-2", MessageRole.USER, "second", createdAtMs = 200L),
                    ChatMessage("m-3", MessageRole.ASSISTANT, "third", createdAtMs = 300L),
                ),
                btwTabs = emptyList(),
                hasOlder = true,
                totalMessages = 3,
            ),
        )
        val added = store.prependOlderPage(
            SessionDetailEnvelope(
                hubEpoch = 5L,
                snapshotSeq = 10L,
                summary = s1,
                messages = listOf(
                    ChatMessage("m-1", MessageRole.USER, "first", createdAtMs = 100L),
                    ChatMessage("m-2", MessageRole.USER, "second-dup", createdAtMs = 200L),
                ),
                btwTabs = emptyList(),
                hasOlder = false,
                totalMessages = 3,
            ),
        )
        assertEquals(1, added)
        val msgs = store.current().activeDetail!!.messages
        assertEquals(listOf("m-1", "m-2", "m-3"), msgs.map { it.id })
        assertEquals("second", msgs[1].text)
        assertFalse(store.current().activeDetail!!.hasOlder)
    }

    @Test
    fun resolveToastLocalRemovesActiveToastAndMarksInboxResolved() {
        val warn = ToastRecord(
            id = "t-warn",
            severity = ToastSeverity.WARNING,
            title = "Reopened fresh ACP session (saved state diverged)",
            body = "Saved session replayed 1 user turns; expected 2",
            createdAtMs = 10L,
            updatedAtMs = 10L,
            resolved = false,
        )
        val other = ToastRecord(
            id = "t-other",
            severity = ToastSeverity.INFO,
            title = "Other notice",
            body = "Keep active",
            createdAtMs = 11L,
            updatedAtMs = 11L,
            resolved = false,
        )
        val coalescer = FrameCoalescer()
        val store = ReplicaStore(
            initial = ReplicaSnapshot(
                hubEpoch = 1L,
                lastSeq = 1L,
                activeToasts = listOf(warn, other),
                toastInbox = listOf(warn, other),
            ),
            coalescer = coalescer,
        )

        store.resolveToastLocal("t-warn")
        assertEquals(listOf("t-other"), store.current().activeToasts.map { it.id })
        assertTrue(store.current().toastInbox.first { it.id == "t-warn" }.resolved)
        assertFalse(store.current().toastInbox.first { it.id == "t-other" }.resolved)
        assertNotNull(coalescer.drainPatch())

        // Repeating or unknown ID is a safe no-op
        store.resolveToastLocal("t-warn")
        store.resolveToastLocal("missing-id")
        assertEquals(listOf("t-other"), store.current().activeToasts.map { it.id })
        assertNull(coalescer.drainPatch())
    }

    @Test
    fun updateBtwTabsIfUnchangedRejectsStaleHttpResponseAfterSseDelta() {
        val s1 = sampleSummary("s1", phase = SessionPhase.IDLE)
        val tabA = BtwTab(id = "tabA", index = 2, modelName = "gemini", messages = emptyList(), working = true)
        val tabB = BtwTab(id = "tabB", index = 3, modelName = "gemini", messages = emptyList(), working = false)
        val store = ReplicaStore()
        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 1L,
                snapshotSeq = 5L,
                summary = s1,
                messages = emptyList(),
                btwTabs = listOf(tabA, tabB),
                activeBtwTab = "tabA",
            ),
        )
        val versionBeforeHttp = store.btwStateVersion()

        // SSE delivers assistant delta + done + tab switch before stale HTTP response returns
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 1L,
                seq = 6L,
                payload = HubPayload.BtwDelta(
                    sessionId = "s1",
                    tabId = "tabA",
                    messageId = "b-msg-1",
                    textDelta = "Hello",
                    done = true,
                ),
            ),
        )
        assertFalse(
            store.updateBtwTabsIfUnchanged(
                sessionId = s1.id,
                tabs = listOf(tabA.copy(working = true), tabB),
                activeTab = "tabA",
                expectedBtwVersion = versionBeforeHttp,
            ),
        )
        val afterA = store.current().activeDetail!!.btwTabs.first { it.id == "tabA" }
        assertFalse(afterA.working)
        assertEquals("Hello", afterA.messages.single().text)

        // Fresh version applies cleanly
        val currentVersion = store.btwStateVersion()
        assertTrue(
            store.updateBtwTabsIfUnchanged(
                sessionId = s1.id,
                tabs = listOf(afterA, tabB),
                activeTab = "tabB",
                expectedBtwVersion = currentVersion,
            ),
        )
        assertEquals("tabB", store.current().activeDetail!!.activeBtwTab)
    }

    @Test
    fun updateSummaryDropsStaleRevisionsAndAppliesEqualOrNewerRevisions() {
        val store = ReplicaStore()
        val s1 = SessionSummaryLite(id = SessionId("s1"), rev = 5L, title = "Rev 5")
        store.updateSummary(s1)
        assertEquals("Rev 5", store.current().sessions[s1.id]?.title)

        store.updateSummary(s1.copy(rev = 4L, title = "Stale rev 4"))
        assertEquals("Rev 5", store.current().sessions[s1.id]?.title)
        assertEquals(5L, store.current().sessions[s1.id]?.rev)

        store.updateSummary(s1.copy(rev = 5L, title = "Equal rev 5"))
        assertEquals("Equal rev 5", store.current().sessions[s1.id]?.title)

        store.updateSummary(s1.copy(rev = 6L, title = "Newer rev 6"))
        assertEquals("Newer rev 6", store.current().sessions[s1.id]?.title)
        assertEquals(6L, store.current().sessions[s1.id]?.rev)
    }

    @Test
    fun finishHydrationPreservesNewerSessionSummaryRevAndReplaysBufferedEnvelopes() {
        val store = ReplicaStore()
        val staleSummary = SessionSummaryLite(
            id = SessionId("s1"),
            rev = 1L,
            title = "Stale rev 1",
            repoGroup = "gravityzilla",
            cwd = "/tmp/proj",
            lifecycle = LifecycleStateDto.Active(slotNumber = 1, parked = false),
            phase = SessionPhase.IDLE,
            unreadDone = false,
            lastCompletedTurnSeq = 1L,
            lastReadSeq = 1L,
        )
        val baseBoot = AgyWireJson.decodeFromString(BootstrapResponse.serializer(), readFixture("bootstrap.json"))
        store.applyBootstrap(
            baseBoot.copy(
                hubEpoch = 10L,
                snapshotSeq = 2L,
                sessions = listOf(staleSummary),
            ),
        )
        store.beginHydration(SessionId("s1"))

        val newerSummary = staleSummary.copy(
            rev = 2L,
            title = "Post-restart",
            unreadDone = true,
            lastCompletedTurnSeq = 3L,
            lastReadSeq = 1L,
        )
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 10L,
                seq = 3L,
                payload = HubPayload.SessionUpsert(newerSummary),
            ),
        )
        // Re-entering hydration with resetBuffer = false must preserve already-buffered envelopes
        store.beginHydration(SessionId("s1"), resetBuffer = false)
        assertEquals(2L, store.current().sessions[SessionId("s1")]?.rev)

        val applied = store.finishHydration(
            envelope = SessionDetailEnvelope(
                hubEpoch = 10L,
                snapshotSeq = 2L,
                summary = staleSummary,
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
            headerCursor = "10:2",
        )
        assertTrue(applied)
        assertEquals(2L, store.current().sessions[SessionId("s1")]?.rev)
        assertEquals("Post-restart", store.current().sessions[SessionId("s1")]?.title)
        assertTrue(store.current().sessions[SessionId("s1")]?.unreadDone == true)
        assertEquals(2L, store.current().activeDetail?.summary?.rev)
        assertEquals("Post-restart", store.current().activeDetail?.summary?.title)

        val cmd = store.computeMarkReadIfForeground(
            isAppForeground = true,
            viewedSessionId = SessionId("s1"),
        )
        assertNotNull(cmd)
        assertEquals(3L, cmd!!.upToSeq)

        // Also test when a newer rev=4 summary is already in cur.sessions WITHOUT a matching newer buffered envelope
        store.updateSummary(newerSummary.copy(rev = 4L, title = "Already rev 4"))
        store.beginHydration(SessionId("s1"))
        val applied2 = store.finishHydration(
            envelope = SessionDetailEnvelope(
                hubEpoch = 10L,
                snapshotSeq = 3L,
                summary = newerSummary.copy(rev = 3L, title = "Stale hydration rev 3", unreadDone = false),
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
            headerCursor = "10:3",
        )
        assertTrue(applied2)
        assertEquals(4L, store.current().sessions[SessionId("s1")]?.rev)
        assertEquals("Already rev 4", store.current().sessions[SessionId("s1")]?.title)
        assertEquals(4L, store.current().activeDetail?.summary?.rev)
    }

    @Test
    fun marginUpdatedMovesIdleSessionBetweenIdleAndNeedsDecision() {
        val initialSummary = sampleSummary(
            id = "s-margin",
            phase = SessionPhase.IDLE,
            unreadDone = false,
            lastCompletedSeq = 5L,
            lastReadSeq = 5L,
        ).copy(bucket = TriageBucket.IDLE)
        val store = ReplicaStore()
        store.beginHydration(initialSummary.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 7L,
                snapshotSeq = 10L,
                summary = initialSummary,
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
            headerCursor = "7:10",
        )
        assertEquals(listOf(initialSummary.id), store.current().sessionsByTriageBucket()[TriageBucket.IDLE]?.map { it.id })

        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 7L,
                seq = 11L,
                payload = HubPayload.MarginUpdated(
                    sessionId = initialSummary.id,
                    margin = MarginSummary(outcome = MarginOutcome(kind = "needs_input", label = "Needs input")),
                ),
            ),
        )
        assertEquals(TriageBucket.NEEDS_DECISION, store.current().sessions[initialSummary.id]?.bucket)
        assertEquals(listOf(initialSummary.id), store.current().sessionsByTriageBucket()[TriageBucket.NEEDS_DECISION]?.map { it.id })

        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 7L,
                seq = 12L,
                payload = HubPayload.MarginUpdated(
                    sessionId = initialSummary.id,
                    margin = MarginSummary(outcome = MarginOutcome(kind = "blocked", label = "Blocked")),
                ),
            ),
        )
        assertEquals(TriageBucket.NEEDS_DECISION, store.current().sessions[initialSummary.id]?.bucket)
        assertEquals(listOf(initialSummary.id), store.current().sessionsByTriageBucket()[TriageBucket.NEEDS_DECISION]?.map { it.id })

        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 7L,
                seq = 13L,
                payload = HubPayload.MarginUpdated(
                    sessionId = initialSummary.id,
                    margin = MarginSummary(outcome = MarginOutcome(kind = "done", label = "Done")),
                ),
            ),
        )
        assertEquals(TriageBucket.IDLE, store.current().sessions[initialSummary.id]?.bucket)
        assertEquals(listOf(initialSummary.id), store.current().sessionsByTriageBucket()[TriageBucket.IDLE]?.map { it.id })
        assertTrue(store.current().sessionsByTriageBucket()[TriageBucket.NEEDS_DECISION].isNullOrEmpty())

        // Hydrating MarginUpdated path also refreshes stale bucket
        store.beginHydration(initialSummary.id)
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = 7L,
                seq = 14L,
                payload = HubPayload.MarginUpdated(
                    sessionId = initialSummary.id,
                    margin = MarginSummary(outcome = MarginOutcome(kind = "needs_input", label = "Needs input")),
                ),
            ),
        )
        assertEquals(TriageBucket.NEEDS_DECISION, store.current().sessions[initialSummary.id]?.bucket)
    }

    @Test
    fun optionADrawerBucketKeepsUnreadDoneInIdleAndReservesNeedsDecision() {
        val unreadDone = sampleSummary(id = "unread", slot = 1, phase = SessionPhase.IDLE, unreadDone = true)
            .copy(bucket = TriageBucket.NEEDS_DECISION)
        val waiting = sampleSummary(id = "wait", slot = 2, phase = SessionPhase.WAITING_INPUT)
        val failed = sampleSummary(id = "fail", slot = 3, phase = SessionPhase.FAILED)
        val withDialog = sampleSummary(id = "dlg", slot = 4, phase = SessionPhase.WAITING_INPUT).copy(
            hasPendingPrompt = true,
        )
        val withElicit = sampleSummary(id = "elicit", slot = 5, phase = SessionPhase.WAITING_INPUT).copy(
            hasPendingPrompt = true,
        )
        val unblocked = sampleSummary(id = "unblk", slot = 6, phase = SessionPhase.IDLE).copy(
            triage = TriageMeta(alert = TriageAlert.UnblockedBy(SessionId("dep-1"))),
        )
        val blockerFailed = sampleSummary(id = "blkfail", slot = 7, phase = SessionPhase.IDLE).copy(
            lifecycle = LifecycleStateDto.Active(slotNumber = 7, parked = true),
            triage = TriageMeta(alert = TriageAlert.BlockerFailed(SessionId("dep-2"))),
        )
        val needsInput = sampleSummary(id = "ni", slot = 8, phase = SessionPhase.IDLE).copy(
            marginPreview = MarginSummary(outcome = MarginOutcome(kind = "needs_input")).toPreview(),
        )
        val blocked = sampleSummary(id = "blk", slot = 9, phase = SessionPhase.IDLE).copy(
            marginPreview = MarginSummary(outcome = MarginOutcome(kind = "blocked")).toPreview(),
        )
        val parked = sampleSummary(id = "park", slot = 10, phase = SessionPhase.IDLE).copy(
            lifecycle = LifecycleStateDto.Active(slotNumber = 10, parked = true),
        )

        val snap = ReplicaSnapshot(
            sessions = listOf(unreadDone, waiting, failed, withDialog, withElicit, unblocked, blockerFailed, needsInput, blocked, parked)
                .associateBy { it.id },
            pendingDialogs = listOf(
                DialogRequest("d-1", "dlg", "t-1", "Allow?", "", listOf("Yes"), 1L),
                DialogRequest("d-1b", "dlg", "t-1b", "Allow second?", "", listOf("Yes"), 1L),
            ),
            pendingElicitations = listOf(
                ElicitationRequest("e-1", "elicit", "t-2", false, "Pick?", "", null, emptyList(), 2L),
            ),
        )
        val grouped = snap.sessionsByTriageBucket()
        assertEquals(listOf(SessionId("unread")), grouped[TriageBucket.IDLE]?.map { it.id })
        assertEquals(listOf(SessionId("park")), grouped[TriageBucket.PARKED]?.map { it.id })
        assertEquals(
            setOf("wait", "fail", "dlg", "elicit", "unblk", "blkfail", "ni", "blk"),
            grouped[TriageBucket.NEEDS_DECISION]?.map { it.id.value }?.toSet(),
        )

        val store = ReplicaStore(initial = snap)
        // Resolving 1 of 2 prompts on "dlg" must keep hasPendingPrompt and WAITING_INPUT
        store.resolveDialogLocal("d-1")
        assertEquals(true, store.current().sessions[SessionId("dlg")]?.hasPendingPrompt)
        assertEquals(SessionPhase.WAITING_INPUT, store.current().sessions[SessionId("dlg")]?.phase)
        assertTrue(store.current().sessionsByTriageBucket()[TriageBucket.NEEDS_DECISION]?.any { it.id == SessionId("dlg") } == true)

        // Resolving the final prompt clears hasPendingPrompt and resumes WORKING
        store.resolveDialogLocal("d-1b")
        store.resolveElicitationLocal("e-1")
        assertTrue(store.current().pendingDialogs.isEmpty())
        assertTrue(store.current().pendingElicitations.isEmpty())
        assertEquals(false, store.current().sessions[SessionId("dlg")]?.hasPendingPrompt)
        assertEquals(SessionPhase.WORKING, store.current().sessions[SessionId("dlg")]?.phase)
        assertEquals(false, store.current().sessions[SessionId("elicit")]?.hasPendingPrompt)
        assertEquals(SessionPhase.WORKING, store.current().sessions[SessionId("elicit")]?.phase)
        assertTrue(store.current().sessionsByTriageBucket()[TriageBucket.RUNNING]?.any { it.id == SessionId("dlg") } == true)
        assertTrue(store.current().sessionsByTriageBucket()[TriageBucket.RUNNING]?.any { it.id == SessionId("elicit") } == true)
    }

    @Test
    fun markReadReturnsNullWhenTranscriptNotVisible() {
        val store = ReplicaStore()
        val s1 = sampleSummary(
            id = "s1",
            phase = SessionPhase.IDLE,
            unreadDone = true,
            lastCompletedSeq = 30L,
            lastReadSeq = 20L,
        )
        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = 2L,
                snapshotSeq = 32L,
                summary = s1,
                messages = emptyList(),
                btwTabs = emptyList(),
            ),
            headerCursor = "2:32",
        )
        assertNull(
            store.computeMarkReadIfForeground(
                isAppForeground = true,
                viewedSessionId = SessionId("s1"),
                isTranscriptVisible = false,
            ),
        )
        val cmd = store.computeMarkReadIfForeground(
            isAppForeground = true,
            viewedSessionId = SessionId("s1"),
            isTranscriptVisible = true,
        )
        assertNotNull(cmd)
        assertEquals(32L, cmd!!.upToSeq)
    }

    @Test
    fun btwDeltaMergesPartialToolUpdatesSuppressesReadBodyAndCapturesHostHomeDir() {
        val boot = AgyWireJson.decodeFromString(BootstrapResponse.serializer(), readFixture("bootstrap.json"))
            .copy(hostHomeDir = "/home/tester")
        val s1 = sampleSummary("s1", phase = SessionPhase.IDLE)
        val tab = BtwTab(id = "tab-1", index = 1, modelName = "gemini", messages = emptyList(), working = true)
        val store = ReplicaStore()
        store.applyBootstrap(boot)
        assertEquals("/home/tester", store.current().hostHomeDir)

        store.beginHydration(s1.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = boot.hubEpoch,
                snapshotSeq = boot.snapshotSeq + 1L,
                summary = s1,
                messages = emptyList(),
                btwTabs = listOf(tab),
                activeBtwTab = "tab-1",
            ),
            headerCursor = "${boot.hubEpoch}:${boot.snapshotSeq + 1L}",
        )

        // Fresh empty tool call receives fallback labels.
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = boot.hubEpoch,
                seq = boot.snapshotSeq + 2L,
                payload = HubPayload.BtwDelta(
                    sessionId = "s1",
                    tabId = "tab-1",
                    messageId = "b-1",
                    toolCall = ToolCallView(id = "tc-empty", status = "running"),
                ),
            ),
        )
        val emptyTc = store.current().activeDetail!!.btwTabs.single().messages.single().toolCalls.single()
        assertEquals("run", emptyTc.kind)
        assertEquals("Ran", emptyTc.verbDone)
        assertEquals("Running", emptyTc.verbActive)
        assertEquals("·", emptyTc.badgeGlyph)
        assertEquals("cmd", emptyTc.badgeRole)

        // Initial read metadata followed by status-only completion patch with leaked rawOutput.
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = boot.hubEpoch,
                seq = boot.snapshotSeq + 3L,
                payload = HubPayload.BtwDelta(
                    sessionId = "s1",
                    tabId = "tab-1",
                    messageId = "b-1",
                    toolCall = ToolCallView(
                        id = "tc-read",
                        kind = "read",
                        verbDone = "Read",
                        verbActive = "Reading",
                        badgeGlyph = "KT",
                        badgeRole = "kotlin",
                        target = "/repo/Main.kt",
                        lineRange = "L10-50",
                        status = "running",
                    ),
                ),
            ),
        )
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = boot.hubEpoch,
                seq = boot.snapshotSeq + 4L,
                payload = HubPayload.BtwDelta(
                    sessionId = "s1",
                    tabId = "tab-1",
                    messageId = "b-1",
                    toolCall = ToolCallView(
                        id = "tc-read",
                        status = "completed",
                        rawOutput = "SECRET_BODY",
                    ),
                ),
            ),
        )
        store.applyEnvelope(
            HubEnvelope(
                hubEpoch = boot.hubEpoch,
                seq = boot.snapshotSeq + 5L,
                payload = HubPayload.BtwDelta(
                    sessionId = "s1",
                    tabId = "tab-1",
                    messageId = "b-1",
                    toolCall = ToolCallView(
                        id = "tc-read",
                        kind = "execute",
                        verbDone = "Ran",
                        verbActive = "Running",
                        badgeGlyph = "·",
                        badgeRole = "cmd",
                        status = "completed",
                    ),
                ),
            ),
        )
        val mergedRead = store.current().activeDetail!!.btwTabs.single().messages.single().toolCalls[1]
        assertEquals("read", mergedRead.kind)
        assertEquals("Read", mergedRead.verbDone)
        assertEquals("KT", mergedRead.badgeGlyph)
        assertEquals("/repo/Main.kt", mergedRead.target)
        assertEquals("L10-50", mergedRead.lineRange)
        assertEquals("completed", mergedRead.status)
        assertNull(mergedRead.rawOutput)

        // Failed read patch preserves errorPreview and rawOutput.
        val failedRead = mergedRead.mergeUpdate(
            ToolCallView(
                id = "tc-read",
                kind = "run",
                status = "failed",
                errorPreview = "missing file",
                rawOutput = "ENOENT details",
            ),
        )
        assertEquals("read", failedRead.kind)
        assertEquals("/repo/Main.kt", failedRead.target)
        assertEquals("L10-50", failedRead.lineRange)
        assertEquals("failed", failedRead.status)
        assertEquals("missing file", failedRead.errorPreview)
        assertEquals("ENOENT details", failedRead.rawOutput)
    }

    @Test
    fun turnDurationLatchesOnHostSettlementRespectsWaitingInputAndPrunes() {
        val boot = AgyWireJson.decodeFromString(BootstrapResponse.serializer(), readFixture("bootstrap.json"))
        val store = ReplicaStore()
        store.applyBootstrap(boot)

        val s1Working = sampleSummary("s1", phase = SessionPhase.WORKING).copy(
            rev = 1L,
            startedWorkAtMs = 10_000L,
            updatedAtMs = 10_000L,
        )
        val m1 = ChatMessage(
            id = "m-1",
            role = MessageRole.ASSISTANT,
            text = "",
            createdAtMs = 10_000L,
        )
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 1L, HubPayload.SessionUpsert(s1Working)),
        )
        store.beginHydration(s1Working.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = boot.hubEpoch,
                snapshotSeq = boot.snapshotSeq + 1L,
                summary = s1Working,
                messages = listOf(m1),
                btwTabs = emptyList(),
            ),
            headerCursor = "${boot.hubEpoch}:${boot.snapshotSeq + 1L}",
        )

        // WAITING_INPUT must not finalize turn duration prematurely.
        val s1Waiting = s1Working.copy(
            rev = 2L,
            phase = SessionPhase.WAITING_INPUT,
            updatedAtMs = 15_000L,
        )
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 2L, HubPayload.SessionUpsert(s1Waiting)),
        )
        assertNull(store.current().turnDurationMsFor(s1Working.id, m1))

        // Restore WORKING then settle to IDLE; duration must latch on host timestamps.
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 3L, HubPayload.SessionUpsert(s1Working.copy(rev = 3L, updatedAtMs = 16_000L))),
        )
        val s1Idle = s1Working.copy(
            rev = 4L,
            phase = SessionPhase.IDLE,
            startedWorkAtMs = null,
            updatedAtMs = 24_500L,
        )
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 4L, HubPayload.SessionUpsert(s1Idle)),
        )
        assertEquals(14_500L, store.current().turnDurationMsFor(s1Working.id, m1))

        // Background session settling before hydration resolves duration during finishHydration.
        val s2Working = sampleSummary("s2", slot = 2, phase = SessionPhase.WORKING).copy(
            rev = 1L,
            startedWorkAtMs = 50_000L,
            updatedAtMs = 50_000L,
        )
        val s2Idle = s2Working.copy(
            rev = 2L,
            phase = SessionPhase.IDLE,
            startedWorkAtMs = null,
            updatedAtMs = 62_300L,
        )
        val m2 = ChatMessage(
            id = "m-2",
            role = MessageRole.ASSISTANT,
            text = "Done.",
            createdAtMs = 50_500L,
        )
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 5L, HubPayload.SessionUpsert(s2Working)),
        )
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 6L, HubPayload.SessionUpsert(s2Idle)),
        )
        store.beginHydration(s2Idle.id)
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = boot.hubEpoch,
                snapshotSeq = boot.snapshotSeq + 6L,
                summary = s2Idle,
                messages = listOf(m2),
                btwTabs = emptyList(),
            ),
            headerCursor = "${boot.hubEpoch}:${boot.snapshotSeq + 6L}",
        )
        assertEquals(12_300L, store.current().turnDurationMsFor(s2Idle.id, m2))
        assertTrue("${s2Idle.id.value}:m-2" in store.current().turnDurationsMs)

        // SessionRemoved prunes both exact and recent duration maps for removed session only.
        store.applyEnvelope(
            HubEnvelope(boot.hubEpoch, boot.snapshotSeq + 7L, HubPayload.SessionRemoved(s2Idle.id.value)),
        )
        assertFalse("${s2Idle.id.value}:m-2" in store.current().turnDurationsMs)
        assertFalse(s2Idle.id in store.current().recentSessionTurnDurationsMs)
        assertEquals(14_500L, store.current().turnDurationMsFor(s1Working.id, m1))

        // Same-epoch bootstrap preserves live sessions' durations; epoch bump clears all.
        store.applyBootstrap(boot.copy(sessions = listOf(s1Idle)))
        assertEquals(14_500L, store.current().turnDurationMsFor(s1Working.id, m1))

        store.applyBootstrap(boot.copy(hubEpoch = boot.hubEpoch + 1L, sessions = listOf(s1Idle)))
        assertNull(store.current().turnDurationMsFor(s1Working.id, m1))
        assertTrue(store.current().turnDurationsMs.isEmpty())
        assertTrue(store.current().recentSessionTurnDurationsMs.isEmpty())

        // WAITING_INPUT -> IDLE direct settlement records duration; Turn 2 start clears stale recent duration.
        val nextEpoch = boot.hubEpoch + 1L
        val baseSeq = boot.snapshotSeq
        val s3Working = sampleSummary("s3", slot = 3, phase = SessionPhase.WORKING).copy(
            rev = 1L,
            startedWorkAtMs = 100_000L,
            updatedAtMs = 100_000L,
        )
        store.applyEnvelope(HubEnvelope(nextEpoch, baseSeq + 1L, HubPayload.SessionUpsert(s3Working)))
        store.applyEnvelope(
            HubEnvelope(
                nextEpoch,
                baseSeq + 2L,
                HubPayload.SessionUpsert(s3Working.copy(rev = 2L, phase = SessionPhase.WAITING_INPUT, updatedAtMs = 103_000L)),
            ),
        )
        store.applyEnvelope(
            HubEnvelope(
                nextEpoch,
                baseSeq + 3L,
                HubPayload.SessionUpsert(s3Working.copy(rev = 3L, phase = SessionPhase.ABORTED, startedWorkAtMs = null, updatedAtMs = 109_500L)),
            ),
        )
        val m3 = ChatMessage(id = "m-3", role = MessageRole.ASSISTANT, text = "", createdAtMs = 100_000L)
        assertEquals(9_500L, store.current().turnDurationMsFor(s3Working.id, m3))

        // Starting Turn 2 clears Turn 1's recent duration so it cannot leak onto Turn 2 within 2s.
        val s3Turn2Working = s3Working.copy(rev = 4L, phase = SessionPhase.WORKING, startedWorkAtMs = 101_000L, updatedAtMs = 101_000L)
        store.applyEnvelope(HubEnvelope(nextEpoch, baseSeq + 4L, HubPayload.SessionUpsert(s3Turn2Working)))
        assertNull(store.current().turnDurationMsFor(s3Working.id, m3))

        // Same-epoch applyBootstrap latches duration for sessions settling offline and prunes missing sessions.
        val sOffline = sampleSummary("s-off", slot = 4, phase = SessionPhase.WORKING).copy(
            rev = 1L,
            startedWorkAtMs = 200_000L,
            updatedAtMs = 200_000L,
        )
        store.updateSummary(sOffline)
        val sOfflineIdle = sOffline.copy(rev = 2L, phase = SessionPhase.IDLE, startedWorkAtMs = null, updatedAtMs = 211_000L)
        store.applyBootstrap(boot.copy(hubEpoch = nextEpoch, snapshotSeq = baseSeq + 10L, sessions = listOf(sOfflineIdle)))
        val mOffline = ChatMessage(id = "m-off", role = MessageRole.ASSISTANT, text = "ok", createdAtMs = 200_000L)
        assertEquals(11_000L, store.current().turnDurationMsFor(sOffline.id, mOffline))
        assertFalse(s3Working.id in store.current().recentSessionTurnDurationsMs)

        // finishHydration replays queued SessionUpsert transitions against envelope.summary (even after >2s cold-start).
        val s4Working = sampleSummary("s4", slot = 5, phase = SessionPhase.WORKING).copy(
            rev = 2L,
            startedWorkAtMs = 300_000L,
            updatedAtMs = 300_000L,
        )
        val m4 = ChatMessage(id = "m-4", role = MessageRole.ASSISTANT, text = "hi", createdAtMs = 297_000L)
        store.applyEnvelope(HubEnvelope(nextEpoch, baseSeq + 11L, HubPayload.SessionUpsert(s4Working)))
        store.beginHydration(s4Working.id)
        store.applyEnvelope(
            HubEnvelope(
                nextEpoch,
                baseSeq + 12L,
                HubPayload.SessionUpsert(s4Working.copy(rev = 3L, phase = SessionPhase.IDLE, startedWorkAtMs = null, updatedAtMs = 312_000L)),
            ),
        )
        store.finishHydration(
            SessionDetailEnvelope(
                hubEpoch = nextEpoch,
                snapshotSeq = baseSeq + 11L,
                summary = s4Working,
                messages = listOf(m4),
                btwTabs = emptyList(),
            ),
            headerCursor = "$nextEpoch:${baseSeq + 11L}",
        )
        assertEquals(12_000L, store.current().turnDurationsMs["${s4Working.id.value}:m-4"])
        assertFalse(s4Working.id in store.current().recentSessionTurnDurationsMs)

        // MessageAppended overwrites TurnDelta's phone-clock createdAtMs with host timestamp.
        store.applyEnvelope(
            HubEnvelope(
                nextEpoch,
                baseSeq + 13L,
                HubPayload.TurnDelta(sessionId = s4Working.id.value, messageId = "m-host", textDelta = "hel"),
            ),
            nowMs = 999_999L,
        )
        store.applyEnvelope(
            HubEnvelope(
                nextEpoch,
                baseSeq + 14L,
                HubPayload.MessageAppended(
                    sessionId = s4Working.id.value,
                    message = ChatMessage(id = "m-host", role = MessageRole.ASSISTANT, text = "hello", createdAtMs = 400_000L),
                ),
            ),
        )
        assertEquals(400_000L, store.current().activeDetail!!.messages.last().createdAtMs)

        // LRU cap evicts oldest entries past 256.
        for (i in 0 until 260) {
            val sid = "cap-$i"
            val w = sampleSummary(sid, slot = 10, phase = SessionPhase.WORKING).copy(rev = 1L, startedWorkAtMs = 1_000L, updatedAtMs = 1_000L)
            val d = w.copy(rev = 2L, phase = SessionPhase.IDLE, startedWorkAtMs = null, updatedAtMs = 2_000L + i)
            store.updateSummary(w)
            store.updateSummary(d)
        }
        assertEquals(256, store.current().recentSessionTurnDurationsMs.size)
        assertFalse(SessionId("cap-0") in store.current().recentSessionTurnDurationsMs)
        assertTrue(SessionId("cap-259") in store.current().recentSessionTurnDurationsMs)
    }
}

