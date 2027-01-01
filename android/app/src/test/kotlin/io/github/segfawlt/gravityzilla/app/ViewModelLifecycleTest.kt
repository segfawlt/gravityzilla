package io.github.segfawlt.gravityzilla.app

import io.github.segfawlt.gravityzilla.replica.ReplicaEffect
import io.github.segfawlt.gravityzilla.wire.ActionReplyRequest
import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import io.github.segfawlt.gravityzilla.wire.BootstrapResponse
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.BtwActionResponse
import io.github.segfawlt.gravityzilla.wire.BtwTab
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.MarkReadRequest
import io.github.segfawlt.gravityzilla.wire.PatchSessionModelRequest
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import io.github.segfawlt.gravityzilla.wire.TriState
import java.io.File
import java.net.InetAddress
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class ViewModelLifecycleTest {
    private lateinit var server: MockWebServer
    private lateinit var scope: CoroutineScope
    private val readCalls = CopyOnWriteArrayList<MarkReadRequest>()
    private val promptCalls = CopyOnWriteArrayList<SendPromptRequest>()
    private val bootstrapCalls = CopyOnWriteArrayList<String>()
    private val eventsCalls = CopyOnWriteArrayList<String>()
    private val requestOrder = CopyOnWriteArrayList<String>()
    private val toastActionCalls = CopyOnWriteArrayList<Pair<String, ActionReplyRequest>>()
    private val btwActionCalls = CopyOnWriteArrayList<BtwActionRequest>()
    private val modelPatchCalls = CopyOnWriteArrayList<Pair<String, PatchSessionModelRequest>>()

    @Volatile
    private var failNextPrompt: Boolean = false

    @Volatile
    private var sessionModeOverride: PermissionMode? = null

    @Volatile
    private var lastPatchedMode: PermissionMode? = null

    private val mockSessionRev = AtomicLong(8L)

    @Volatile
    private var healthStatusCode: Int = 200

    @Volatile
    private var healthDelayMs: Long = 0L

    @Volatile
    private var activeEpoch: Long = 9L

    @Volatile
    private var activeSnapshotSeq: Long = 22L

    @Volatile
    private var bootstrapActiveToasts: List<ToastRecord>? = null

    @Volatile
    private var detailBtwTabsOverride: List<BtwTab>? = null

    @Volatile
    private var toastActionStatusCode: Int = 200

    @Volatile
    private var btwDelayMs: Long = 0L

    @Volatile
    private var failNextBtwPrompt404: Boolean = false

    @Volatile
    private var failNextModelRevMismatchAt: Long? = null

    @Volatile
    private var failNextModelQuotaZero: Boolean = false

    @Volatile
    private var detailDelayMs: Long = 0L

    @Before
    fun setUp() {
        readCalls.clear()
        promptCalls.clear()
        bootstrapCalls.clear()
        eventsCalls.clear()
        requestOrder.clear()
        toastActionCalls.clear()
        btwActionCalls.clear()
        modelPatchCalls.clear()
        failNextPrompt = false
        sessionModeOverride = null
        lastPatchedMode = null
        mockSessionRev.set(8L)
        healthStatusCode = 200
        healthDelayMs = 0L
        activeEpoch = 9L
        activeSnapshotSeq = 22L
        bootstrapActiveToasts = null
        detailBtwTabsOverride = null
        toastActionStatusCode = 200
        btwDelayMs = 0L
        failNextBtwPrompt404 = false
        failNextModelRevMismatchAt = null
        failNextModelQuotaZero = false
        detailDelayMs = 0L
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> {
                        requestOrder.add("health")
                        val resp = if (healthStatusCode == 200) {
                            MockResponse()
                                .setResponseCode(200)
                                .setBody("""{"ok":true,"status":"ok","hub_epoch":$activeEpoch,"seq":$activeSnapshotSeq}""")
                        } else {
                            MockResponse()
                                .setResponseCode(healthStatusCode)
                                .setBody("""{"error":"tailscale unavailable"}""")
                        }
                        if (healthDelayMs > 0L) {
                            resp.setBodyDelay(healthDelayMs, TimeUnit.MILLISECONDS)
                        } else {
                            resp
                        }
                    }

                    path == "/v1/bootstrap" -> {
                        bootstrapCalls.add(path)
                        requestOrder.add("bootstrap")
                        val rawBoot = AgyWireJson.decodeFromString(
                            BootstrapResponse.serializer(),
                            readFixture("bootstrap.json"),
                        )
                        val adjustedSessions = rawBoot.sessions.map { s ->
                            val withEpoch = if (activeEpoch != 9L) {
                                s.copy(lastCompletedTurnSeq = 1L, lastReadSeq = 1L, unreadDone = false)
                            } else {
                                s
                            }
                            if (s.id.value == "sess-1" && sessionModeOverride != null) {
                                withEpoch.copy(mode = sessionModeOverride!!)
                            } else {
                                withEpoch
                            }
                        }
                        val boot = rawBoot.copy(
                            hubEpoch = activeEpoch,
                            snapshotSeq = activeSnapshotSeq,
                            sessions = adjustedSessions,
                            activeToasts = bootstrapActiveToasts ?: rawBoot.activeToasts,
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(AgyWireJson.encodeToString(BootstrapResponse.serializer(), boot))
                    }

                    path.startsWith("/v1/toasts/") && path.endsWith("/action") -> {
                        val toastId = path.removePrefix("/v1/toasts/").removeSuffix("/action")
                        val parsed = AgyWireJson.decodeFromString(
                            ActionReplyRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        toastActionCalls.add(toastId to parsed)
                        MockResponse()
                            .setResponseCode(toastActionStatusCode)
                            .setBody(if (toastActionStatusCode == 200) """{"outcome":"applied"}""" else """{"outcome":"conflict"}""")
                    }

                    path == "/v1/sessions/sess-1/btw" -> {
                        val parsed = AgyWireJson.decodeFromString(
                            BtwActionRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        btwActionCalls.add(parsed)
                        if (parsed is BtwActionRequest.Prompt && failNextBtwPrompt404) {
                            failNextBtwPrompt404 = false
                            return MockResponse().setResponseCode(404).setBody("{}")
                        }
                        val tabId = when (parsed) {
                            is BtwActionRequest.Prompt -> parsed.tabId
                            else -> "btw-new-1"
                        }
                        val tab = BtwTab(
                            id = tabId,
                            index = 1,
                            modelName = "gemini",
                            messages = emptyList(),
                            working = parsed is BtwActionRequest.Prompt,
                        )
                        val resp = BtwActionResponse(
                            tabs = listOf(tab),
                            activeTab = tab.id,
                        )
                        val mock = MockResponse()
                            .setResponseCode(200)
                            .setBody(AgyWireJson.encodeToString(BtwActionResponse.serializer(), resp))
                        if (btwDelayMs > 0L) {
                            mock.setBodyDelay(btwDelayMs, TimeUnit.MILLISECONDS)
                        } else {
                            mock
                        }
                    }

                    path == "/v1/sessions/sess-1/model" -> {
                        val parsed = AgyWireJson.decodeFromString(
                            PatchSessionModelRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        modelPatchCalls.add("sess-1" to parsed)
                        if (failNextModelQuotaZero) {
                            failNextModelQuotaZero = false
                            return MockResponse()
                                .setResponseCode(409)
                                .setBody("""{"error":"quota_zero","model_id":"${parsed.modelId.orEmpty()}"}""")
                        }
                        val mismatchRev = failNextModelRevMismatchAt
                        if (mismatchRev != null && parsed.expectedRev != mismatchRev) {
                            failNextModelRevMismatchAt = null
                            mockSessionRev.set(mismatchRev)
                            val modeStr = (lastPatchedMode ?: sessionModeOverride ?: PermissionMode.AUTO).name.lowercase()
                            return MockResponse()
                                .setResponseCode(409)
                                .setBody(
                                    """{"error":"rev_mismatch","latest":{"id":"sess-1","rev":$mismatchRev,"title":"Auth refactor","repo_group":"gravityzilla","cwd":"/tmp","mode":"$modeStr","triage":{"rev":4,"cluster":"mobile"}}}""",
                                )
                        }
                        parsed.mode?.let { lastPatchedMode = it }
                        val modeStr = (lastPatchedMode ?: sessionModeOverride ?: PermissionMode.AUTO).name.lowercase()
                        val rev = mockSessionRev.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(
                                """{"id":"sess-1","rev":$rev,"title":"Auth refactor","repo_group":"gravityzilla","cwd":"/tmp","mode":"$modeStr","triage":{"rev":4,"cluster":"mobile"}}""",
                            )
                    }

                    path.startsWith("/v1/sessions/sess-1/read") -> {
                        val parsed = AgyWireJson.decodeFromString(
                            MarkReadRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        readCalls.add(parsed)
                        val modeStr = (lastPatchedMode ?: sessionModeOverride ?: PermissionMode.AUTO).name.lowercase()
                        val rev = mockSessionRev.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(
                                """{"id":"sess-1","rev":$rev,"title":"Auth refactor","repo_group":"gravityzilla","cwd":"/tmp","mode":"$modeStr","last_completed_turn_seq":${parsed.upToSeq},"last_read_seq":${parsed.upToSeq},"unread_done":false,"triage":{"rev":4,"cluster":"mobile"}}""",
                            )
                    }

                    path.startsWith("/v1/sessions/sess-1/prompt") -> {
                        val parsed = AgyWireJson.decodeFromString(
                            SendPromptRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        promptCalls.add(parsed)
                        if (failNextPrompt) {
                            MockResponse().setResponseCode(502).setBody("upstream network drop")
                        } else {
                            MockResponse()
                                .setResponseCode(202)
                                .setBody("""{"seq":30,"deduplicated":false}""")
                        }
                    }

                    path.startsWith("/v1/sessions/sess-1/triage") -> MockResponse()
                        .setResponseCode(409)
                        .setBody(
                            """{"id":"sess-1","rev":9,"title":"Auth refactor","repo_group":"gravityzilla","cwd":"/tmp","triage":{"rev":12,"cluster":"latest-cluster"}}""",
                        )

                    path.startsWith("/v1/sessions/sess-1") -> {
                        val rawDet = AgyWireJson.decodeFromString(
                            SessionDetailEnvelope.serializer(),
                            readFixture("session_detail.json"),
                        )
                        val adjSummary = run {
                            val withEpoch = if (activeEpoch != 9L) {
                                rawDet.summary.copy(lastCompletedTurnSeq = 1L, lastReadSeq = 1L, unreadDone = false)
                            } else {
                                rawDet.summary
                            }
                            sessionModeOverride?.let { withEpoch.copy(mode = it) } ?: withEpoch
                        }
                        val detail = rawDet.copy(
                            hubEpoch = activeEpoch,
                            snapshotSeq = activeSnapshotSeq,
                            summary = adjSummary,
                            btwTabs = detailBtwTabsOverride ?: rawDet.btwTabs,
                        )
                        val detailMock = MockResponse()
                            .setResponseCode(200)
                            .setHeader("x-agy-snapshot-seq", "$activeEpoch:$activeSnapshotSeq")
                            .setBody(AgyWireJson.encodeToString(SessionDetailEnvelope.serializer(), detail))
                        if (detailDelayMs > 0L) {
                            detailMock.setBodyDelay(detailDelayMs, TimeUnit.MILLISECONDS)
                        } else {
                            detailMock
                        }
                    }

                    path.startsWith("/v1/events") -> {
                        eventsCalls.add(path)
                        requestOrder.add("events:$path")
                        MockResponse()
                            .setResponseCode(200)
                            .setHeader("Content-Type", "text/event-stream")
                            .setBody(": keepalive\n\n")
                            .setBodyDelay(2, TimeUnit.SECONDS)
                    }

                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        server.start(InetAddress.getByName("127.0.0.1"), 0)
    }

    @After
    fun tearDown() {
        scope.cancel()
        server.shutdown()
    }

    private fun readFixture(name: String): String {
        val candidates = listOf(
            File("..", "..").resolve("shared/wire-fixtures/$name"),
            File("..").resolve("shared/wire-fixtures/$name"),
            File("shared/wire-fixtures/$name"),
        )
        return candidates.first { it.exists() }.readText(Charsets.UTF_8)
    }

    private fun waitUntil(timeoutMs: Long = 3_000L, predicate: () -> Boolean) {
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            if (predicate()) return
            Thread.sleep(15L)
        }
        assertTrue("Condition timed out after ${timeoutMs}ms", predicate())
    }

    @Test
    fun backgroundSuppressesMarkReadUntilAppReturnsToForeground() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(
                SavedClientPrefs(viewedSessionId = "sess-1"),
            ),
            backgroundGraceMs = 50L,
        )
        coordinator.onForegroundChanged(false)
        coordinator.connect("http://127.0.0.1:${server.port}")

        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }
        assertEquals(0, readCalls.size)

        coordinator.replicaStore.applyEnvelope(
            HubEnvelope(
                hubEpoch = 9L,
                seq = 25L,
                payload = HubPayload.SessionUpsert(
                    session = SessionSummaryLite(
                        id = SessionId("sess-1"),
                        rev = 8L,
                        title = "Auth refactor",
                        repoGroup = "gravityzilla",
                        cwd = "/tmp",
                        lastCompletedTurnSeq = 25L,
                        lastReadSeq = 20L,
                        unreadDone = true,
                    ),
                ),
            ),
            nowMs = 1_000L,
        )
        Thread.sleep(60L)
        assertEquals(0, readCalls.size)

        coordinator.onForegroundChanged(true)
        waitUntil { readCalls.size == 1 }
        assertEquals(25L, readCalls.single().upToSeq)
        coordinator.disconnect()
    }

    @Test
    fun failedPromptPreservesExactClientMsgIdOnRetryAnd409TriageRefreshesLatestSummary() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(
                SavedClientPrefs(viewedSessionId = "sess-1"),
            ),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }

        failNextPrompt = true
        coordinator.updatePromptDraft("ship mobile client")
        coordinator.sendCurrentPrompt()

        waitUntil { coordinator.uiState.value.pendingOutbox?.errorMessage != null }
        val failedOutbox = coordinator.uiState.value.pendingOutbox
        assertNotNull(failedOutbox)
        assertEquals(1, promptCalls.size)
        val firstMsgId = promptCalls.first().clientMsgId
        assertTrue(firstMsgId.isNotBlank())

        failNextPrompt = false
        coordinator.retryFailedPrompt()
        waitUntil { coordinator.uiState.value.pendingOutbox == null }

        assertEquals(2, promptCalls.size)
        assertEquals(firstMsgId, promptCalls[1].clientMsgId)
        assertEquals("", coordinator.uiState.value.currentPromptDraft())

        coordinator.patchTriage(
            sessionId = SessionId("sess-1"),
            parked = true,
            cluster = TriState.Unchanged,
        )
        waitUntil {
            coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.triage?.rev == 12L
        }
        assertEquals(
            "latest-cluster",
            coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.triage?.cluster,
        )
        assertNull(coordinator.uiState.value.pendingOutbox)
        coordinator.disconnect()
    }

    @Test
    fun hubEpochRestartResetsMarkReadHighWaterAndFiresReadAtLowerSeq() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(
                SavedClientPrefs(viewedSessionId = "sess-1"),
            ),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                readCalls.isNotEmpty()
        }
        assertEquals(22L, readCalls.last().upToSeq)
        val callsBeforeRestart = readCalls.size

        // Simulate agy-hub daemon restart: hub_epoch increments 9 -> 10 and seq resets to 2 (< 22)
        activeEpoch = 10L
        activeSnapshotSeq = 2L
        val effect = coordinator.replicaStore.applyEnvelope(
            HubEnvelope(
                hubEpoch = 10L,
                seq = 2L,
                payload = HubPayload.SnapshotRequired(hubEpoch = 10L, latestSeq = 2L),
            ),
        )
        assertEquals(ReplicaEffect.ResyncBootstrap, effect)
        runBlocking {
            coordinator.resyncBootstrapAndHydrate(openSseAfter = false)
        }

        // Trigger unread turn at seq = 3 in new epoch 10 (3 < old epoch's 22!)
        coordinator.replicaStore.applyEnvelope(
            HubEnvelope(
                hubEpoch = 10L,
                seq = 3L,
                payload = HubPayload.SessionUpsert(
                    session = SessionSummaryLite(
                        id = SessionId("sess-1"),
                        rev = 2L,
                        title = "Post-restart",
                        repoGroup = "gravityzilla",
                        cwd = "/tmp",
                        lastCompletedTurnSeq = 3L,
                        lastReadSeq = 1L,
                        unreadDone = true,
                    ),
                ),
            ),
        )
        coordinator.onForegroundChanged(true)
        waitUntil {
            readCalls.size > callsBeforeRestart && readCalls.drop(callsBeforeRestart).any { it.upToSeq == 3L }
        }
        coordinator.close()
    }

    @Test
    fun rapidSecondConnectSupersedesSlowFirstConnectWithoutDroppingBootstrap() {
        val slowServer = MockWebServer()
        slowServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse =
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"ok":true,"status":"ok","hub_epoch":1,"seq":1}""")
                    .setBodyDelay(500, TimeUnit.MILLISECONDS)
        }
        slowServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            )
            coordinator.connect("http://127.0.0.1:${slowServer.port}")
            Thread.sleep(30L)
            coordinator.connect("http://127.0.0.1:${server.port}")

            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.hubEpoch == 9L
            }
            assertEquals("http://127.0.0.1:${server.port}", coordinator.uiState.value.serverUrl)
            Thread.sleep(560L)
            assertEquals(9L, coordinator.uiState.value.replica.hubEpoch)
            assertEquals("http://127.0.0.1:${server.port}", coordinator.uiState.value.serverUrl)
            coordinator.close()
        } finally {
            slowServer.shutdown()
        }
    }

    @Test
    fun appearanceAndVerbosityPreferencesPersistAcrossCoordinatorRestart() {
        val prefs = InMemoryPrefsRepository()
        val first = AgySessionCoordinator(scope = scope, prefs = prefs)
        assertEquals(io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact, first.uiState.value.transcriptVerbosity)
        first.setAppTheme(io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight)
        first.setAppearanceColorScheme(io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light)
        first.setTranscriptVerbosity(io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Expanded)
        waitUntil {
            val saved = runBlocking { prefs.loadOnce() }
            saved.appTheme == io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight &&
                saved.appearanceColorScheme == io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light &&
                saved.transcriptVerbosity == io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Expanded
        }
        first.close()

        val second = AgySessionCoordinator(scope = scope, prefs = prefs)
        waitUntil {
            second.uiState.value.appTheme == io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight &&
                second.uiState.value.appearanceColorScheme == io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light &&
                second.uiState.value.transcriptVerbosity == io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Expanded
        }
        second.close()
    }

    @Test
    fun sessionSwitchIsolatesPromptDraftsPerSession() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(
                SavedClientPrefs(viewedSessionId = "sess-a"),
            ),
        )
        coordinator.selectSession(SessionId("sess-a"))
        coordinator.updatePromptDraft("draft for session A")
        assertEquals("draft for session A", coordinator.uiState.value.currentPromptDraft())

        coordinator.selectSession(SessionId("sess-b"))
        assertEquals("", coordinator.uiState.value.currentPromptDraft())
        coordinator.updatePromptDraft("draft for session B")
        assertEquals("draft for session B", coordinator.uiState.value.currentPromptDraft())

        coordinator.selectSession(SessionId("sess-a"))
        assertEquals("draft for session A", coordinator.uiState.value.currentPromptDraft())

        coordinator.selectSession(SessionId("sess-b"))
        assertEquals("draft for session B", coordinator.uiState.value.currentPromptDraft())
        coordinator.close()
    }

    @Test
    fun resolveAppearanceFromPrefsMigratesLegacyDarkFlagOnlyWhenSchemeAbsent() {
        assertEquals(
            io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Dark,
            resolveAppearanceFromPrefs(rawScheme = null, legacyDark = true),
        )
        assertEquals(
            io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light,
            resolveAppearanceFromPrefs(rawScheme = null, legacyDark = false),
        )
        assertEquals(
            io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.System,
            resolveAppearanceFromPrefs(rawScheme = null, legacyDark = null),
        )
        assertEquals(
            io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light,
            resolveAppearanceFromPrefs(rawScheme = "light", legacyDark = true),
        )
    }

    @Test
    fun prefsLoadOnceCompletionDoesNotClobberInFlightUserMutations() {
        val gate = kotlinx.coroutines.CompletableDeferred<SavedClientPrefs>()
        val loaded = java.util.concurrent.atomic.AtomicBoolean(false)
        val backing = InMemoryPrefsRepository()
        val delayedPrefs = object : ClientPrefsRepository by backing {
            override suspend fun loadOnce(): SavedClientPrefs {
                val res = gate.await()
                loaded.set(true)
                return res
            }
        }

        val coordinator = AgySessionCoordinator(scope = scope, prefs = delayedPrefs)
        coordinator.selectSession(SessionId("sess-live"))
        coordinator.updatePromptDraft("live draft")
        coordinator.updateBtwDraft("live btw")
        coordinator.setAppTheme(io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight)
        coordinator.setAppearanceColorScheme(io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light)
        coordinator.setTranscriptVerbosity(io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact)

        gate.complete(
            SavedClientPrefs(
                viewedSessionId = "sess-stale",
                appTheme = io.github.segfawlt.gravityzilla.ui.AppTheme.OpenCode,
                appearanceColorScheme = io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Dark,
                transcriptVerbosity = io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Expanded,
                promptDrafts = mapOf("sess-live" to "stale draft", "sess-disk" to "disk draft"),
                btwDrafts = mapOf("sess-live" to "stale btw", "sess-disk" to "disk btw"),
            ),
        )
        waitUntil {
            loaded.get() && coordinator.uiState.value.promptDrafts["sess-disk"] == "disk draft"
        }

        val state = coordinator.uiState.value
        assertEquals(SessionId("sess-live"), state.viewedSessionId)
        assertEquals("live draft", state.currentPromptDraft())
        assertEquals("disk draft", state.promptDrafts["sess-disk"])
        assertEquals("live btw", state.currentBtwDraft())
        assertEquals("disk btw", state.btwDrafts["sess-disk"])
        assertEquals(io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight, state.appTheme)
        assertEquals(io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light, state.appearanceColorScheme)
        assertEquals(io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact, state.transcriptVerbosity)
        coordinator.close()
    }

    @Test
    fun foregroundResumeAfterFailedInitialConnectBootstrapsInsteadOfEmptyLiveSse() {
        healthStatusCode = 503
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            reconnectBaseDelayMs = 60_000L,
        )
        coordinator.connect("http://127.0.0.1:${server.port}")

        waitUntil {
            coordinator.uiState.value.connectionStatus != ConnectionStatus.CONNECTING &&
                coordinator.uiState.value.connectionMessage != null
        }
        assertTrue(coordinator.uiState.value.connectionStatus != ConnectionStatus.LIVE)
        assertNull(coordinator.uiState.value.snackbarMessage)

        healthStatusCode = 200
        coordinator.onForegroundChanged(true)

        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail != null
        }
        assertTrue("Expected bootstrap to run before SSE", bootstrapCalls.isNotEmpty())
        assertEquals(9L, coordinator.uiState.value.replica.hubEpoch)
        assertTrue(coordinator.uiState.value.replica.sessions.isNotEmpty())
        assertNull(coordinator.uiState.value.connectionMessage)
        assertNull(coordinator.uiState.value.snackbarMessage)
        assertTrue(
            "Every /v1/events request must include since=9:22, got: $eventsCalls",
            eventsCalls.isNotEmpty() && eventsCalls.all { it.contains("since=9%3A22") || it.contains("since=9:22") },
        )
        coordinator.close()
    }

    @Test
    fun foregroundResumeWhileConnectInFlightDoesNotOpenPrematureSse() {
        healthDelayMs = 250L
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        coordinator.onForegroundChanged(true)
        coordinator.onForegroundChanged(true)

        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                eventsCalls.isNotEmpty()
        }
        val firstBootstrapIdx = requestOrder.indexOf("bootstrap")
        val firstEventsIdx = requestOrder.indexOfFirst { it.startsWith("events:") }
        assertTrue("bootstrap must happen before events: $requestOrder", firstBootstrapIdx in 0 until firstEventsIdx)
        assertTrue(
            "No /v1/events request should lack a since cursor: $eventsCalls",
            eventsCalls.all { it.contains("since=9%3A22") || it.contains("since=9:22") },
        )
        coordinator.close()
    }

    @Test
    fun networkChangedDuringBackoffImmediatelyRecoversAndBootstraps() {
        healthStatusCode = 503
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            reconnectBaseDelayMs = 60_000L,
        )
        coordinator.connect("http://127.0.0.1:${server.port}")

        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.RECONNECTING
        }

        healthStatusCode = 200
        coordinator.onNetworkChanged()

        waitUntil(timeoutMs = 2_000L) {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.sessions.isNotEmpty()
        }
        assertTrue(bootstrapCalls.isNotEmpty())
        assertNull(coordinator.uiState.value.connectionMessage)
        assertNull(coordinator.uiState.value.snackbarMessage)
        coordinator.close()
    }

    @Test
    fun staleSseFailureFromSupersededConnectionDoesNotDisruptActiveConnection() {
        val oldServer = MockWebServer()
        oldServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":5,"seq":1}""")
                    path == "/v1/bootstrap" -> {
                        val rawBoot = AgyWireJson.decodeFromString(
                            BootstrapResponse.serializer(),
                            readFixture("bootstrap.json"),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(AgyWireJson.encodeToString(BootstrapResponse.serializer(), rawBoot.copy(hubEpoch = 5L, snapshotSeq = 1L)))
                    }
                    path.startsWith("/v1/events") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody(": keepalive\n\n")
                        .setBodyDelay(150, TimeUnit.MILLISECONDS)
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        oldServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            )
            coordinator.connect("http://127.0.0.1:${oldServer.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.hubEpoch == 5L
            }

            coordinator.connect("http://127.0.0.1:${server.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.hubEpoch == 9L
            }
            oldServer.shutdown()
            Thread.sleep(250L)

            assertEquals(ConnectionStatus.LIVE, coordinator.uiState.value.connectionStatus)
            assertEquals("http://127.0.0.1:${server.port}", coordinator.uiState.value.serverUrl)
            assertEquals(9L, coordinator.uiState.value.replica.hubEpoch)
            assertNull(coordinator.uiState.value.connectionMessage)
            coordinator.close()
        } finally {
            runCatching { oldServer.shutdown() }
        }
    }

    @Test
    fun dismissToastRemovesCardImmediatelyAndSuppressesConflictSnackbar() {
        bootstrapActiveToasts = listOf(
            ToastRecord(
                id = "t-diverged",
                severity = ToastSeverity.WARNING,
                title = "Reopened fresh ACP session (saved state diverged)",
                body = "Saved replayed 1 user turns; expected 2",
                createdAtMs = 1L,
                updatedAtMs = 1L,
            ),
        )
        toastActionStatusCode = 409
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeToasts.any { it.id == "t-diverged" }
        }

        coordinator.triggerToastAction("t-diverged", "dismiss", null)
        assertTrue(coordinator.uiState.value.replica.activeToasts.none { it.id == "t-diverged" })
        waitUntil { toastActionCalls.isNotEmpty() }
        assertEquals("t-diverged", toastActionCalls.single().first)
        assertEquals("dismiss", toastActionCalls.single().second.actionId)
        assertNull(coordinator.uiState.value.snackbarMessage)
        coordinator.close()
    }

    @Test
    fun submitBtwPromptWithoutExistingTabAutoCreatesTabAndSendsPrompt() {
        detailBtwTabsOverride = emptyList()
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }

        coordinator.updateBtwDraft("Explain reconnect")
        coordinator.submitBtwPrompt()

        waitUntil { btwActionCalls.size == 2 }
        assertTrue(btwActionCalls[0] is BtwActionRequest.NewTab)
        val prompt = btwActionCalls[1] as BtwActionRequest.Prompt
        assertEquals("btw-new-1", prompt.tabId)
        assertEquals("Explain reconnect", prompt.text)
        waitUntil {
            coordinator.uiState.value.replica.activeDetail?.btwTabs?.any { it.id == "btw-new-1" } == true &&
                coordinator.uiState.value.currentBtwDraft() == ""
        }
        coordinator.close()
    }

    @Test
    fun onNetworkChangedDuringLiveRecyclesSseWithCursor() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                eventsCalls.isNotEmpty()
        }
        val beforeCount = eventsCalls.size

        coordinator.onNetworkChanged()
        waitUntil(timeoutMs = 2_000L) { eventsCalls.size > beforeCount }
        assertTrue(
            "Recycled /v1/events must include since cursor: $eventsCalls",
            eventsCalls.last().contains("since=9%3A22") || eventsCalls.last().contains("since=9:22"),
        )
        assertEquals(ConnectionStatus.LIVE, coordinator.uiState.value.connectionStatus)
        coordinator.close()
    }

    @Test
    fun submitBtwPromptPreventsDoubleTapAndPreservesNewDraftText() {
        detailBtwTabsOverride = emptyList()
        btwDelayMs = 150L
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }

        coordinator.updateBtwDraft("First question")
        coordinator.submitBtwPrompt()
        coordinator.submitBtwPrompt()
        coordinator.updateBtwDraft("Second draft typed mid-flight")

        waitUntil { btwActionCalls.size >= 2 }
        Thread.sleep(200L)
        assertEquals(2, btwActionCalls.size)
        assertTrue(btwActionCalls[0] is BtwActionRequest.NewTab)
        assertEquals("First question", (btwActionCalls[1] as BtwActionRequest.Prompt).text)
        assertEquals("Second draft typed mid-flight", coordinator.uiState.value.currentBtwDraft())
        coordinator.close()
    }

    @Test
    fun defaultModeSessionUpgradesToAutoWhilePlanStaysUntouched() {
        sessionModeOverride = PermissionMode.DEFAULT
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1") &&
                coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.mode == PermissionMode.DEFAULT &&
                readCalls.isNotEmpty()
        }

        coordinator.updatePromptDraft("Run check")
        coordinator.sendCurrentPrompt()
        waitUntil { promptCalls.isNotEmpty() }
        assertEquals(1, modelPatchCalls.size)
        assertEquals(PermissionMode.AUTO, modelPatchCalls[0].second.mode)
        assertEquals(PermissionMode.AUTO, coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.mode)

        lastPatchedMode = PermissionMode.PLAN
        mockSessionRev.set(20L)
        coordinator.replicaStore.applyEnvelope(
            HubEnvelope(
                hubEpoch = 9L,
                seq = 40L,
                payload = HubPayload.SessionUpsert(
                    session = SessionSummaryLite(
                        id = SessionId("sess-1"),
                        rev = 20L,
                        title = "Auth refactor",
                        repoGroup = "gravityzilla",
                        cwd = "/tmp",
                        mode = PermissionMode.PLAN,
                    ),
                ),
            ),
        )
        waitUntil {
            coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.mode == PermissionMode.PLAN
        }

        coordinator.patchSessionModel(modelId = "gemini-2.5-pro")
        waitUntil {
            modelPatchCalls.size == 2 &&
                coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.rev == 21L
        }
        assertNull(modelPatchCalls[1].second.mode)
        assertEquals(PermissionMode.PLAN, coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.mode)
        coordinator.updatePromptDraft("Plan step")
        coordinator.sendCurrentPrompt()
        waitUntil { promptCalls.size == 2 }
        assertEquals(2, modelPatchCalls.size)
        assertEquals(PermissionMode.PLAN, coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.mode)
        coordinator.close()
    }

    @Test
    fun staleActionResponseFromSupersededConnectionDoesNotClobberNewConnectionOrStickLoadingFlags() {
        val oldActionHits = java.util.concurrent.atomic.AtomicInteger(0)
        val oldServer = MockWebServer()
        oldServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":5,"seq":10}""")
                    path == "/v1/bootstrap" -> {
                        val rawBoot = AgyWireJson.decodeFromString(
                            BootstrapResponse.serializer(),
                            readFixture("bootstrap.json"),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(
                                AgyWireJson.encodeToString(
                                    BootstrapResponse.serializer(),
                                    rawBoot.copy(hubEpoch = 5L, snapshotSeq = 10L),
                                ),
                            )
                    }
                    path == "/v1/sessions/sess-1/cancel" -> {
                        oldActionHits.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody("""{"id":"sess-1","rev":99,"title":"OLD_HOST_CANCEL","repo_group":"gz","cwd":"/tmp"}""")
                            .setBodyDelay(250, TimeUnit.MILLISECONDS)
                    }
                    path == "/v1/sessions/sess-1/rename" -> {
                        oldActionHits.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody("""{"id":"sess-1","rev":99,"title":"OLD_HOST_RENAME","repo_group":"gz","cwd":"/tmp"}""")
                            .setBodyDelay(250, TimeUnit.MILLISECONDS)
                    }
                    path.startsWith("/v1/sessions/sess-1") && path.contains("before_id=") -> {
                        oldActionHits.incrementAndGet()
                        val rawDet = AgyWireJson.decodeFromString(
                            SessionDetailEnvelope.serializer(),
                            readFixture("session_detail.json"),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(
                                AgyWireJson.encodeToString(
                                    SessionDetailEnvelope.serializer(),
                                    rawDet.copy(hubEpoch = 5L, snapshotSeq = 10L),
                                ),
                            )
                            .setBodyDelay(250, TimeUnit.MILLISECONDS)
                    }
                    path.startsWith("/v1/sessions/sess-1") -> {
                        val rawDet = AgyWireJson.decodeFromString(
                            SessionDetailEnvelope.serializer(),
                            readFixture("session_detail.json"),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setHeader("x-agy-snapshot-seq", "5:10")
                            .setBody(
                                AgyWireJson.encodeToString(
                                    SessionDetailEnvelope.serializer(),
                                    rawDet.copy(hubEpoch = 5L, snapshotSeq = 10L, hasOlder = true),
                                ),
                            )
                    }
                    path.startsWith("/v1/folders") -> {
                        oldActionHits.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody("""[]""")
                            .setBodyDelay(400, TimeUnit.MILLISECONDS)
                    }
                    path.startsWith("/v1/events") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody(": keepalive\n\n")
                        .setBodyDelay(2, TimeUnit.SECONDS)
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        oldServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            )
            coordinator.connect("http://127.0.0.1:${oldServer.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.activeDetail?.hasOlder == true
            }

            coordinator.cancelActiveTurn()
            coordinator.renameSession(SessionId("sess-1"), "Should be dropped")
            coordinator.loadOlderMessages()
            coordinator.refreshFolders("abc")
            assertTrue(coordinator.uiState.value.loadingOlder)
            assertTrue(coordinator.uiState.value.loadingFolders)

            coordinator.connect("http://127.0.0.1:${server.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.hubEpoch == 9L &&
                    coordinator.uiState.value.replica.activeDetail?.hubEpoch == 9L
            }
            assertEquals(false, coordinator.uiState.value.loadingOlder)
            assertEquals(false, coordinator.uiState.value.loadingFolders)
            assertEquals(false, coordinator.uiState.value.loadingDetail)

            waitUntil(timeoutMs = 3_000L) {
                oldActionHits.get() >= 3 &&
                    scope.coroutineContext[kotlinx.coroutines.Job]!!.children.count { it.isActive } <= 1
            }
            val currentTitle = coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.title
            assertTrue("Old host response clobbered new session title: $currentTitle", currentTitle != "OLD_HOST_CANCEL")
            assertTrue("Old host response clobbered new session title: $currentTitle", currentTitle != "OLD_HOST_RENAME")

            coordinator.disconnect()
            assertEquals(false, coordinator.uiState.value.loadingOlder)
            assertEquals(false, coordinator.uiState.value.loadingFolders)
            assertEquals(false, coordinator.uiState.value.loadingDetail)
            coordinator.close()
        } finally {
            runCatching { oldServer.shutdown() }
        }
    }

    @Test
    fun connectionMessageAndHasConnectionErrorStayEmptyUnlessActualErrorOccurs() {
        healthDelayMs = 200L
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            reconnectBaseDelayMs = 60_000L,
        )

        // Initial disconnected state has no error
        assertNull(coordinator.uiState.value.connectionMessage)
        assertEquals(false, coordinator.uiState.value.hasConnectionError)

        // CONNECTING must not populate connectionMessage or hasConnectionError
        coordinator.connect("http://127.0.0.1:${server.port}")
        assertEquals(ConnectionStatus.CONNECTING, coordinator.uiState.value.connectionStatus)
        assertNull(coordinator.uiState.value.connectionMessage)
        assertEquals(false, coordinator.uiState.value.hasConnectionError)

        // LIVE must not populate connectionMessage or hasConnectionError
        waitUntil { coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE }
        assertNull(coordinator.uiState.value.connectionMessage)
        assertEquals(false, coordinator.uiState.value.hasConnectionError)

        // Clean disconnect() must not populate connectionMessage or hasConnectionError
        coordinator.disconnect()
        assertEquals(ConnectionStatus.DISCONNECTED, coordinator.uiState.value.connectionStatus)
        assertNull(coordinator.uiState.value.connectionMessage)
        assertEquals(false, coordinator.uiState.value.hasConnectionError)

        // Invalid URL error sets connectionMessage and hasConnectionError
        coordinator.connect("http://example.ts.net:9443")
        assertTrue(coordinator.uiState.value.hasConnectionError)
        assertNotNull(coordinator.uiState.value.connectionMessage)

        // HTTP 503 sets connectionMessage and hasConnectionError
        healthDelayMs = 0L
        healthStatusCode = 503
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil { coordinator.uiState.value.connectionStatus == ConnectionStatus.RECONNECTING }
        assertTrue(coordinator.uiState.value.hasConnectionError)
        assertNotNull(coordinator.uiState.value.connectionMessage)

        // HTTP 403 sets AUTH_ERROR, connectionMessage, and hasConnectionError
        healthStatusCode = 403
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil { coordinator.uiState.value.connectionStatus == ConnectionStatus.AUTH_ERROR }
        assertTrue(coordinator.uiState.value.hasConnectionError)
        assertNotNull(coordinator.uiState.value.connectionMessage)

        coordinator.close()
    }

    @Test
    fun cleanSseCloseReconnectsWithoutConnectionError() {
        val cleanCloseServer = MockWebServer()
        cleanCloseServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":9,"seq":22}""")
                    path == "/v1/bootstrap" -> MockResponse()
                        .setResponseCode(200)
                        .setBody(readFixture("bootstrap.json"))
                    path.startsWith("/v1/sessions/sess-1") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("x-agy-snapshot-seq", "9:22")
                        .setBody(readFixture("session_detail.json"))
                    path.startsWith("/v1/events") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody(": keepalive\n\n")
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        cleanCloseServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
                reconnectBaseDelayMs = 60_000L,
            )
            coordinator.connect("http://127.0.0.1:${cleanCloseServer.port}")
            waitUntil(timeoutMs = 3_000L) {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.RECONNECTING
            }
            assertNull(coordinator.uiState.value.connectionMessage)
            assertEquals(false, coordinator.uiState.value.hasConnectionError)
            coordinator.close()
        } finally {
            runCatching { cleanCloseServer.shutdown() }
        }
    }

    @Test
    fun rapidSameSessionRehydrationFencesStaleFailureAndKeepsLoadingUntilLatestCompletes() {
        val getSessionCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val firstFailReleased = java.util.concurrent.CountDownLatch(1)
        val secondStarted = java.util.concurrent.CountDownLatch(1)
        val allowSecondFinish = java.util.concurrent.CountDownLatch(1)
        val raceServer = MockWebServer()
        raceServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":9,"seq":22}""")
                    path == "/v1/bootstrap" -> MockResponse()
                        .setResponseCode(200)
                        .setBody(readFixture("bootstrap.json"))
                    path.startsWith("/v1/sessions/sess-1") -> {
                        val callNum = getSessionCalls.incrementAndGet()
                        when (callNum) {
                            1 -> MockResponse()
                                .setResponseCode(200)
                                .setHeader("x-agy-snapshot-seq", "9:22")
                                .setBody(readFixture("session_detail.json"))
                            2 -> {
                                secondStarted.await(2, TimeUnit.SECONDS)
                                firstFailReleased.countDown()
                                MockResponse()
                                    .setResponseCode(500)
                                    .setBody("""{"error":"stale failure"}""")
                            }
                            else -> {
                                secondStarted.countDown()
                                allowSecondFinish.await(3, TimeUnit.SECONDS)
                                MockResponse()
                                    .setResponseCode(200)
                                    .setHeader("x-agy-snapshot-seq", "9:22")
                                    .setBody(readFixture("session_detail.json"))
                            }
                        }
                    }
                    path.startsWith("/v1/events") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody(": keepalive\n\n")
                        .setBodyDelay(5, TimeUnit.SECONDS)
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        raceServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            )
            coordinator.connect("http://127.0.0.1:${raceServer.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    getSessionCalls.get() >= 1 &&
                    !coordinator.uiState.value.loadingDetail
            }

            coordinator.selectSession(SessionId("sess-1"))
            waitUntil { getSessionCalls.get() >= 2 }
            coordinator.selectSession(SessionId("sess-1"))

            assertTrue(firstFailReleased.await(2, TimeUnit.SECONDS))
            waitUntil { getSessionCalls.get() >= 3 }
            assertEquals(true, coordinator.uiState.value.loadingDetail)
            assertNull(coordinator.uiState.value.snackbarMessage)

            allowSecondFinish.countDown()
            waitUntil { !coordinator.uiState.value.loadingDetail }
            assertNull(coordinator.uiState.value.snackbarMessage)
            assertEquals(SessionId("sess-1"), coordinator.uiState.value.replica.activeDetail?.summary?.id)
            coordinator.close()
        } finally {
            allowSecondFinish.countDown()
            secondStarted.countDown()
            runCatching { raceServer.shutdown() }
        }
    }

    @Test
    fun launchOrCreateSessionWithBlankTitleCreatesNewSessionInsteadOfResolvingExisting() {
        val createBodies = CopyOnWriteArrayList<String>()
        val resolveLaunchCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val createdSeq = java.util.concurrent.atomic.AtomicInteger(0)
        val nextRev = AtomicLong(20L)
        val localServer = MockWebServer()
        localServer.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":9,"seq":22}""")
                    path == "/v1/bootstrap" -> {
                        val rawBoot = AgyWireJson.decodeFromString(
                            BootstrapResponse.serializer(),
                            readFixture("bootstrap.json"),
                        )
                        val seeded = rawBoot.sessions.map {
                            if (it.id.value == "sess-1") it.copy(cwd = "/tmp/proj", rev = 8L, mode = PermissionMode.AUTO) else it
                        }
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(AgyWireJson.encodeToString(BootstrapResponse.serializer(), rawBoot.copy(sessions = seeded)))
                    }
                    path.startsWith("/v1/folders/resolve-launch") -> {
                        resolveLaunchCalls.incrementAndGet()
                        MockResponse()
                            .setResponseCode(200)
                            .setBody("""{"kind":"activate_existing","session_id":"sess-1"}""")
                    }
                    path.startsWith("/v1/folders") -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""[{"cwd":"/tmp/proj","display_path":"~/proj","name":"proj","source":"project_root","session_count":1,"last_modified_ms":10}]""")
                    path == "/v1/sessions" && request.method == "POST" -> {
                        val body = request.body.readUtf8()
                        createBodies.add(body)
                        val idx = createdSeq.incrementAndGet()
                        val rev = nextRev.incrementAndGet()
                        MockResponse()
                            .setResponseCode(201)
                            .setBody(
                                """{"id":"sess-new-$idx","rev":$rev,"title":"Untitled session","repo_group":"proj","cwd":"/tmp/proj","mode":"auto"}""",
                            )
                    }
                    path.startsWith("/v1/sessions/sess-new-") -> {
                        val sid = path.removePrefix("/v1/sessions/").substringBefore("?")
                        val rawDet = AgyWireJson.decodeFromString(
                            SessionDetailEnvelope.serializer(),
                            readFixture("session_detail.json"),
                        )
                        val rev = nextRev.get()
                        val det = rawDet.copy(
                            hubEpoch = 9L,
                            snapshotSeq = 23L,
                            summary = rawDet.summary.copy(
                                id = SessionId(sid),
                                rev = rev,
                                cwd = "/tmp/proj",
                                mode = PermissionMode.AUTO,
                            ),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setHeader("x-agy-snapshot-seq", "9:23")
                            .setBody(AgyWireJson.encodeToString(SessionDetailEnvelope.serializer(), det))
                    }
                    path.startsWith("/v1/sessions/sess-1") -> {
                        val rawDet = AgyWireJson.decodeFromString(
                            SessionDetailEnvelope.serializer(),
                            readFixture("session_detail.json"),
                        )
                        val det = rawDet.copy(
                            hubEpoch = 9L,
                            snapshotSeq = 22L,
                            summary = rawDet.summary.copy(cwd = "/tmp/proj", rev = 8L, mode = PermissionMode.AUTO),
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setHeader("x-agy-snapshot-seq", "9:22")
                            .setBody(AgyWireJson.encodeToString(SessionDetailEnvelope.serializer(), det))
                    }
                    path.startsWith("/v1/events") -> MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody(": keepalive\n\n")
                        .setBodyDelay(5, TimeUnit.SECONDS)
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        localServer.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            val coordinator = AgySessionCoordinator(
                scope = scope,
                prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
            )
            coordinator.connect("http://127.0.0.1:${localServer.port}")
            waitUntil {
                coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                    coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
            }

            // 1. Exact path with blank title creates a brand-new session instead of calling resolve-launch
            coordinator.launchOrCreateSession(rawFolderInput = "/tmp/proj", title = null)
            waitUntil {
                createBodies.size == 1 &&
                    coordinator.uiState.value.viewedSessionId == SessionId("sess-new-1")
            }

            // 2. Bare repo name with blank title resolves via /v1/folders and creates another new session
            coordinator.launchOrCreateSession(rawFolderInput = "proj", title = "   ")
            waitUntil {
                createBodies.size == 2 &&
                    coordinator.uiState.value.viewedSessionId == SessionId("sess-new-2")
            }

            assertEquals(0, resolveLaunchCalls.get())
            assertTrue(createBodies.all { it.contains(""""cwd":"/tmp/proj"""") })

            val staleCandidate = listOf(
                io.github.segfawlt.gravityzilla.wire.FolderCandidateDto(
                    cwd = "/home/user/Projects/foo-bar",
                    displayPath = "~/Projects/foo-bar",
                    name = "foo-bar",
                    source = io.github.segfawlt.gravityzilla.wire.FolderSourceDto.PROJECT_ROOT,
                    sessionCount = 0,
                    lastModifiedMs = 0L,
                ),
            )
            assertEquals("foo", resolveNewSessionCwd("foo", null, staleCandidate, allowPartialMatch = false))
            assertEquals("/home/user/Projects/foo-bar", resolveNewSessionCwd("foo", null, staleCandidate, allowPartialMatch = true))
            assertEquals("/home/user", resolveNewSessionCwd("~", null, staleCandidate, allowPartialMatch = true))
            assertEquals("/home/user/other", resolveNewSessionCwd("~/other", null, staleCandidate, allowPartialMatch = true))
            coordinator.close()
        } finally {
            runCatching { localServer.shutdown() }
        }
    }

    @Test
    fun markReadDefersWhileTranscriptHiddenByDrawerOrSettingsAndFlushesOnReveal() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }
        waitUntil { readCalls.size >= 1 }
        val initialReads = readCalls.size

        // Cover transcript (e.g. drawer or Settings open) and deliver a newly completed unread turn
        coordinator.setTranscriptVisible(false)
        val existing = coordinator.uiState.value.replica.sessions[SessionId("sess-1")]!!
        val unreadRev = mockSessionRev.incrementAndGet()
        coordinator.replicaStore.applyEnvelope(
            HubEnvelope(
                hubEpoch = activeEpoch,
                seq = activeSnapshotSeq + 5L,
                payload = HubPayload.SessionUpsert(
                    existing.copy(
                        rev = unreadRev,
                        lastCompletedTurnSeq = activeSnapshotSeq + 5L,
                        lastReadSeq = activeSnapshotSeq,
                        unreadDone = true,
                    ),
                ),
            ),
        )
        Thread.sleep(250L)
        assertEquals(initialReads, readCalls.size)

        // Uncover transcript: deferred markRead must flush once and clear unreadDone
        coordinator.setTranscriptVisible(true)
        waitUntil { readCalls.size == initialReads + 1 }
        assertEquals(activeSnapshotSeq + 5L, readCalls.last().upToSeq)
        waitUntil { coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.unreadDone == false }
        coordinator.close()
    }

    @Test
    fun patchSessionModelOn409RevMismatchRefreshesLatestAndRetriesOnceCleanly() {
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1") &&
                readCalls.isNotEmpty()
        }

        failNextModelRevMismatchAt = 25L
        coordinator.patchSessionModel(modelId = "gemini-2.5-pro")
        waitUntil {
            modelPatchCalls.size == 2 &&
                coordinator.uiState.value.replica.sessions[SessionId("sess-1")]?.rev == 26L
        }
        assertEquals(25L, modelPatchCalls[1].second.expectedRev)
        assertNull(coordinator.uiState.value.snackbarMessage)

        failNextModelQuotaZero = true
        coordinator.patchSessionModel(modelId = "gemini-2.5-pro")
        waitUntil {
            modelPatchCalls.size == 3 &&
                coordinator.uiState.value.snackbarMessage?.contains("quota_zero") == true
        }
        assertFalse(coordinator.uiState.value.replica.sessions.containsKey(SessionId("")))
        Thread.sleep(150L)
        assertEquals(3, modelPatchCalls.size)
        coordinator.close()
    }

    @Test
    fun submitBtwPromptBeforeHydrationHydratesExistingTabWithoutSpawningDuplicate() {
        detailBtwTabsOverride = listOf(
            BtwTab(id = "btw-1", index = 1, modelName = "gemini", messages = emptyList(), working = false),
        )
        detailDelayMs = 250L
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil { coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE }
        assertNull(coordinator.uiState.value.replica.activeDetail)

        coordinator.updateBtwDraft("Ask early")
        coordinator.submitBtwPrompt()
        waitUntil {
            btwActionCalls.size == 1 &&
                coordinator.uiState.value.currentBtwDraft() == ""
        }
        val prompt = btwActionCalls.single() as BtwActionRequest.Prompt
        assertEquals("btw-1", prompt.tabId)
        assertEquals("Ask early", prompt.text)
        val tab = coordinator.uiState.value.replica.activeDetail?.btwTabs?.single()
        assertEquals("btw-1", tab?.id)
        assertEquals(true, tab?.working)
        coordinator.close()
    }

    @Test
    fun runBtwActionPromptRecoversFrom404StaleTabWithoutLosingDraft() {
        detailBtwTabsOverride = listOf(
            BtwTab(id = "btw-2", index = 2, modelName = "gemini", messages = emptyList(), working = false),
        )
        val coordinator = AgySessionCoordinator(
            scope = scope,
            prefs = InMemoryPrefsRepository(SavedClientPrefs(viewedSessionId = "sess-1")),
        )
        coordinator.connect("http://127.0.0.1:${server.port}")
        waitUntil {
            coordinator.uiState.value.connectionStatus == ConnectionStatus.LIVE &&
                coordinator.uiState.value.replica.activeDetail?.summary?.id == SessionId("sess-1")
        }

        failNextBtwPrompt404 = true
        coordinator.updateBtwDraft("Recover me")
        coordinator.runBtwAction(
            BtwActionRequest.Prompt(tabId = "btw-1", text = "Recover me"),
            submittedDraft = "Recover me",
        )
        waitUntil { btwActionCalls.size == 2 }
        assertEquals("btw-1", (btwActionCalls[0] as BtwActionRequest.Prompt).tabId)
        assertEquals("btw-2", (btwActionCalls[1] as BtwActionRequest.Prompt).tabId)
        waitUntil {
            coordinator.uiState.value.currentBtwDraft() == "" &&
                coordinator.uiState.value.replica.activeDetail?.activeBtwTab == "btw-2"
        }
        assertNull(coordinator.uiState.value.snackbarMessage)
        coordinator.close()
    }
}

