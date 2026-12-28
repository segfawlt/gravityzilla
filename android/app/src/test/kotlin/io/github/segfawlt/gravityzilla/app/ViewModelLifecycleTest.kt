package io.github.segfawlt.gravityzilla.app

import io.github.segfawlt.gravityzilla.replica.ReplicaEffect
import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import io.github.segfawlt.gravityzilla.wire.BootstrapResponse
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.MarkReadRequest
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import io.github.segfawlt.gravityzilla.wire.TriState
import java.io.File
import java.net.InetAddress
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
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

    @Volatile
    private var failNextPrompt: Boolean = false

    @Volatile
    private var activeEpoch: Long = 9L

    @Volatile
    private var activeSnapshotSeq: Long = 22L

    @Before
    fun setUp() {
        readCalls.clear()
        promptCalls.clear()
        failNextPrompt = false
        activeEpoch = 9L
        activeSnapshotSeq = 22L
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                return when {
                    path == "/v1/health" -> MockResponse()
                        .setResponseCode(200)
                        .setBody("""{"ok":true,"status":"ok","hub_epoch":$activeEpoch,"seq":$activeSnapshotSeq}""")

                    path == "/v1/bootstrap" -> {
                        val rawBoot = AgyWireJson.decodeFromString(
                            BootstrapResponse.serializer(),
                            readFixture("bootstrap.json"),
                        )
                        val adjustedSessions = if (activeEpoch != 9L) {
                            rawBoot.sessions.map {
                                it.copy(lastCompletedTurnSeq = 1L, lastReadSeq = 1L, unreadDone = false)
                            }
                        } else {
                            rawBoot.sessions
                        }
                        val boot = rawBoot.copy(
                            hubEpoch = activeEpoch,
                            snapshotSeq = activeSnapshotSeq,
                            sessions = adjustedSessions,
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(AgyWireJson.encodeToString(BootstrapResponse.serializer(), boot))
                    }

                    path.startsWith("/v1/sessions/sess-1/read") -> {
                        val parsed = AgyWireJson.decodeFromString(
                            MarkReadRequest.serializer(),
                            request.body.readUtf8(),
                        )
                        readCalls.add(parsed)
                        MockResponse()
                            .setResponseCode(200)
                            .setBody(
                                """{"id":"sess-1","rev":8,"title":"Auth refactor","repo_group":"gravityzilla","cwd":"/tmp","last_completed_turn_seq":${parsed.upToSeq},"last_read_seq":${parsed.upToSeq},"unread_done":false,"triage":{"rev":4,"cluster":"mobile"}}""",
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
                        val adjSummary = if (activeEpoch != 9L) {
                            rawDet.summary.copy(lastCompletedTurnSeq = 1L, lastReadSeq = 1L, unreadDone = false)
                        } else {
                            rawDet.summary
                        }
                        val detail = rawDet.copy(
                            hubEpoch = activeEpoch,
                            snapshotSeq = activeSnapshotSeq,
                            summary = adjSummary,
                        )
                        MockResponse()
                            .setResponseCode(200)
                            .setHeader("x-agy-snapshot-seq", "$activeEpoch:$activeSnapshotSeq")
                            .setBody(AgyWireJson.encodeToString(SessionDetailEnvelope.serializer(), detail))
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
        first.setAppTheme(io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight)
        first.setAppearanceColorScheme(io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light)
        first.setTranscriptVerbosity(io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact)
        waitUntil {
            val saved = runBlocking { prefs.loadOnce() }
            saved.appTheme == io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight &&
                saved.appearanceColorScheme == io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light &&
                saved.transcriptVerbosity == io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact
        }
        first.close()

        val second = AgySessionCoordinator(scope = scope, prefs = prefs)
        waitUntil {
            second.uiState.value.appTheme == io.github.segfawlt.gravityzilla.ui.AppTheme.TokyoNight &&
                second.uiState.value.appearanceColorScheme == io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme.Light &&
                second.uiState.value.transcriptVerbosity == io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity.Compact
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
}
