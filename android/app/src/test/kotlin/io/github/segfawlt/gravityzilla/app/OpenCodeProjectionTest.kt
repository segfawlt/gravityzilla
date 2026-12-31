package io.github.segfawlt.gravityzilla.app

import io.github.segfawlt.gravityzilla.app.ui.ContextRingTint
import io.github.segfawlt.gravityzilla.app.ui.OpenCodeScreenProjector
import io.github.segfawlt.gravityzilla.app.ui.QuotaBarTint
import io.github.segfawlt.gravityzilla.app.ui.SessionRowTone
import io.github.segfawlt.gravityzilla.app.ui.TranscriptEntry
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
