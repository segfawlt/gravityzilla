package io.github.segfawlt.gravityzilla.net

import io.github.segfawlt.gravityzilla.wire.CasOutcome
import io.github.segfawlt.gravityzilla.wire.CreateSessionRequest
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.PatchSessionModelRequest
import io.github.segfawlt.gravityzilla.wire.PatchTriageRequest
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.TriState
import java.nio.file.Files
import java.nio.file.Paths
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class AgyRemoteClientTest {
    private lateinit var server: MockWebServer

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun readFixture(name: String): String {
        val candidates = listOf(
            Paths.get("..", "..", "..", "shared", "wire-fixtures", name),
            Paths.get("..", "shared", "wire-fixtures", name),
            Paths.get("shared", "wire-fixtures", name),
        )
        val path = candidates.first { Files.exists(it) }
        return Files.readString(path)
    }

    @Test
    fun urlNormalizerDefaultsToHttpsPort9443AndRejectsBasicAuthAndRemoteCleartext() {
        assertEquals(
            "https://archlinux.tail2deb33.ts.net:9443",
            normalizeHubBaseUrl("archlinux.tail2deb33.ts.net/").getOrThrow(),
        )
        assertEquals(
            "http://127.0.0.1:8788",
            normalizeHubBaseUrl("http://127.0.0.1:8788/").getOrThrow(),
        )
        assertTrue(normalizeHubBaseUrl("https://user:secret@host.ts.net:9443").isFailure)
        assertTrue(normalizeHubBaseUrl("http://archlinux.tail2deb33.ts.net:9443").isFailure)
        assertEquals(
            "http://[::1]:8788",
            normalizeHubBaseUrl("http://[::1]:8788/").getOrThrow(),
        )
        assertEquals(
            "https://archlinux.tail2deb33.ts.net:9443/sub?filter=rev:123",
            normalizeHubBaseUrl("https://archlinux.tail2deb33.ts.net/sub?filter=rev:123").getOrThrow(),
        )
    }

    @Test
    fun sharedConnectionPoolSseZeroReadTimeoutAndRemoteGuardsHold() = runBlocking {
        val client = AgyRemoteClient(server.url("/").toString())

        // Review Focus #5: REST and SSE clients MUST share the exact ConnectionPool instance
        assertSame(client.restClient.connectionPool, client.sseClient.connectionPool)
        assertEquals(0, client.sseClient.readTimeoutMillis)
        assertTrue(client.restClient.readTimeoutMillis > 0)

        // 1. POST /v1/sessions must force organizer_triage=false on remote surface
        server.enqueue(
            MockResponse()
                .setResponseCode(201)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"id":"sess-new","rev":1,"title":"New","repo_group":"gz","cwd":"/tmp"}"""),
        )
        val created = client.createSession(
            CreateSessionRequest(cwd = "/tmp", organizerTriage = true),
        )
        assertEquals(SessionId("sess-new"), created.id)
        val createReq = server.takeRequest()
        assertEquals("/v1/sessions", createReq.path)
        assertTrue(createReq.body.readUtf8().contains("\"organizer_triage\":false"))

        // 2. GET /v1/sessions/{id} extracts x-agy-snapshot-seq header (Review Focus #1)
        server.enqueue(
            MockResponse()
                .setResponseCode(200)
                .setHeader("Content-Type", "application/json")
                .setHeader("x-agy-snapshot-seq", "9:25")
                .setBody(readFixture("session_detail.json")),
        )
        val fetched = client.getSession("sess-1", limit = 50)
        assertEquals("9:25", fetched.headerSnapshotSeq)
        assertEquals(SessionId("sess-1"), fetched.envelope.summary.id)
        assertEquals("/v1/sessions/sess-1?limit=50", server.takeRequest().path)

        // 3. PATCH /v1/sessions/{id}/triage decodes 409 Conflict body into TriagePatchResult.Conflict
        server.enqueue(
            MockResponse()
                .setResponseCode(409)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"id":"sess-1","rev":8,"title":"Latest","repo_group":"gz","cwd":"/tmp","triage":{"rev":9}}"""),
        )
        val conflict = client.patchTriage(
            "sess-1",
            PatchTriageRequest(expectedTriageRev = 4L, parked = true, cluster = TriState.Unchanged),
        )
        assertTrue(conflict is TriagePatchResult.Conflict)
        assertEquals(9L, (conflict as TriagePatchResult.Conflict).latest.triage.rev)
        val triageBody = server.takeRequest().body.readUtf8()
        assertFalse(triageBody.contains("\"cluster\""))

        // 4. CAS 200 / 409 / 410 outcomes on dialogs, elicitations, and toasts
        server.enqueue(MockResponse().setResponseCode(200).setBody("""{"outcome":"applied"}"""))
        server.enqueue(MockResponse().setResponseCode(409).setBody("""{"outcome":"conflict"}"""))
        server.enqueue(MockResponse().setResponseCode(410).setBody("""{"outcome":"gone"}"""))
        assertEquals(CasOutcome.APPLIED, client.replyDialog("dlg-1", "allow_once"))
        assertEquals(CasOutcome.CONFLICT, client.replyDialog("dlg-1", "deny"))
        assertEquals(CasOutcome.GONE, client.toastAction("toast-1", "undo", "tok"))
        repeat(3) { server.takeRequest() }

        // 5. Percent-encoded slash model IDs on /v1/catalog/pins/{*model_id}
        server.enqueue(
            MockResponse()
                .setResponseCode(200)
                .setBody("""{"pinned_model_ids":["antigravity/gemini-2.5-pro"]}"""),
        )
        val pins = client.pinModel("antigravity/gemini-2.5-pro")
        assertEquals(listOf("antigravity/gemini-2.5-pro"), pins)
        val pinReq = server.takeRequest()
        assertEquals("PUT", pinReq.method)
        assertEquals("/v1/catalog/pins/antigravity%2Fgemini-2.5-pro", pinReq.path)
    }

    @Test
    fun sseStreamSendsCursorAndDeliversHubEnvelopes() {
        val client = AgyRemoteClient(server.url("/").toString())
        val ssePayload = """{"hub_epoch":9,"seq":23,"payload":{"type":"turn_delta","session_id":"sess-1","message_id":"a-1","text_delta":"hello"}}"""
        server.enqueue(
            MockResponse()
                .setResponseCode(200)
                .setHeader("Content-Type", "text/event-stream")
                .setBody("id: 9:23\ndata: $ssePayload\n\n"),
        )

        val latch = CountDownLatch(1)
        var received: HubEnvelope? = null
        var receivedId: String? = null
        val handle = client.openEventsStream(
            sinceCursor = "9:22",
            listener = object : AgySseListener {
                override fun onEnvelope(envelope: HubEnvelope, eventId: String?) {
                    received = envelope
                    receivedId = eventId
                    latch.countDown()
                }

                override fun onFailure(error: Throwable, httpStatus: Int?) {
                    latch.countDown()
                }
            },
        )

        assertTrue(latch.await(5, TimeUnit.SECONDS))
        handle.close()

        val recorded = server.takeRequest(2, TimeUnit.SECONDS)!!
        assertEquals("/v1/events?since=9%3A22", recorded.path)
        assertEquals("9:22", recorded.getHeader("Last-Event-ID"))
        assertEquals("9:23", receivedId)
        assertTrue(received?.payload is HubPayload.TurnDelta)
    }

    @Test
    fun casPostThrowsOnMalformed200BodyInsteadOfFakingApplied() = runBlocking {
        val client = AgyRemoteClient(server.url("/").toString())
        server.enqueue(
            MockResponse()
                .setResponseCode(200)
                .setHeader("Content-Type", "text/html")
                .setBody("<html>proxy</html>"),
        )
        val result = runCatching { client.replyDialog("dlg-bad", "allow_once") }
        assertTrue(
            "Expected SerializationException on malformed HTTP 200 CAS body, got: $result",
            result.exceptionOrNull() is kotlinx.serialization.SerializationException,
        )
    }

    @Test
    fun patchModelDecodes409ConflictWithLatestAndQuotaZeroWithoutLatest() = runBlocking {
        val client = AgyRemoteClient(server.url("/").toString())
        server.enqueue(
            MockResponse()
                .setResponseCode(409)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"rev_mismatch","latest":{"id":"sess-1","rev":25,"title":"T","repo_group":"gz","cwd":"/tmp"}}"""),
        )
        val revErr = runCatching {
            client.patchModel("sess-1", PatchSessionModelRequest(expectedRev = 8L, modelId = "m2"))
        }.exceptionOrNull() as AgyHttpException.Conflict
        assertEquals(409, revErr.statusCode)
        assertEquals("rev_mismatch", revErr.errorCode)
        assertEquals(25L, revErr.latest?.rev)
        server.takeRequest()

        server.enqueue(
            MockResponse()
                .setResponseCode(409)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"quota_zero","model_id":"m2"}"""),
        )
        val quotaErr = runCatching {
            client.patchModel("sess-1", PatchSessionModelRequest(expectedRev = 25L, modelId = "m2"))
        }.exceptionOrNull() as AgyHttpException.Conflict
        assertEquals(409, quotaErr.statusCode)
        assertEquals("quota_zero", quotaErr.errorCode)
        assertEquals(null, quotaErr.latest)
        server.takeRequest()

        server.enqueue(
            MockResponse()
                .setResponseCode(409)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":{"message":"proxy conflict"},"reason":["nested"]}"""),
        )
        val nestedErr = runCatching {
            client.patchModel("sess-1", PatchSessionModelRequest(expectedRev = 25L, modelId = "m2"))
        }.exceptionOrNull() as AgyHttpException.Conflict
        assertEquals(409, nestedErr.statusCode)
        assertEquals(null, nestedErr.errorCode)
        assertEquals(null, nestedErr.latest)
        assertEquals("PATCH", server.takeRequest().method)
    }
}

