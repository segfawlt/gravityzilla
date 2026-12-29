package io.github.segfawlt.gravityzilla.app

import io.github.segfawlt.gravityzilla.app.ui.ContextRingTint
import io.github.segfawlt.gravityzilla.app.ui.OpenCodeScreenProjector
import io.github.segfawlt.gravityzilla.app.ui.TranscriptEntry
import io.github.segfawlt.gravityzilla.replica.ReplicaSnapshot
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitField
import io.github.segfawlt.gravityzilla.wire.ElicitFieldKind
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import io.github.segfawlt.gravityzilla.wire.ToolCallView
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OpenCodeProjectionTest {

    @Test
    fun needsDecisionMapsToCatchUpStackWithReason() {
        val s1 = SessionSummaryLite(
            id = SessionId("s-perm"),
            rev = 1L,
            title = "Deploy check",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.WAITING_INPUT,
            hasPendingPrompt = true,
        )
        val s2 = SessionSummaryLite(
            id = SessionId("s-fail"),
            rev = 1L,
            title = "Broken build",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.FAILED,
        )
        val dialog = DialogRequest(
            requestId = "d-1",
            sessionId = "s-perm",
            toastId = "t-1",
            title = "Run shell?",
            prompt = "rm build cache",
            options = listOf("Allow", "Deny"),
            createdAtMs = 1L,
        )
        val state = AppUiState(
            replica = ReplicaSnapshot(
                sessions = mapOf(s1.id to s1, s2.id to s2),
                pendingDialogs = listOf(dialog),
            ),
        )

        val proj = OpenCodeScreenProjector.project(state)
        assertEquals(2, proj.drawer.needsDecision.size)
        assertEquals(2, proj.drawer.catchUpItems.size)
        assertTrue(proj.drawer.catchUpItems.any { it.reason == "Permission: Run shell?" })
        assertTrue(proj.drawer.catchUpItems.any { it.reason == "Run failed" })
    }

    @Test
    fun contextRingThresholdsMatchWarningAndDestructive() {
        fun tintFor(used: Long, max: Long): ContextRingTint {
            val s = SessionSummaryLite(
                id = SessionId("ctx"),
                rev = 1L,
                title = "Ctx",
                contextTokens = used,
                maxContextTokens = max,
            )
            return OpenCodeScreenProjector.project(
                AppUiState(viewedSessionId = s.id, replica = ReplicaSnapshot(sessions = mapOf(s.id to s))),
            ).header.contextTint
        }
        assertEquals(ContextRingTint.Normal, tintFor(79, 100))
        assertEquals(ContextRingTint.Warning, tintFor(80, 100))
        assertEquals(ContextRingTint.Warning, tintFor(94, 100))
        assertEquals(ContextRingTint.Destructive, tintFor(95, 100))
    }

    @Test
    fun unifiedDiffIsExtractedInToolRowAndCompactGroupsCompletedTools() {
        val diffTool = ToolCallView(
            id = "t-diff",
            kind = "edit",
            verbDone = "Edited",
            target = "Main.kt",
            status = "done",
            rawOutput = "@@ -1,2 +1,2 @@\n-val a = 1\n+val a = 2\n",
        )
        val row = OpenCodeScreenProjector.projectTool(diffTool)
        assertTrue(row.isDiff)
        assertTrue(row.diffLines.isNotEmpty())

        val s = SessionSummaryLite(id = SessionId("c"), rev = 1L, title = "Compact")
        val msg = ChatMessage(
            id = "m1",
            role = MessageRole.ASSISTANT,
            text = "",
            createdAtMs = 1L,
            toolCalls = listOf(
                ToolCallView(id = "a", verbDone = "Read", target = "A.kt", status = "done"),
                ToolCallView(id = "b", verbDone = "Read", target = "B.kt", status = "done"),
            ),
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = s,
                        messages = listOf(msg),
                        btwTabs = emptyList(),
                    ),
                ),
            ),
        )
        assertEquals(1, proj.transcript.entries.size)
        assertTrue(proj.transcript.entries.single() is TranscriptEntry.ToolGroup)
    }

    @Test
    fun sideQuestionMultiTabAndRequestDockProjectCorrectlyWithoutMargin() {
        val s = SessionSummaryLite(id = SessionId("s1"), rev = 1L, title = "Main")
        val tab1 = BtwTab(id = "b1", index = 0, modelName = "claude", messages = emptyList(), working = false)
        val tab2 = BtwTab(
            id = "b2",
            index = 1,
            modelName = "gemini",
            messages = listOf(ChatMessage(id = "u1", role = MessageRole.USER, text = "Why?", createdAtMs = 1L)),
            working = false,
        )
        val elicit = ElicitationRequest(
            requestId = "e1",
            sessionId = "s1",
            toastId = "t2",
            title = "Config",
            message = "Pick env",
            fields = listOf(
                ElicitField(name = "env", label = "Env", required = true, kind = ElicitFieldKind.EnumKind(listOf("dev", "prod"))),
            ),
            createdAtMs = 2L,
        )
        val toast = ToastRecord(
            id = "t3",
            severity = ToastSeverity.INFO,
            title = "Ready",
            body = "Build complete",
            createdAtMs = 3L,
            updatedAtMs = 3L,
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = s,
                        messages = emptyList(),
                        btwTabs = listOf(tab1, tab2),
                        activeBtwTab = "b2",
                        fullMargin = MarginSummary(topic = "ignored"),
                    ),
                    pendingElicitations = listOf(elicit),
                    activeToasts = listOf(toast),
                ),
            ),
        )
        assertEquals(2, proj.sideQuestions.tabs.size)
        assertEquals("b2", proj.sideQuestions.activeTabId)
        assertTrue(proj.sideQuestions.capabilities.canSwitchTab)
        assertTrue(proj.sideQuestions.capabilities.canPromote)
        assertFalse(proj.sideQuestions.capabilities.canInject)
        assertTrue(proj.requestDock.hasAny)
        assertEquals(1, proj.requestDock.pendingElicitations.size)
        assertEquals(1, proj.requestDock.activeToasts.size)
        val projectionFields = proj::class.java.declaredFields.map { it.name.lowercase() }
        assertFalse("Projection must not expose a Margin UI slice", projectionFields.any { it.contains("margin") })
    }

    @Test
    fun requestDockDeduplicatesDialogAndElicitationToastsAndHeaderTracksBtwWorking() {
        val s = SessionSummaryLite(id = SessionId("s1"), rev = 1L, title = "Main")
        val dlg = DialogRequest(
            requestId = "d1",
            sessionId = "s1",
            toastId = "t-dlg",
            title = "Approve command",
            prompt = "Run cargo test?",
            options = listOf("Allow", "Deny"),
            createdAtMs = 1L,
        )
        val elicit = ElicitationRequest(
            requestId = "e1",
            sessionId = "s1",
            toastId = "t-elic",
            title = "Select env",
            message = "Pick target",
            fields = emptyList(),
            createdAtMs = 2L,
        )
        val toastDlg = ToastRecord(
            id = "t-dlg",
            severity = ToastSeverity.ACTION_REQUIRED,
            title = "Approve command",
            body = "",
            createdAtMs = 1L,
            updatedAtMs = 1L,
        )
        val toastElic = ToastRecord(
            id = "t-elic",
            severity = ToastSeverity.ACTION_REQUIRED,
            title = "Select env",
            body = "",
            createdAtMs = 2L,
            updatedAtMs = 2L,
        )
        val toastResolved = ToastRecord(
            id = "t-resolved",
            severity = ToastSeverity.WARNING,
            title = "Already dismissed",
            body = "",
            createdAtMs = 4L,
            updatedAtMs = 4L,
            resolved = true,
        )
        val toastDialogKey = ToastRecord(
            id = "t-dlg-key",
            severity = ToastSeverity.ACTION_REQUIRED,
            title = "Keyed dialog",
            body = "",
            createdAtMs = 5L,
            updatedAtMs = 5L,
            dedupeKey = "dialog:d2",
        )
        val toastElicitKey = ToastRecord(
            id = "t-elic-key",
            severity = ToastSeverity.ACTION_REQUIRED,
            title = "Keyed elicit",
            body = "",
            createdAtMs = 6L,
            updatedAtMs = 6L,
            dedupeKey = "elicit:e2",
        )
        val toastDiverged = ToastRecord(
            id = "t-diverged",
            severity = ToastSeverity.WARNING,
            title = "Reopened fresh ACP session (saved state diverged)",
            body = "Saved replayed 1; expected 2",
            createdAtMs = 3L,
            updatedAtMs = 3L,
        )
        val workingBtw = BtwTab(
            id = "b-work",
            index = 2,
            modelName = "gemini",
            messages = emptyList(),
            working = true,
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = s,
                        messages = emptyList(),
                        btwTabs = listOf(workingBtw),
                        activeBtwTab = "b-work",
                    ),
                    pendingDialogs = listOf(dlg),
                    pendingElicitations = listOf(elicit),
                    activeToasts = listOf(toastDlg, toastElic, toastResolved, toastDialogKey, toastElicitKey, toastDiverged),
                ),
            ),
        )
        assertEquals(listOf("t-diverged"), proj.requestDock.activeToasts.map { it.id })
        assertEquals(1, proj.header.sideQuestionCount)
        assertTrue(proj.header.sideQuestionWorking)
    }
}
