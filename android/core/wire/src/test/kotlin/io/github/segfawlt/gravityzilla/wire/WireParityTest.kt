package io.github.segfawlt.gravityzilla.wire

import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WireParityTest {
    private fun fixturePath(name: String): Path {
        val candidates = listOf(
            Paths.get("..", "..", "..", "shared", "wire-fixtures", name),
            Paths.get("..", "shared", "wire-fixtures", name),
            Paths.get("shared", "wire-fixtures", name),
        )
        return candidates.firstOrNull { Files.exists(it) }
            ?: error("Missing shared/wire-fixtures/$name from cwd=${Paths.get("").toAbsolutePath()}")
    }

    private fun readFixture(name: String): String =
        Files.readString(fixturePath(name))

    @Test
    fun bootstrapAndDetailFixturesDeserializeCleanly() {
        val boot = AgyWireJson.decodeFromString(BootstrapResponse.serializer(), readFixture("bootstrap.json"))
        assertEquals(9L, boot.hubEpoch)
        assertEquals(20L, boot.snapshotSeq)
        assertEquals(3, boot.sessions.size)
        assertTrue(boot.webChats.isEmpty())
        assertEquals("ship mobile session control", boot.sessions[0].marginPreview.goal)
        assertEquals(1, boot.sessions[0].marginPreview.stepsDone)
        assertEquals(2, boot.sessions[0].marginPreview.stepsTotal)
        assertEquals("antigravity/gemini-2.5-pro", boot.models[0].canonicalKey())
        assertEquals("gemini-web/carbon:tasks", boot.models[1].canonicalKey())

        val detail = AgyWireJson.decodeFromString(
            SessionDetailEnvelope.serializer(),
            readFixture("session_detail.json"),
        )
        assertEquals(9L, detail.hubEpoch)
        assertEquals(22L, detail.snapshotSeq)
        assertEquals(2, detail.messages.size)
        assertEquals(1, detail.btwTabs.size)
        assertEquals("btw-1", detail.activeBtwTab)
        assertTrue(detail.hasOlder)
        assertEquals("ship mobile session control", detail.fullMargin.wants)
    }

    @Test
    fun marginSummaryFixtureDeserializesAndProjectsPreview() {
        val margin = AgyWireJson.decodeFromString(MarginSummary.serializer(), readFixture("margin_summary.json"))
        val preview = margin.toPreview()
        assertEquals("ship mobile session control", preview.goal)
        assertEquals("aligned", preview.stance)
        assertEquals("hydrate safely", preview.takeLabel)
        assertEquals("needs_input", preview.outcomeKind)
        assertEquals(1, preview.stepsDone)
        assertEquals(2, preview.stepsTotal)
        assertEquals(1, preview.diagErrors)
        assertTrue(preview.watchdogOk)
    }

    @Test
    fun patchTriageClusterDistinguishesOmittedNullAndValue() {
        val list = AgyWireJson.decodeFromString(
            ListSerializer(PatchTriageRequest.serializer()),
            readFixture("triage_patch_variants.json"),
        )
        assertEquals(3, list.size)
        assertEquals(TriState.Unchanged, list[0].cluster)
        assertEquals(TriState.Clear, list[1].cluster)
        assertEquals(TriState.Set("mobile"), list[2].cluster)

        val encodedUnchanged = AgyWireJson.encodeToString(PatchTriageRequest.serializer(), list[0])
        assertFalse(encodedUnchanged.contains("\"cluster\""))

        val encodedClear = AgyWireJson.encodeToString(PatchTriageRequest.serializer(), list[1])
        assertTrue(encodedClear.contains("\"cluster\":null"))

        val encodedSet = AgyWireJson.encodeToString(PatchTriageRequest.serializer(), list[2])
        assertTrue(encodedSet.contains("\"cluster\":\"mobile\""))
    }

    @Test
    fun sseTraceCasBtwAndDialogFixturesRoundtrip() {
        val envelopes = AgyWireJson.decodeFromString(
            ListSerializer(HubEnvelope.serializer()),
            readFixture("sse_hydration_trace.json"),
        )
        assertEquals(8, envelopes.size)
        assertEquals("9:21", envelopes[0].sseId())
        assertTrue(envelopes.last().payload is HubPayload.SnapshotRequired)

        val casRoot = AgyWireJson.parseToJsonElement(readFixture("cas_outcomes.json")).jsonObject
        assertEquals(
            CasOutcome.APPLIED,
            AgyWireJson.decodeFromJsonElement(CasOutcomeEnvelope.serializer(), casRoot.getValue("applied")).outcome,
        )
        assertEquals(
            CasOutcome.CONFLICT,
            AgyWireJson.decodeFromJsonElement(CasOutcomeEnvelope.serializer(), casRoot.getValue("conflict")).outcome,
        )
        assertEquals(
            CasOutcome.GONE,
            AgyWireJson.decodeFromJsonElement(CasOutcomeEnvelope.serializer(), casRoot.getValue("gone")).outcome,
        )

        val btwRoot = AgyWireJson.parseToJsonElement(readFixture("btw_trace.json")).jsonObject
        val btwReqs = btwRoot.getValue("requests").jsonArray.map {
            AgyWireJson.decodeFromJsonElement(BtwActionRequest.serializer(), it)
        }
        assertEquals(8, btwReqs.size)
        assertTrue(btwReqs[0] is BtwActionRequest.NewTab)
        assertTrue(btwReqs[2] is BtwActionRequest.Prompt)
        val btwResp = AgyWireJson.decodeFromJsonElement(
            BtwActionResponse.serializer(),
            btwRoot.getValue("response"),
        )
        assertEquals("btw-1", btwResp.activeTab)

        val dlgRoot = AgyWireJson.parseToJsonElement(readFixture("dialogs_elicitations.json")).jsonObject
        val elic = AgyWireJson.decodeFromJsonElement(
            ElicitationRequest.serializer(),
            dlgRoot.getValue("elicitation_request"),
        )
        assertEquals(4, elic.fields.size)
        val launchActions = dlgRoot.getValue("launch_actions").jsonArray.map {
            AgyWireJson.decodeFromJsonElement(LaunchCwdAction.serializer(), it)
        }
        assertEquals(LaunchCwdAction.KeepBootstrap, launchActions[0])
        assertEquals(LaunchCwdAction.ActivateExisting("sess-1"), launchActions[1])
        assertEquals(
            LaunchCwdAction.CreateIn("/home/segfawlt/Projects/gravityzilla", "sess-0"),
            launchActions[2],
        )
    }

    @Test
    fun folderInputParserAndBucketDerivationMatchRust() {
        assertEquals(
            ParsedFolderInput("/tmp/node_modules/@scope/pkg", null),
            parseFolderInput("/tmp/node_modules/@scope/pkg"),
        )
        assertEquals(
            ParsedFolderInput("~/code/app", "feat-1"),
            parseFolderInput("~/code/app @feat-1"),
        )
        assertEquals(
            ParsedFolderInput("~/code/app", "feat-2"),
            parseFolderInput("~/code/app -w feat-2"),
        )
        assertNull(
            deriveTriageBucketWithOutcome(
                lifecycle = LifecycleStateDto.Archived(1000L, true),
                phase = SessionPhase.WORKING,
                hasPendingPrompt = true,
                unreadDone = true,
                hasBgTasks = true,
                alert = null,
            ),
        )
        assertEquals(
            TriageBucket.NEEDS_DECISION,
            deriveTriageBucketWithOutcome(
                lifecycle = LifecycleStateDto.Active(1, parked = false),
                phase = SessionPhase.IDLE,
                hasPendingPrompt = false,
                unreadDone = false,
                hasBgTasks = false,
                alert = null,
                outcomeKind = "needs_input",
            ),
        )
        val remoteCreate = CreateSessionRequest(cwd = "/tmp/p", organizerTriage = true).forRemoteSurface()
        assertFalse(remoteCreate.organizerTriage)
    }
}
