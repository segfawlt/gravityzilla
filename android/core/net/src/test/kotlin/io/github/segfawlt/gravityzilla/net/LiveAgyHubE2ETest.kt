package io.github.segfawlt.gravityzilla.net

import io.github.segfawlt.gravityzilla.replica.ReplicaStore
import io.github.segfawlt.gravityzilla.replica.parseSnapshotCursorHeader
import io.github.segfawlt.gravityzilla.wire.CreateSessionRequest
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.HubPayload
import io.github.segfawlt.gravityzilla.wire.PatchTriageRequest
import io.github.segfawlt.gravityzilla.wire.TriState
import java.io.File
import java.net.ServerSocket
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermissions
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import okhttp3.ConnectionPool
import okhttp3.OkHttpClient
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test

class LiveAgyHubE2ETest {
    private var scratchDir: File? = null
    private var hubProcess: Process? = null
    private var port: Int = 0

    @Before
    fun setUp() {
        val binPath = System.getenv("AGY_HUB_BIN")?.trim().orEmpty()
        assumeTrue("AGY_HUB_BIN not set; skipping live agy-hub daemon test", binPath.isNotEmpty())
        val binFile = File(binPath)
        assumeTrue("AGY_HUB_BIN does not exist: $binPath", binFile.canExecute())

        val dir = Files.createTempDirectory(
            "agy-live-e2e-",
            PosixFilePermissions.asFileAttribute(PosixFilePermissions.fromString("rwx------")),
        ).toFile()
        scratchDir = dir

        val binDir = File(dir, "bin").apply { mkdirs() }
        val homeDir = File(dir, "home").apply { mkdirs() }
        val stateDir = File(dir, "state").apply { mkdirs() }
        val runDir = File(dir, "run").apply { mkdirs() }
        File(dir, "project/.git").mkdirs()

        val mockTailscale = File(binDir, "tailscale")
        mockTailscale.writeText(
            """
            #!/usr/bin/env bash
            set -euo pipefail
            if [[ "${'$'}{1:-}" == "status" ]]; then
              printf '{"Self":{"UserID":1},"User":{"1":{"LoginName":"owner@tailnet"}}}\n'
              exit 0
            fi
            if [[ "${'$'}{1:-}" == "whois" ]]; then
              printf '{"UserProfile":{"LoginName":"owner@tailnet"}}\n'
              exit 0
            fi
            exit 1
            """.trimIndent() + "\n",
        )
        mockTailscale.setExecutable(true)

        port = ServerSocket(0).use { it.localPort }

        val pb = ProcessBuilder(binFile.absolutePath)
            .directory(dir)
            .redirectErrorStream(true)
            .redirectOutput(File(dir, "agy-hub.log"))
        val env = pb.environment()
        env["HOME"] = homeDir.absolutePath
        env["XDG_STATE_HOME"] = stateDir.absolutePath
        env["XDG_RUNTIME_DIR"] = runDir.absolutePath
        env["XDG_DATA_HOME"] = File(dir, "data").apply { mkdirs() }.absolutePath
        env["AGY_HUB_TCP_BIND"] = "127.0.0.1:$port"
        env["PATH"] = "${binDir.absolutePath}:${env["PATH"].orEmpty()}"

        hubProcess = pb.start()
    }

    @After
    fun tearDown() {
        hubProcess?.let { proc ->
            proc.destroy()
            if (!proc.waitFor(3, TimeUnit.SECONDS)) {
                proc.destroyForcibly()
            }
        }
        scratchDir?.deleteRecursively()
    }

    private fun buildTailscaleClient(
        loginHeader: String? = "owner@tailnet",
        funnelHeader: String? = null,
    ): AgyRemoteClient {
        val pool = ConnectionPool(5, 5, TimeUnit.MINUTES)
        val ok = OkHttpClient.Builder()
            .connectionPool(pool)
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(15, TimeUnit.SECONDS)
            .addInterceptor { chain ->
                val b = chain.request().newBuilder()
                if (loginHeader != null) {
                    b.header("Tailscale-User-Login", loginHeader)
                }
                if (funnelHeader != null) {
                    b.header("Tailscale-Funnel-Request", funnelHeader)
                }
                chain.proceed(b.build())
            }
            .build()
        return AgyRemoteClient(
            baseUrl = "http://127.0.0.1:$port",
            sharedPool = pool,
            baseClientOverride = ok,
        )
    }

    @Test
    fun realAgyHubEnforcesTailscaleAuthAndDrivesFullMobileLifecycle() = runBlocking {
        val ownerClient = buildTailscaleClient(loginHeader = "owner@tailnet")

        // Poll /v1/health until daemon binds loopback port
        var healthy = false
        val deadline = System.currentTimeMillis() + 8_000L
        while (System.currentTimeMillis() < deadline) {
            val res = runCatching { ownerClient.health() }
            if (res.isSuccess && res.getOrThrow().ok) {
                healthy = true
                break
            }
            Thread.sleep(50L)
        }
        assertTrue("agy-hub failed to become healthy on 127.0.0.1:$port", healthy)

        // 1. Tailscale Funnel header and non-owner login MUST fail with 403 TailscaleIdentityRejected
        val funnelClient = buildTailscaleClient(loginHeader = "owner@tailnet", funnelHeader = "true")
        try {
            funnelClient.bootstrap()
            fail("Expected Funnel request to be rejected with 403")
        } catch (expected: AgyHttpException.TailscaleIdentityRejected) {
            assertEquals(403, expected.statusCode)
        }

        val intruderClient = buildTailscaleClient(loginHeader = "intruder@tailnet")
        try {
            intruderClient.bootstrap()
            fail("Expected non-owner Tailscale login to be rejected with 403")
        } catch (expected: AgyHttpException.TailscaleIdentityRejected) {
            assertEquals(403, expected.statusCode)
        }

        // 2. Bootstrap + live SSE stream over shared ConnectionPool
        val store = ReplicaStore()
        val boot = ownerClient.bootstrap()
        store.applyBootstrap(boot)
        assertTrue(boot.hubEpoch >= 1L)

        val sseOpenLatch = CountDownLatch(1)
        val liveEvents = CopyOnWriteArrayList<HubEnvelope>()
        val sseHandle = ownerClient.openEventsStream(
            sinceCursor = store.current().sseCursor(),
            listener = object : AgySseListener {
                override fun onOpen() {
                    sseOpenLatch.countDown()
                }

                override fun onEnvelope(envelope: HubEnvelope, eventId: String?) {
                    liveEvents.add(envelope)
                    store.applyEnvelope(envelope, nowMs = System.currentTimeMillis())
                }

                override fun onFailure(error: Throwable, httpStatus: Int?) = Unit
            },
        )
        assertTrue("SSE stream did not open", sseOpenLatch.await(5, TimeUnit.SECONDS))

        // 3. Create session in project dir & observe live SSE SessionUpsert + x-agy-snapshot-seq
        val projectPath = File(scratchDir!!, "project").absolutePath
        val created = ownerClient.createSession(
            CreateSessionRequest(
                cwd = projectPath,
                title = "Mobile E2E session",
                organizerTriage = true, // client clamps to false so remote_tcp accepts it
            ),
        )
        assertEquals("Mobile E2E session", created.title)
        assertFalse(created.organizerTriage)

        store.beginHydration(created.id)
        val detailFetch = ownerClient.getSession(created.id.value, limit = 50)
        assertNotNull(parseSnapshotCursorHeader(detailFetch.headerSnapshotSeq))
        assertTrue(
            store.finishHydration(
                envelope = detailFetch.envelope,
                headerCursor = detailFetch.headerSnapshotSeq,
                nowMs = System.currentTimeMillis(),
            ),
        )

        // 4. Tri-state PATCH /triage (Set -> Unchanged+Park -> Clear -> 409 Conflict)
        val setRes = ownerClient.patchTriage(
            created.id.value,
            PatchTriageRequest(
                expectedTriageRev = created.triage.rev,
                cluster = TriState.Set("mobile-e2e"),
            ),
        ) as TriagePatchResult.Applied
        assertEquals("mobile-e2e", setRes.summary.triage.cluster)

        val parkKeepCluster = ownerClient.patchTriage(
            created.id.value,
            PatchTriageRequest(
                expectedTriageRev = setRes.summary.triage.rev,
                parked = true,
                cluster = TriState.Unchanged,
            ),
        ) as TriagePatchResult.Applied
        assertEquals("mobile-e2e", parkKeepCluster.summary.triage.cluster)
        assertTrue(parkKeepCluster.summary.lifecycle.isParked)

        val clearCluster = ownerClient.patchTriage(
            created.id.value,
            PatchTriageRequest(
                expectedTriageRev = parkKeepCluster.summary.triage.rev,
                parked = false,
                cluster = TriState.Clear,
            ),
        ) as TriagePatchResult.Applied
        assertNull(clearCluster.summary.triage.cluster)
        assertFalse(clearCluster.summary.lifecycle.isParked)

        val conflictRes = ownerClient.patchTriage(
            created.id.value,
            PatchTriageRequest(
                expectedTriageRev = created.triage.rev,
                parked = true,
            ),
        )
        assertTrue(conflictRes is TriagePatchResult.Conflict)
        assertEquals(
            clearCluster.summary.triage.rev,
            (conflictRes as TriagePatchResult.Conflict).latest.triage.rev,
        )

        // 5. Rename, markRead, folders, catalog pin/unpin with slash model ID, archive/unarchive
        val renamed = ownerClient.renameSession(created.id.value, "Renamed on Android")
        assertEquals("Renamed on Android", renamed.title)

        val marked = ownerClient.markSessionRead(created.id.value, detailFetch.envelope.snapshotSeq)
        assertFalse(marked.unreadDone)

        val folders = ownerClient.getFolders(cwd = projectPath)
        assertTrue(folders.isNotEmpty())

        val pinned = ownerClient.pinModel("antigravity/gemini-2.5-pro")
        assertTrue(pinned.contains("antigravity/gemini-2.5-pro"))
        val unpinned = ownerClient.unpinModel("antigravity/gemini-2.5-pro")
        assertFalse(unpinned.contains("antigravity/gemini-2.5-pro"))

        val archived = ownerClient.archiveSession(created.id.value)
        assertTrue(archived.lifecycle.isArchived)
        val restored = ownerClient.unarchiveSession(created.id.value)
        assertTrue(restored.lifecycle.isActive)

        // Confirm live SSE delivered SessionUpsert events over the shared pool
        val eventWaitDeadline = System.currentTimeMillis() + 3_000L
        while (System.currentTimeMillis() < eventWaitDeadline &&
            liveEvents.none { it.payload is HubPayload.SessionUpsert }
        ) {
            Thread.sleep(25L)
        }
        assertTrue(liveEvents.any { it.payload is HubPayload.SessionUpsert })

        sseHandle.close()
    }
}
