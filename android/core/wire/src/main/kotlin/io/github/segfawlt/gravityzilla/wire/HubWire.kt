package io.github.segfawlt.gravityzilla.wire

import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.descriptors.buildClassSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonDecoder
import kotlinx.serialization.json.JsonEncoder
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long

@Serializable
enum class FolderSourceDto {
    @SerialName("current") CURRENT,
    @SerialName("session") SESSION,
    @SerialName("project_root") PROJECT_ROOT,
    @SerialName("path") PATH,
}

@Serializable
data class FolderCandidateDto(
    val cwd: String,
    @SerialName("display_path") val displayPath: String,
    val name: String,
    val source: FolderSourceDto,
    @SerialName("session_count") val sessionCount: Int,
    @SerialName("last_modified_ms") val lastModifiedMs: Long,
    @SerialName("recent_titles") val recentTitles: List<String> = emptyList(),
    val markers: List<String> = emptyList(),
)

data class ParsedFolderInput(
    val pathQuery: String,
    val worktreeSlug: String? = null,
)

fun isValidWorktreeSlug(slug: String): Boolean =
    slug.isNotEmpty() &&
        slug.none { it.isWhitespace() || it.isISOControl() } &&
        !slug.contains('/') &&
        !slug.contains('\\') &&
        !slug.contains("..")

fun parseFolderInput(raw: String): ParsedFolderInput {
    val trimmedEnd = raw.trimEnd()
    val lastWsIdx = trimmedEnd.indexOfLast { it.isWhitespace() }
    if (lastWsIdx >= 0) {
        val beforeLast = trimmedEnd.substring(0, lastWsIdx)
        val lastTok = trimmedEnd.substring(lastWsIdx + 1)
        if (lastTok.startsWith("@")) {
            val slug = lastTok.removePrefix("@")
            if (isValidWorktreeSlug(slug)) {
                return ParsedFolderInput(
                    pathQuery = beforeLast.trim(),
                    worktreeSlug = slug,
                )
            }
        }
        val beforeTrimmed = beforeLast.trimEnd()
        val secondWsIdx = beforeTrimmed.indexOfLast { it.isWhitespace() }
        if (isValidWorktreeSlug(lastTok) && secondWsIdx >= 0) {
            val pathPart = beforeTrimmed.substring(0, secondWsIdx)
            val flag = beforeTrimmed.substring(secondWsIdx + 1)
            if (flag == "-w") {
                return ParsedFolderInput(
                    pathQuery = pathPart.trim(),
                    worktreeSlug = lastTok,
                )
            }
        }
    }
    return ParsedFolderInput(pathQuery = raw.trim(), worktreeSlug = null)
}

@Serializable
data class ResolveLaunchCwdRequest(
    val cwd: String,
)

@Serializable(with = LaunchCwdActionSerializer::class)
sealed class LaunchCwdAction {
    data object KeepBootstrap : LaunchCwdAction()
    data class ActivateExisting(val sessionId: String) : LaunchCwdAction()
    data class CreateIn(
        val cwd: String,
        val archiveIdleHomeId: String? = null,
    ) : LaunchCwdAction()
}

object LaunchCwdActionSerializer : KSerializer<LaunchCwdAction> {
    override val descriptor: SerialDescriptor = buildClassSerialDescriptor("LaunchCwdAction")

    override fun serialize(encoder: Encoder, value: LaunchCwdAction) {
        val jsonEncoder = encoder as? JsonEncoder
            ?: throw SerializationException("LaunchCwdAction requires JsonEncoder")
        val elem = when (value) {
            LaunchCwdAction.KeepBootstrap -> JsonPrimitive("keep_bootstrap")
            is LaunchCwdAction.ActivateExisting -> buildJsonObject {
                put("activate_existing", JsonPrimitive(value.sessionId))
            }
            is LaunchCwdAction.CreateIn -> buildJsonObject {
                put(
                    "create_in",
                    buildJsonObject {
                        put("cwd", JsonPrimitive(value.cwd))
                        put(
                            "archive_idle_home_id",
                            value.archiveIdleHomeId?.let(::JsonPrimitive) ?: JsonNull,
                        )
                    },
                )
            }
        }
        jsonEncoder.encodeJsonElement(elem)
    }

    override fun deserialize(decoder: Decoder): LaunchCwdAction {
        val jsonDecoder = decoder as? JsonDecoder
            ?: throw SerializationException("LaunchCwdAction requires JsonDecoder")
        val elem = jsonDecoder.decodeJsonElement()
        if (elem is JsonPrimitive && elem.isString && elem.content == "keep_bootstrap") {
            return LaunchCwdAction.KeepBootstrap
        }
        val obj = elem.jsonObject
        obj["activate_existing"]?.let {
            return LaunchCwdAction.ActivateExisting(it.jsonPrimitive.content)
        }
        obj["create_in"]?.let {
            val inner = it.jsonObject
            val cwd = inner.getValue("cwd").jsonPrimitive.content
            val archiveElement = inner["archive_idle_home_id"]
            val archiveId = if (archiveElement == null || archiveElement is JsonNull) {
                null
            } else {
                archiveElement.jsonPrimitive.content
            }
            return LaunchCwdAction.CreateIn(cwd = cwd, archiveIdleHomeId = archiveId)
        }
        throw SerializationException("Unknown LaunchCwdAction payload: $elem")
    }
}

@Serializable
data class CreateSessionRequest(
    val cwd: String,
    val title: String? = null,
    @SerialName("auto_worktree_slug") val autoWorktreeSlug: String? = null,
    @SerialName("parent_id") val parentId: String? = null,
    @SerialName("model_id") val modelId: String? = null,
    @SerialName("organizer_triage") val organizerTriage: Boolean = false,
) {
    fun forRemoteSurface(): CreateSessionRequest =
        if (organizerTriage) copy(organizerTriage = false) else this
}

@Serializable
data class RenameSessionRequest(
    val title: String,
)

@Serializable
data class MarkReadRequest(
    @SerialName("up_to_seq") val upToSeq: Long,
)

@Serializable
data class SendPromptRequest(
    @SerialName("client_msg_id") val clientMsgId: String = "",
    val text: String,
    val delivery: PromptDelivery = PromptDelivery.IMMEDIATE_OR_QUEUE,
    val attachments: List<AttachmentPayload> = emptyList(),
)

@Serializable
data class SendPromptAck(
    val session: SessionSummaryLite? = null,
    val seq: Long? = null,
    val deduplicated: Boolean = false,
)

@Serializable
data class PatchSessionModelRequest(
    @SerialName("expected_rev") val expectedRev: Long? = null,
    @SerialName("model_id") val modelId: String? = null,
    @SerialName("desired_effort") val desiredEffort: EffortLevel? = null,
    val mode: PermissionMode? = null,
    val locked: Boolean? = null,
    @SerialName("force_interrupt_expected_seq") val forceInterruptExpectedSeq: Long? = null,
)

sealed class TriState<out T> {
    data object Unchanged : TriState<Nothing>()
    data object Clear : TriState<Nothing>()
    data class Set<T>(val value: T) : TriState<T>()
}

@Serializable(with = PatchTriageRequestSerializer::class)
data class PatchTriageRequest(
    val expectedTriageRev: Long,
    val parked: Boolean? = null,
    val cluster: TriState<String> = TriState.Unchanged,
    val waitingOn: Set<SessionId>? = null,
)

object PatchTriageRequestSerializer : KSerializer<PatchTriageRequest> {
    override val descriptor: SerialDescriptor = buildClassSerialDescriptor("PatchTriageRequest")

    override fun serialize(encoder: Encoder, value: PatchTriageRequest) {
        val jsonEncoder = encoder as? JsonEncoder
            ?: throw SerializationException("PatchTriageRequest requires JsonEncoder")
        val obj = buildJsonObject {
            put("expected_triage_rev", JsonPrimitive(value.expectedTriageRev))
            put("parked", value.parked?.let(::JsonPrimitive) ?: JsonNull)
            when (val cl = value.cluster) {
                TriState.Unchanged -> Unit
                TriState.Clear -> put("cluster", JsonNull)
                is TriState.Set -> put("cluster", JsonPrimitive(cl.value))
            }
            put(
                "waiting_on",
                value.waitingOn?.let { ids ->
                    JsonArray(ids.map { JsonPrimitive(it.value) })
                } ?: JsonNull,
            )
        }
        jsonEncoder.encodeJsonElement(obj)
    }

    override fun deserialize(decoder: Decoder): PatchTriageRequest {
        val jsonDecoder = decoder as? JsonDecoder
            ?: throw SerializationException("PatchTriageRequest requires JsonDecoder")
        val obj: JsonObject = jsonDecoder.decodeJsonElement().jsonObject
        val rev = obj.getValue("expected_triage_rev").jsonPrimitive.long
        val parkedElem = obj["parked"]
        val parked = if (parkedElem == null || parkedElem is JsonNull) {
            null
        } else {
            parkedElem.jsonPrimitive.booleanOrNull
        }
        val cluster = if (!obj.containsKey("cluster")) {
            TriState.Unchanged
        } else {
            val clElem = obj.getValue("cluster")
            if (clElem is JsonNull) {
                TriState.Clear
            } else {
                TriState.Set(clElem.jsonPrimitive.content)
            }
        }
        val waitingElem = obj["waiting_on"]
        val waitingOn = if (waitingElem == null || waitingElem is JsonNull) {
            null
        } else {
            waitingElem.jsonArray.map { SessionId(it.jsonPrimitive.content) }.toSortedSet()
        }
        return PatchTriageRequest(
            expectedTriageRev = rev,
            parked = parked,
            cluster = cluster,
            waitingOn = waitingOn,
        )
    }
}

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("action")
sealed class BtwActionRequest {
    @Serializable
    @SerialName("new_tab")
    data class NewTab(
        @SerialName("model_id") val modelId: String? = null,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("close_tab")
    data class CloseTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("select_tab")
    data class SelectTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("clear_tab")
    data class ClearTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("promote_tab")
    data class PromoteTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("summarize_tab")
    data class SummarizeTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("abort_tab")
    data class AbortTab(
        @SerialName("tab_id") val tabId: String,
    ) : BtwActionRequest()

    @Serializable
    @SerialName("prompt")
    data class Prompt(
        @SerialName("tab_id") val tabId: String,
        val text: String,
        val attachments: List<AttachmentPayload> = emptyList(),
    ) : BtwActionRequest()
}

@Serializable
data class BtwActionResponse(
    val tabs: List<BtwTab>,
    @SerialName("active_tab") val activeTab: String? = null,
    @SerialName("promoted_session") val promotedSession: SessionSummaryLite? = null,
    @SerialName("summary_text") val summaryText: String? = null,
)

@Serializable
data class ActionReplyRequest(
    @SerialName("action_id") val actionId: String,
    @SerialName("undo_token") val undoToken: String? = null,
)

@Serializable
data class DialogReplyRequest(
    val choice: String,
)

@Serializable
data class PinnedModelsResponse(
    @SerialName("pinned_model_ids") val pinnedModelIds: List<String> = emptyList(),
)

@Serializable
data class HealthResponse(
    val ok: Boolean = false,
    val status: String = "",
    @SerialName("hub_epoch") val hubEpoch: Long = 0L,
    val seq: Long = 0L,
    val sessions: Int = 0,
    @SerialName("active_turns") val activeTurns: Int = 0,
    @SerialName("active_sse_clients") val activeSseClients: Int = 0,
    @SerialName("pending_dialogs") val pendingDialogs: Int = 0,
    @SerialName("pending_elicitations") val pendingElicitations: Int = 0,
)

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("type")
sealed class HubPayload {
    @Serializable
    @SerialName("session_upsert")
    data class SessionUpsert(val session: SessionSummaryLite) : HubPayload()

    @Serializable
    @SerialName("session_removed")
    data class SessionRemoved(@SerialName("session_id") val sessionId: String) : HubPayload()

    @Serializable
    @SerialName("message_appended")
    data class MessageAppended(
        @SerialName("session_id") val sessionId: String,
        val message: ChatMessage,
    ) : HubPayload()

    @Serializable
    @SerialName("turn_delta")
    data class TurnDelta(
        @SerialName("session_id") val sessionId: String,
        @SerialName("message_id") val messageId: String,
        @SerialName("text_delta") val textDelta: String,
        @SerialName("thought_delta") val thoughtDelta: String? = null,
    ) : HubPayload()

    @Serializable
    @SerialName("btw_updated")
    data class BtwUpdated(
        @SerialName("session_id") val sessionId: String,
        val tabs: List<BtwTab>,
        @SerialName("active_tab") val activeTab: String? = null,
    ) : HubPayload()

    @Serializable
    @SerialName("btw_delta")
    data class BtwDelta(
        @SerialName("session_id") val sessionId: String,
        @SerialName("tab_id") val tabId: String,
        @SerialName("message_id") val messageId: String,
        @SerialName("text_delta") val textDelta: String = "",
        @SerialName("thought_delta") val thoughtDelta: String? = null,
        @SerialName("tool_call") val toolCall: ToolCallView? = null,
        val done: Boolean = false,
    ) : HubPayload()

    @Serializable
    @SerialName("toast")
    data class Toast(val event: ToastEvent) : HubPayload()

    @Serializable
    @SerialName("dialog_requested")
    data class DialogRequested(val dialog: DialogRequest) : HubPayload()

    @Serializable
    @SerialName("dialog_resolved")
    data class DialogResolved(
        @SerialName("request_id") val requestId: String,
        val choice: String,
    ) : HubPayload()

    @Serializable
    @SerialName("quota_updated")
    data class QuotaUpdated(val quota: QuotaSnapshot) : HubPayload()

    @Serializable
    @SerialName("catalog_updated")
    data class CatalogUpdated(
        val models: List<ModelEntry>,
        @SerialName("pinned_model_ids") val pinnedModelIds: List<String>,
    ) : HubPayload()

    @Serializable
    @SerialName("snapshot_required")
    data class SnapshotRequired(
        @SerialName("hub_epoch") val hubEpoch: Long,
        @SerialName("latest_seq") val latestSeq: Long,
    ) : HubPayload()

    @Serializable
    @SerialName("config_updated")
    data class ConfigUpdated(val config: PublicRuntimeConfig) : HubPayload()

    @Serializable
    @SerialName("elicitation_requested")
    data class ElicitationRequested(val elicitation: ElicitationRequest) : HubPayload()

    @Serializable
    @SerialName("elicitation_resolved")
    data class ElicitationResolved(
        @SerialName("request_id") val requestId: String,
        val action: ElicitationReplyAction,
    ) : HubPayload()

    @Serializable
    @SerialName("commands_updated")
    data class CommandsUpdated(val commands: List<String>) : HubPayload()

    @Serializable
    @SerialName("web_chats_updated")
    data class WebChatsUpdated(
        @SerialName("web_chats") val webChats: List<WebChatImportEntry>,
    ) : HubPayload()

    @Serializable
    @SerialName("margin_updated")
    data class MarginUpdated(
        @SerialName("session_id") val sessionId: SessionId,
        val margin: MarginSummary,
    ) : HubPayload()
}

@Serializable
data class HubEnvelope(
    @SerialName("hub_epoch") val hubEpoch: Long,
    val seq: Long,
    val payload: HubPayload,
) {
    fun sseId(): String = "$hubEpoch:$seq"
}

@Serializable
data class BootstrapResponse(
    @SerialName("hub_epoch") val hubEpoch: Long,
    @SerialName("snapshot_seq") val snapshotSeq: Long,
    val sessions: List<SessionSummaryLite>,
    val models: List<ModelEntry>,
    @SerialName("pinned_model_ids") val pinnedModelIds: List<String>,
    val quota: QuotaSnapshot,
    @SerialName("active_toasts") val activeToasts: List<ToastRecord>,
    @SerialName("toast_inbox") val toastInbox: List<ToastRecord>,
    @SerialName("pending_dialogs") val pendingDialogs: List<DialogRequest>,
    @SerialName("pending_elicitations") val pendingElicitations: List<ElicitationRequest> = emptyList(),
    @SerialName("web_chats") val webChats: List<WebChatImportEntry> = emptyList(),
    @SerialName("available_commands") val availableCommands: List<String> = emptyList(),
    @SerialName("saved_model_efforts") val savedModelEfforts: Map<String, EffortLevel> = emptyMap(),
    @SerialName("runtime_config") val runtimeConfig: PublicRuntimeConfig = PublicRuntimeConfig(),
    @SerialName("host_home_dir") val hostHomeDir: String? = null,
)
