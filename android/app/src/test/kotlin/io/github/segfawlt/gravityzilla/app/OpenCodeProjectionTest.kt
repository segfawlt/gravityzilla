package io.github.segfawlt.gravityzilla.app

import io.github.segfawlt.gravityzilla.app.ui.ContextRingTint
import io.github.segfawlt.gravityzilla.app.ui.OpenCodeScreenProjector
import io.github.segfawlt.gravityzilla.app.ui.QuotaBarTint
import io.github.segfawlt.gravityzilla.app.ui.SessionRowTone
import io.github.segfawlt.gravityzilla.app.ui.ToolGroupBucket
import io.github.segfawlt.gravityzilla.app.ui.TranscriptEntry
import io.github.segfawlt.gravityzilla.app.ui.TranscriptToolItem
import io.github.segfawlt.gravityzilla.replica.ReplicaSnapshot
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.ChatMessage
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitField
import io.github.segfawlt.gravityzilla.wire.ElicitFieldKind
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.MarginOutcome
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MessageRole
import io.github.segfawlt.gravityzilla.wire.QuotaBucket
import io.github.segfawlt.gravityzilla.wire.QuotaGroup
import io.github.segfawlt.gravityzilla.wire.QuotaSnapshot
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionPhase
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import io.github.segfawlt.gravityzilla.wire.ToolCallView
import io.github.segfawlt.gravityzilla.wire.TriageBucket
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OpenCodeProjectionTest {

    @Test
    fun needsDecisionReservesBucketForActionableStatesAndAssignsRowTones() {
        val sPerm = SessionSummaryLite(
            id = SessionId("s-perm"),
            rev = 1L,
            title = "Deploy check",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.WAITING_INPUT,
            hasPendingPrompt = true,
        )
        val sFail = SessionSummaryLite(
            id = SessionId("s-fail"),
            rev = 1L,
            title = "Broken build",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.FAILED,
        )
        val sNeedsInput = SessionSummaryLite(
            id = SessionId("s-ni"),
            rev = 1L,
            title = "Ask user",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.IDLE,
            marginPreview = MarginSummary(outcome = MarginOutcome(kind = "needs_input")).toPreview(),
        )
        val sBlocked = SessionSummaryLite(
            id = SessionId("s-blk"),
            rev = 1L,
            title = "Blocked run",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.IDLE,
            marginPreview = MarginSummary(outcome = MarginOutcome(kind = "blocked")).toPreview(),
        )
        val sElicit = SessionSummaryLite(
            id = SessionId("s-elicit"),
            rev = 1L,
            title = "Question",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.IDLE,
        )
        val sUnreadDone = SessionSummaryLite(
            id = SessionId("s-done"),
            rev = 1L,
            title = "Finished",
            repoGroup = "gz",
            cwd = "/tmp/gz",
            phase = SessionPhase.IDLE,
            unreadDone = true,
            bucket = TriageBucket.NEEDS_DECISION,
            marginPreview = MarginSummary(outcome = MarginOutcome(kind = "done")).toPreview(),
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
        val elicit = ElicitationRequest(
            requestId = "e-1",
            sessionId = "s-elicit",
            toastId = "t-2",
            title = "Pick env",
            message = "",
            fields = emptyList(),
            createdAtMs = 2L,
        )
        val state = AppUiState(
            replica = ReplicaSnapshot(
                sessions = listOf(sPerm, sFail, sNeedsInput, sBlocked, sElicit, sUnreadDone).associateBy { it.id },
                pendingDialogs = listOf(dialog),
                pendingElicitations = listOf(elicit),
            ),
        )

        val proj = OpenCodeScreenProjector.project(state)
        val drawerFields = proj.drawer::class.java.declaredFields.map { it.name.lowercase() }
        assertFalse("Drawer must not expose catchUpItems", drawerFields.any { it.contains("catchup") })

        assertEquals(5, proj.drawer.needsDecision.size)
        val byId = proj.drawer.needsDecision.associateBy { it.id.value }
        assertEquals(SessionRowTone.Warning, byId.getValue("s-perm").tone)
        assertEquals("Approval", byId.getValue("s-perm").statusLabel)
        assertEquals(SessionRowTone.Destructive, byId.getValue("s-fail").tone)
        assertEquals("Failed", byId.getValue("s-fail").statusLabel)
        assertEquals(SessionRowTone.Warning, byId.getValue("s-ni").tone)
        assertEquals("Needs input", byId.getValue("s-ni").statusLabel)
        assertEquals(SessionRowTone.Destructive, byId.getValue("s-blk").tone)
        assertEquals("Blocked", byId.getValue("s-blk").statusLabel)
        assertEquals(SessionRowTone.Warning, byId.getValue("s-elicit").tone)
        assertEquals("Question", byId.getValue("s-elicit").statusLabel)

        assertEquals(1, proj.drawer.idle.size)
        assertEquals(SessionId("s-done"), proj.drawer.idle.single().id)
        assertEquals(SessionRowTone.UnreadDone, proj.drawer.idle.single().tone)
        assertEquals("New", proj.drawer.idle.single().statusLabel)
    }

    @Test
    fun requestDockScopesPromptsAndSessionToastsToViewedSession() {
        val s1 = SessionSummaryLite(id = SessionId("s1"), rev = 1L, title = "One")
        val s2 = SessionSummaryLite(id = SessionId("s2"), rev = 1L, title = "Two")
        val d1 = DialogRequest("d1", "s1", "td1", "Approve s1", "", listOf("Allow"), 1L)
        val d2 = DialogRequest("d2", "s2", "td2", "Approve s2", "", listOf("Allow"), 2L)
        val e1 = ElicitationRequest("e1", "s1", "te1", false, "Ask s1", "", null, emptyList(), 3L)
        val e2 = ElicitationRequest("e2", "s2", "te2", false, "Ask s2", "", null, emptyList(), 4L)
        val toastGlobal = ToastRecord("t-global", sessionId = null, severity = ToastSeverity.INFO, title = "Global", body = "", createdAtMs = 1L, updatedAtMs = 1L)
        val toastS1 = ToastRecord("t-s1", sessionId = "s1", severity = ToastSeverity.WARNING, title = "For s1", body = "", createdAtMs = 2L, updatedAtMs = 2L)
        val toastS2 = ToastRecord("t-s2", sessionId = "s2", severity = ToastSeverity.WARNING, title = "For s2", body = "", createdAtMs = 3L, updatedAtMs = 3L)
        val toastUndoS2 = ToastRecord("undo:tok1", dedupeKey = "undo:tok1", sessionId = "s2", severity = ToastSeverity.INFO, title = "Session archived", body = "Two", createdAtMs = 4L, updatedAtMs = 4L)

        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s1.id,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s1.id to s1, s2.id to s2),
                    pendingDialogs = listOf(d1, d2),
                    pendingElicitations = listOf(e1, e2),
                    activeToasts = listOf(toastGlobal, toastS1, toastS2, toastUndoS2),
                ),
            ),
        )
        assertEquals(listOf("d1"), proj.requestDock.pendingDialogs.map { it.requestId })
        assertEquals(listOf("e1"), proj.requestDock.pendingElicitations.map { it.requestId })
        assertEquals(listOf("t-global", "t-s1", "undo:tok1"), proj.requestDock.activeToasts.map { it.id })
        assertEquals(1, proj.drawer.needsDecisionBadgeCount)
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
        assertFalse(row.defaultExpanded)

        val s = SessionSummaryLite(id = SessionId("c"), rev = 1L, title = "Compact", cwd = "/tmp/repo")
        val msg = ChatMessage(
            id = "m1",
            role = MessageRole.ASSISTANT,
            text = "All updated.",
            thought = "## Checking files\nLet me inspect the code.",
            createdAtMs = 1L,
            toolCalls = listOf(
                ToolCallView(
                    id = "r1",
                    kind = "read",
                    verbDone = "Analyzed",
                    target = "/tmp/repo/a.rs",
                    lineRange = "#L1-40",
                    status = "completed",
                    rawOutput = "SECRET_BODY",
                ),
                ToolCallView(id = "r2", kind = "read", verbDone = "Read", target = "/tmp/repo/b.rs", status = "completed"),
                ToolCallView(id = "r3", kind = "read", verbDone = "Read", target = "/home/tester/c.rs", status = "completed"),
                ToolCallView(id = "g1", kind = "search", verbDone = "Searched", target = "ToolCallView", status = "completed"),
                ToolCallView(id = "g2", kind = "search", verbDone = "Searched", target = "details_hitboxes", status = "completed"),
                ToolCallView(
                    id = "e1",
                    kind = "edit",
                    verbDone = "Edited",
                    target = "/tmp/repo/src/a.rs",
                    added = 3,
                    removed = 1,
                    status = "completed",
                    rawOutput = "- old_line\n+ new_line",
                ),
                ToolCallView(
                    id = "e2",
                    kind = "edit",
                    verbDone = "Edited",
                    target = "/tmp/repo/src/b.rs",
                    added = 2,
                    removed = 4,
                    status = "completed",
                    rawOutput = "- bye\n+ hello",
                ),
            ),
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    hostHomeDir = "/home/tester",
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
        val assistant = proj.transcript.entries.single() as TranscriptEntry.AssistantMessage
        assertEquals("Checking files", assistant.thoughtSummary)
        assertEquals(2, assistant.toolItems.size)

        val explore = assistant.toolItems[0] as TranscriptToolItem.Group
        assertEquals(ToolGroupBucket.Explore, explore.bucket)
        assertEquals("Read 3 files, searched 2 patterns", explore.summary)
        assertEquals("(a.rs, b.rs, c.rs, +2)", explore.preview)
        assertEquals("Read a.rs#L1-40", explore.tools[0].displayTitle)
        assertFalse(explore.tools[0].displayTitle.contains("##L"))
        assertEquals("~/c.rs", explore.tools[2].compactTarget)
        assertEquals(null, explore.tools[0].outputPreview)
        assertFalse(explore.tools[0].hasPayload)

        val edit = assistant.toolItems[1] as TranscriptToolItem.Group
        assertEquals(ToolGroupBucket.Edit, edit.bucket)
        assertEquals("Edited 2 files", edit.summary)
        assertEquals("(a.rs, b.rs)", edit.preview)
        assertEquals(5, edit.totalAdded)
        assertEquals(5, edit.totalRemoved)
        assertTrue(edit.tools[0].isDiff)
        assertFalse(edit.tools[0].defaultExpanded)
    }

    @Test
    fun failedReadSplitsGroupRunningShowsActiveTargetAndExpandedKeepsSingles() {
        val s = SessionSummaryLite(id = SessionId("f"), rev = 1L, title = "Fail", cwd = "/tmp/repo")
        val msg = ChatMessage(
            id = "m-fail",
            role = MessageRole.ASSISTANT,
            text = "",
            createdAtMs = 1L,
            toolCalls = listOf(
                ToolCallView(id = "r1", kind = "read", verbDone = "Read", target = "/tmp/repo/a.rs", status = "completed", rawOutput = "SECRET_BODY"),
                ToolCallView(id = "r2", kind = "read", verbDone = "Read", target = "/tmp/repo/b.rs", status = "completed"),
                ToolCallView(id = "r3", kind = "read", verbDone = "Read", target = "/tmp/repo/missing.rs", status = "failed", errorPreview = "file does not exist"),
                ToolCallView(id = "r4", kind = "read", verbDone = "Read", target = "/tmp/repo/c.rs", status = "completed"),
                ToolCallView(id = "e1", kind = "edit", verbDone = "Edited", target = "/tmp/repo/d.rs", status = "completed", rawOutput = "- a\n+ b"),
            ),
        )
        val compactProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(msg), emptyList()),
                ),
            ),
        )
        val items = (compactProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).toolItems
        assertEquals(4, items.size)
        val leadGroup = items[0] as TranscriptToolItem.Group
        assertEquals("Read 2 files", leadGroup.summary)
        assertFalse(leadGroup.tools[0].hasPayload)

        val failedSingle = (items[1] as TranscriptToolItem.Single).tool
        assertTrue(failedSingle.isFailed)
        assertTrue(failedSingle.defaultExpanded)
        assertEquals("file does not exist", failedSingle.outputPreview)

        assertTrue(items[2] is TranscriptToolItem.Single)
        assertTrue(items[3] is TranscriptToolItem.Single)

        // Live streaming read group shows active tense and currently running target.
        val liveMsg = ChatMessage(
            id = "m-live",
            role = MessageRole.ASSISTANT,
            text = "",
            createdAtMs = 2L,
            toolCalls = listOf(
                ToolCallView(id = "l1", kind = "read", verbDone = "Read", verbActive = "Reading", target = "/tmp/repo/a.rs", status = "completed"),
                ToolCallView(id = "l2", kind = "read", verbDone = "Read", verbActive = "Reading", target = "/tmp/repo/b.rs", status = "running"),
            ),
        )
        val liveProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(liveMsg), emptyList()),
                ),
            ),
        )
        val liveGroup = (liveProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).toolItems.single() as TranscriptToolItem.Group
        assertTrue(liveGroup.isRunning)
        assertEquals("Reading 2 files", liveGroup.summary)
        assertEquals("(b.rs)", liveGroup.preview)

        // Expanded mode keeps tools ungrouped and auto-expands diffs.
        val expandedProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Expanded,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(msg), emptyList()),
                ),
            ),
        )
        val expandedItems = (expandedProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).toolItems
        assertEquals(5, expandedItems.size)
        assertTrue(expandedItems.all { it is TranscriptToolItem.Single })
        assertTrue((expandedItems[4] as TranscriptToolItem.Single).tool.defaultExpanded)
    }

    @Test
    fun commandDashOutputStaysTextLongOutputCapsSurrogateSafeAndEditCountsLargeDiffs() {
        val cmdDash = OpenCodeScreenProjector.projectTool(
            ToolCallView(
                id = "c1",
                kind = "execute",
                verbDone = "Ran",
                target = "ls -la",
                status = "completed",
                rawOutput = "-rw-r--r-- 1 u u 10 a.kt\n+not-a-diff",
            ),
            verbosity = TranscriptVerbosity.Compact,
        )
        assertFalse(cmdDash.isDiff)
        assertTrue(cmdDash.diffLines.isEmpty())
        assertEquals("-rw-r--r-- 1 u u 10 a.kt\n+not-a-diff", cmdDash.outputPreview)

        val giantEmoji = "a".repeat(3_998) + "🚀" + "b".repeat(200)
        val capped = OpenCodeScreenProjector.projectTool(
            ToolCallView(id = "c2", kind = "execute", verbDone = "Ran", target = "dump", status = "completed", rawOutput = giantEmoji),
            verbosity = TranscriptVerbosity.Compact,
        )
        val preview = capped.outputPreview!!
        assertTrue(preview.length <= 4_000)
        assertTrue(preview.endsWith("…"))
        assertFalse(Character.isHighSurrogate(preview[preview.length - 2]))

        val largeDiff = (1..600).joinToString("\n") { "+line $it" }
        val diffRow = OpenCodeScreenProjector.projectTool(
            ToolCallView(id = "e-big", kind = "edit", verbDone = "Edited", target = "Big.kt", status = "completed", rawOutput = largeDiff),
            verbosity = TranscriptVerbosity.Compact,
        )
        assertTrue(diffRow.isDiff)
        assertEquals(24, diffRow.diffLines.size)
        assertEquals(576, diffRow.diffOverflowCount)

        // Single-file multi-edit and non-diff edit output stay accessible.
        val s = SessionSummaryLite(id = SessionId("g"), rev = 1L, title = "Edits", cwd = "/tmp/repo")
        val multiEditMsg = ChatMessage(
            id = "m-me",
            role = MessageRole.ASSISTANT,
            text = "",
            createdAtMs = 1L,
            toolCalls = listOf(
                ToolCallView(id = "e1", kind = "edit", verbDone = "Edited", target = "/tmp/repo/A.kt", status = "completed", rawOutput = "wrote 10 bytes"),
                ToolCallView(id = "e2", kind = "edit", verbDone = "Edited", target = "/tmp/repo/A.kt", status = "completed", rawOutput = "updated"),
                ToolCallView(id = "s1", kind = "subagent", verbDone = "Delegated", target = "Scout 1", status = "completed"),
                ToolCallView(id = "s2", kind = "subagent", verbDone = "Delegated", target = "Scout 2", status = "completed"),
            ),
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(multiEditMsg), emptyList()),
                ),
            ),
        )
        val items = (proj.transcript.entries.single() as TranscriptEntry.AssistantMessage).toolItems
        val editGroup = items[0] as TranscriptToolItem.Group
        assertEquals("Edited 1 file (2 edits)", editGroup.summary)
        assertEquals("wrote 10 bytes", editGroup.tools[0].outputPreview)
        val agentGroup = items[1] as TranscriptToolItem.Group
        assertEquals("Delegated 2 subagents", agentGroup.summary)
    }

    @Test
    fun singleLineTurnActivityCollapsesAlternatingToolsAndFormatsDurations() {
        assertEquals("0s", OpenCodeScreenProjector.formatTurnDuration(0L))
        assertEquals("9s", OpenCodeScreenProjector.formatTurnDuration(9_900L))
        assertEquals("1m", OpenCodeScreenProjector.formatTurnDuration(60_000L))
        assertEquals("1m 15s", OpenCodeScreenProjector.formatTurnDuration(75_000L))
        assertEquals("1h", OpenCodeScreenProjector.formatTurnDuration(3_600_000L))
        assertEquals("1h 1m", OpenCodeScreenProjector.formatTurnDuration(3_660_000L))

        val s = SessionSummaryLite(
            id = SessionId("t1"),
            rev = 1L,
            title = "Single line",
            cwd = "/tmp/repo",
            phase = SessionPhase.IDLE,
        )
        val alternatingTools = listOf(
            ToolCallView(id = "r1", kind = "read", verbDone = "Read", target = "/tmp/repo/1.kt", status = "completed"),
            ToolCallView(id = "c1", kind = "execute", verbDone = "Ran", target = "ls", status = "completed"),
            ToolCallView(id = "e1", kind = "edit", verbDone = "Edited", target = "/tmp/repo/1.kt", status = "completed"),
            ToolCallView(id = "r2", kind = "read", verbDone = "Read", target = "/tmp/repo/missing.kt", status = "failed", errorPreview = "ENOENT"),
            ToolCallView(id = "c2", kind = "execute", verbDone = "Ran", target = "pwd", status = "completed"),
            ToolCallView(id = "e2", kind = "edit", verbDone = "Edited", target = "/tmp/repo/2.kt", status = "completed"),
            ToolCallView(id = "r3", kind = "read", verbDone = "Read", target = "/tmp/repo/3.kt", status = "completed"),
            ToolCallView(id = "c3", kind = "execute", verbDone = "Ran", target = "whoami", status = "completed"),
            ToolCallView(id = "e3", kind = "edit", verbDone = "Edited", target = "/tmp/repo/3.kt", status = "completed"),
            ToolCallView(id = "r4", kind = "read", verbDone = "Read", target = "/tmp/repo/4.kt", status = "completed"),
        )
        val msg = ChatMessage(
            id = "m1",
            role = MessageRole.ASSISTANT,
            text = "All set.",
            thought = "Inspecting workspace",
            createdAtMs = 1_000L,
            toolCalls = alternatingTools,
        )

        val timedProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(msg), emptyList()),
                    turnDurationsMs = mapOf("t1:m1" to 14_200L),
                ),
            ),
        )
        val timedAssistant = timedProj.transcript.entries.single() as TranscriptEntry.AssistantMessage
        val timedActivity = timedAssistant.turnActivity!!
        assertFalse(timedActivity.isWorking)
        assertEquals(14_200L, timedActivity.durationMs)
        assertEquals("Worked 14s", timedActivity.formatHeaderLabel())
        assertEquals(10, timedActivity.totalToolCount)
        assertEquals(1, timedActivity.failedToolCount)
        assertEquals(" · 1 failed", timedActivity.failureSuffix)
        assertTrue(timedActivity.hasExpandableDetails)
        assertEquals(10, timedAssistant.toolItems.size)

        val coldProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(msg), emptyList()),
                ),
            ),
        )
        val coldActivity = (coldProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity!!
        assertEquals(null, coldActivity.durationMs)
        assertEquals("Worked · 10 tools", coldActivity.formatHeaderLabel())

        val workingSummary = s.copy(
            phase = SessionPhase.WORKING,
            startedWorkAtMs = 1_000L,
            updatedAtMs = 10_000L,
        )
        val workingProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to workingSummary),
                    activeDetail = SessionDetailEnvelope(1L, 1L, workingSummary, listOf(msg), emptyList()),
                ),
            ),
        )
        val workingActivity = (workingProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity!!
        assertTrue(workingActivity.isWorking)
        assertEquals(9_000L, workingActivity.initialElapsedMs)
        assertEquals("Working 9s", workingActivity.formatHeaderLabel())
        assertEquals(9_000L, workingProj.transcript.activeTurnInitialElapsedMs)

        val emptyPlaceholderMsg = ChatMessage(
            id = "m-empty",
            role = MessageRole.ASSISTANT,
            text = "",
            thought = null,
            createdAtMs = 5_000L,
            toolCalls = emptyList(),
        )
        val noStartWorking = s.copy(phase = SessionPhase.WORKING, startedWorkAtMs = null, updatedAtMs = 0L)
        val emptyProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to noStartWorking),
                    activeDetail = SessionDetailEnvelope(1L, 1L, noStartWorking, listOf(emptyPlaceholderMsg), emptyList()),
                ),
            ),
        )
        val emptyActivity = (emptyProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity!!
        assertTrue(emptyActivity.isWorking)
        assertEquals("Working 0s", emptyActivity.formatHeaderLabel())
        assertFalse(emptyActivity.hasExpandableDetails)

        val plainMsg = ChatMessage(id = "m-plain", role = MessageRole.ASSISTANT, text = "Done.", createdAtMs = 2_000L)
        val plainProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(plainMsg), emptyList()),
                ),
            ),
        )
        assertEquals(null, (plainProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity)

        val expandedProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Expanded,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(msg), emptyList()),
                ),
            ),
        )
        assertEquals(null, (expandedProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity)

        // Stale prior-turn fullMargin.elapsedMs must NOT poison a newly started turn.
        val staleMarginWorking = s.copy(phase = SessionPhase.WORKING, startedWorkAtMs = 201_500L, updatedAtMs = 200_000L)
        val staleMarginProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to staleMarginWorking),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = staleMarginWorking,
                        messages = listOf(
                            ChatMessage(id = "u-1", role = MessageRole.USER, text = "first", createdAtMs = 100_000L),
                            ChatMessage(id = "a-1", role = MessageRole.ASSISTANT, text = "done", createdAtMs = 100_000L),
                            ChatMessage(id = "u-2", role = MessageRole.USER, text = "second", createdAtMs = 200_000L),
                        ),
                        btwTabs = emptyList(),
                        fullMargin = MarginSummary(elapsedMs = 45_000L, lastStepAtMs = 100_000L),
                    ),
                ),
            ),
        )
        assertEquals(0L, staleMarginProj.transcript.activeTurnInitialElapsedMs)
        assertEquals("t1:u-2", staleMarginProj.transcript.activeTurnAnchorKey)

        // startedWorkAtMs == null with trailing UserMessage must not borrow older AssistantMessage createdAtMs.
        val nullStartWorking = s.copy(phase = SessionPhase.WORKING, startedWorkAtMs = null, updatedAtMs = 10_810_000L)
        val nullStartProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to nullStartWorking),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = nullStartWorking,
                        messages = listOf(
                            ChatMessage(id = "u-1", role = MessageRole.USER, text = "first", createdAtMs = 10_000L),
                            ChatMessage(id = "a-1", role = MessageRole.ASSISTANT, text = "old", createdAtMs = 10_000L),
                            ChatMessage(id = "u-2", role = MessageRole.USER, text = "second", createdAtMs = 10_810_000L),
                        ),
                        btwTabs = emptyList(),
                    ),
                ),
            ),
        )
        assertEquals(0L, nullStartProj.transcript.activeTurnInitialElapsedMs)

        // activeAnchorKey stays anchored to trailing UserMessage across TurnDelta assistant append.
        val afterDeltaProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to staleMarginWorking),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = staleMarginWorking,
                        messages = listOf(
                            ChatMessage(id = "u-2", role = MessageRole.USER, text = "second", createdAtMs = 200_000L),
                            ChatMessage(id = "a-2", role = MessageRole.ASSISTANT, text = "working", createdAtMs = 200_500L),
                        ),
                        btwTabs = emptyList(),
                    ),
                ),
            ),
        )
        assertEquals("t1:u-2", afterDeltaProj.transcript.activeTurnAnchorKey)

        // Singular tool label, thought-only label, and ignoring 24h margin lastStepAtMs cold fallback.
        val oneToolMsg = ChatMessage(
            id = "m-one",
            role = MessageRole.ASSISTANT,
            text = "done",
            createdAtMs = 10_000L,
            toolCalls = listOf(ToolCallView(id = "r1", kind = "read", verbDone = "Read", target = "A.kt", status = "completed")),
        )
        val oneToolProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(
                        hubEpoch = 1L,
                        snapshotSeq = 1L,
                        summary = s,
                        messages = listOf(oneToolMsg),
                        btwTabs = emptyList(),
                        fullMargin = MarginSummary(lastStepAtMs = 7_210_000L),
                    ),
                ),
            ),
        )
        val oneToolActivity = (oneToolProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity!!
        assertEquals("Worked · 1 tool", oneToolActivity.formatHeaderLabel())

        val thoughtOnlyMsg = ChatMessage(id = "m-th", role = MessageRole.ASSISTANT, text = "done", thought = "hmm", createdAtMs = 10_000L)
        val thoughtOnlyProj = OpenCodeScreenProjector.project(
            AppUiState(
                viewedSessionId = s.id,
                transcriptVerbosity = TranscriptVerbosity.Compact,
                replica = ReplicaSnapshot(
                    sessions = mapOf(s.id to s),
                    activeDetail = SessionDetailEnvelope(1L, 1L, s, listOf(thoughtOnlyMsg), emptyList()),
                ),
            ),
        )
        val thoughtActivity = (thoughtOnlyProj.transcript.entries.single() as TranscriptEntry.AssistantMessage).turnActivity!!
        assertEquals("Thought", thoughtActivity.formatHeaderLabel())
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

    @Test
    fun headerFallsBackToSessionsAndDrawerFormatsRemainingQuotaPct() {
        val quota = QuotaSnapshot(
            groups = listOf(
                QuotaGroup(
                    key = "gemini",
                    name = "Gemini",
                    shortName = "Gem",
                    buckets = listOf(
                        QuotaBucket(id = "5h", window = "5h", remainingPct = 79),
                        QuotaBucket(id = "wk", window = "weekly", remainingPct = 40),
                    ),
                ),
                QuotaGroup(
                    key = "claude",
                    name = "Claude",
                    shortName = "Cld",
                    buckets = listOf(
                        QuotaBucket(id = "5h", window = "5h", remainingPct = 15),
                        QuotaBucket(id = "wk", window = "weekly", remainingPct = 0, disabled = true),
                    ),
                ),
            ),
            fetchedAtMs = 1L,
        )
        val proj = OpenCodeScreenProjector.project(
            AppUiState(replica = ReplicaSnapshot(quota = quota)),
        )
        assertEquals("Sessions", proj.header.title)
        assertEquals(2, proj.drawer.quotaGroups.size)

        val gem = proj.drawer.quotaGroups[0]
        assertEquals("Gem", gem.label)
        assertEquals("5h", gem.buckets[0].windowLabel)
        assertEquals("79% left", gem.buckets[0].statusLabel)
        assertEquals(0.79f, gem.buckets[0].fillFraction, 0.001f)
        assertEquals(QuotaBarTint.Normal, gem.buckets[0].tint)
        assertEquals("wk", gem.buckets[1].windowLabel)
        assertEquals("40% left", gem.buckets[1].statusLabel)
        assertEquals(QuotaBarTint.Warning, gem.buckets[1].tint)

        val cld = proj.drawer.quotaGroups[1]
        assertEquals("15% left", cld.buckets[0].statusLabel)
        assertEquals(QuotaBarTint.Destructive, cld.buckets[0].tint)
        assertEquals("Off", cld.buckets[1].statusLabel)
        assertEquals(0f, cld.buckets[1].fillFraction, 0.001f)
        assertEquals(QuotaBarTint.Disabled, cld.buckets[1].tint)

        val boundaryQuota = QuotaSnapshot(
            groups = listOf(
                QuotaGroup(key = "empty", name = "Empty", shortName = "Emp", buckets = emptyList()),
                QuotaGroup(
                    key = "bounds",
                    name = "Bounds",
                    shortName = "",
                    buckets = listOf(
                        QuotaBucket(id = "d25", window = "5h", remainingPct = 25),
                        QuotaBucket(id = "w26", window = "wk", remainingPct = 26),
                        QuotaBucket(id = "w50", window = "5h", remainingPct = 50),
                        QuotaBucket(id = "n51", window = "wk", remainingPct = 51),
                        QuotaBucket(id = "off", window = "custom", remainingPct = 80, disabled = true),
                        QuotaBucket(id = "lo", window = "5h", remainingPct = -5),
                        QuotaBucket(id = "hi", window = "wk", remainingPct = 120),
                    ),
                ),
            ),
            fetchedAtMs = 2L,
        )
        val bProj = OpenCodeScreenProjector.project(AppUiState(replica = ReplicaSnapshot(quota = boundaryQuota)))
        assertEquals(1, bProj.drawer.quotaGroups.size)
        val b = bProj.drawer.quotaGroups.single().buckets
        assertEquals("Bounds", bProj.drawer.quotaGroups.single().label)
        assertEquals(QuotaBarTint.Destructive, b[0].tint)
        assertEquals(QuotaBarTint.Warning, b[1].tint)
        assertEquals(QuotaBarTint.Warning, b[2].tint)
        assertEquals(QuotaBarTint.Normal, b[3].tint)
        assertEquals(QuotaBarTint.Disabled, b[4].tint)
        assertEquals("Off", b[4].statusLabel)
        assertEquals(0f, b[4].fillFraction, 0.001f)
        assertEquals("0% left", b[5].statusLabel)
        assertEquals("100% left", b[6].statusLabel)
    }

    @Test
    fun headerHidesConnectionErrorForLiveConnectingOfflineAndSilentReconnectAndShowsOnlyOnActualErrors() {
        fun headerFor(status: ConnectionStatus, message: String?) = OpenCodeScreenProjector.project(
            AppUiState(
                connectionStatus = status,
                connectionMessage = message,
            ),
        ).header

        val live = headerFor(ConnectionStatus.LIVE, null)
        assertFalse(live.hasConnectionError)
        assertEquals(null, live.connectionErrorMessage)

        val liveWithText = headerFor(ConnectionStatus.LIVE, "Connected")
        assertFalse(liveWithText.hasConnectionError)
        assertEquals(null, liveWithText.connectionErrorMessage)

        val connecting = headerFor(ConnectionStatus.CONNECTING, "Connecting...")
        assertFalse(connecting.hasConnectionError)
        assertEquals(null, connecting.connectionErrorMessage)

        val cleanOffline = headerFor(ConnectionStatus.DISCONNECTED, null)
        assertFalse(cleanOffline.hasConnectionError)
        assertEquals(null, cleanOffline.connectionErrorMessage)

        val legacyOffline = headerFor(ConnectionStatus.DISCONNECTED, "Disconnected")
        assertFalse(legacyOffline.hasConnectionError)
        assertEquals(null, legacyOffline.connectionErrorMessage)

        val silentReconnect = headerFor(ConnectionStatus.RECONNECTING, "Reconnecting live stream...")
        assertFalse(silentReconnect.hasConnectionError)
        assertEquals(null, silentReconnect.connectionErrorMessage)

        val authError = headerFor(ConnectionStatus.AUTH_ERROR, "Invalid token")
        assertTrue(authError.hasConnectionError)
        assertEquals("Invalid token", authError.connectionErrorMessage)

        val authErrorNoMsg = headerFor(ConnectionStatus.AUTH_ERROR, null)
        assertTrue(authErrorNoMsg.hasConnectionError)
        assertEquals(null, authErrorNoMsg.connectionErrorMessage)

        val failedReconnect = headerFor(ConnectionStatus.RECONNECTING, "HTTP 503 Service Unavailable")
        assertTrue(failedReconnect.hasConnectionError)
        assertEquals("HTTP 503 Service Unavailable", failedReconnect.connectionErrorMessage)

        val failedDisconnect = headerFor(ConnectionStatus.DISCONNECTED, "Invalid server URL")
        assertTrue(failedDisconnect.hasConnectionError)
        assertEquals("Invalid server URL", failedDisconnect.connectionErrorMessage)
    }

    @Test
    fun elicitationFormValidationEnforcesRequiredNumericMaxLenAndPattern() {
        val textField = ElicitField(
            name = "branch",
            label = "Branch",
            required = true,
            kind = ElicitFieldKind.Text(maxLen = 8, pattern = "^[a-z0-9-]+$"),
        )
        val numField = ElicitField(
            name = "retries",
            label = "Retries",
            required = true,
            kind = ElicitFieldKind.Number,
        )
        val optNumField = ElicitField(
            name = "timeout",
            label = "Timeout",
            required = false,
            kind = ElicitFieldKind.Number,
        )
        val enumField = ElicitField(
            name = "env",
            label = "Environment",
            required = true,
            kind = ElicitFieldKind.EnumKind(options = listOf("dev", "prod"), multi = false),
        )
        val boolField = ElicitField(
            name = "confirm",
            label = "Confirm",
            required = true,
            kind = ElicitFieldKind.BooleanKind,
        )
        val fields = listOf(textField, numField, optNumField, enumField, boolField)

        assertTrue(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "fix-1", "retries" to "3", "timeout" to ""),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        // Missing required text
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "   ", "retries" to "3"),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        // Exceeds maxLen
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "too-long-name", "retries" to "3"),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        // Pattern mismatch
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "BAD!", "retries" to "3"),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        // Invalid required number
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "fix-1", "retries" to "abc"),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        // Invalid optional number
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "fix-1", "retries" to "3", "timeout" to "nan-x"),
                enumValues = mapOf("env" to setOf("dev")),
            ),
        )
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = fields,
                textValues = mapOf("branch" to "fix-1", "retries" to "3"),
                enumValues = emptyMap(),
            ),
        )
        val badRegexField = ElicitField(
            name = "note",
            label = "Note",
            required = true,
            kind = ElicitFieldKind.Text(maxLen = 32, pattern = "[unclosed"),
        )
        assertTrue(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = listOf(badRegexField),
                textValues = mapOf("note" to "anything"),
                enumValues = emptyMap(),
            ),
        )
        val redosField = ElicitField(
            name = "payload",
            label = "Payload",
            required = true,
            kind = ElicitFieldKind.Text(maxLen = 64, pattern = "(a+)+$"),
        )
        val startNs = System.nanoTime()
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = listOf(redosField),
                textValues = mapOf("payload" to ("a".repeat(40) + "!")),
                enumValues = emptyMap(),
            ),
        )
        val elapsedMs = (System.nanoTime() - startNs) / 1_000_000L
        assertTrue("ReDoS regex check took ${elapsedMs}ms, expected < 500ms", elapsedMs < 500L)

        val bounded = io.github.segfawlt.gravityzilla.app.ui.BoundedCharSequence("abcdef", IntArray(1), maxSteps = 3)
        val sub1 = bounded.subSequence(1, 5)
        val sub2 = sub1.subSequence(0, 4)
        sub2[0]
        sub1[1]
        bounded[2]
        var exceeded = false
        try {
            sub2[3]
        } catch (_: io.github.segfawlt.gravityzilla.app.ui.RegexStepBudgetExceededException) {
            exceeded = true
        }
        assertTrue("Expected nested subSequence reads to share step budget and throw", exceeded)
        assertFalse(io.github.segfawlt.gravityzilla.app.ui.matchesElicitPatternSafely("a".repeat(1_025), "a"))

        // Companion "Other" text field satisfies required enum and is required when "Other" chip is selected
        val choiceWithOther = listOf(
            ElicitField(
                name = "approach",
                label = "Approach",
                required = true,
                kind = ElicitFieldKind.EnumKind(options = listOf("Fast", "Other"), multi = false),
            ),
            ElicitField(
                name = "approach_other",
                label = "Other",
                required = false,
                kind = ElicitFieldKind.Text(maxLen = 64),
            ),
        )
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = choiceWithOther,
                textValues = emptyMap(),
                enumValues = emptyMap(),
            ),
        )
        assertTrue(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = choiceWithOther,
                textValues = mapOf("approach_other" to "Custom plan"),
                enumValues = emptyMap(),
            ),
        )
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = choiceWithOther,
                textValues = mapOf("approach_other" to "   "),
                enumValues = mapOf("approach" to setOf("Other")),
            ),
        )
        assertTrue(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = choiceWithOther,
                textValues = mapOf("approach_other" to "Custom plan"),
                enumValues = mapOf("approach" to setOf("Other")),
            ),
        )
        // Payload auto-includes the matching "Other" option when only companion text is filled
        val autoPayload = io.github.segfawlt.gravityzilla.app.ui.buildElicitationPayload(
            fields = choiceWithOther,
            textValues = mapOf("approach_other" to "Custom plan"),
            boolValues = emptyMap(),
            enumValues = emptyMap(),
        )
        assertEquals(kotlinx.serialization.json.JsonPrimitive("Other"), autoPayload["approach"])
        assertEquals(kotlinx.serialization.json.JsonPrimitive("Custom plan"), autoPayload["approach_other"])

        // Generic "other" must NOT cross-bind across two enums that both offer "Other"
        val twoEnumsGenericOther = listOf(
            ElicitField("lang", "Language", required = true, kind = ElicitFieldKind.EnumKind(listOf("Kotlin", "Other"))),
            ElicitField("env", "Env", required = true, kind = ElicitFieldKind.EnumKind(listOf("Dev", "Other"))),
            ElicitField("other", "Other", required = false, kind = ElicitFieldKind.Text(maxLen = 64)),
        )
        assertFalse(
            io.github.segfawlt.gravityzilla.app.ui.isElicitationFormValid(
                fields = twoEnumsGenericOther,
                textValues = mapOf("other" to "Rust"),
                enumValues = mapOf("lang" to setOf("Other")),
            ),
        )
    }
}
