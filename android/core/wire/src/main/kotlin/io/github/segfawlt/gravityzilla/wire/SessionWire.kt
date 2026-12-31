package io.github.segfawlt.gravityzilla.wire

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

val AgyWireJson: Json = Json {
    ignoreUnknownKeys = true
    encodeDefaults = true
    explicitNulls = false
    classDiscriminator = "#custom"
}

@Serializable
@JvmInline
value class SessionId(val value: String) : Comparable<SessionId> {
    override fun compareTo(other: SessionId): Int = value.compareTo(other.value)
    override fun toString(): String = value
}

@Serializable
sealed interface LifecycleState {
    val isActive: Boolean
        get() = this is Active

    val isArchived: Boolean
        get() = this is Archived

    val slotNumberOrNull: Int?
        get() = (this as? Active)?.slotNumber

    val isParked: Boolean
        get() = (this as? Active)?.parked ?: false

    @Serializable
    @SerialName("active")
    data class Active(
        @SerialName("slot_number") val slotNumber: Int? = null,
        val parked: Boolean = false,
    ) : LifecycleState

    @Serializable
    @SerialName("archived")
    data class Archived(
        @SerialName("archived_at_ms") val archivedAtMs: Long,
        @SerialName("parked_before_archive") val parkedBeforeArchive: Boolean = false,
    ) : LifecycleState
}

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("kind")
sealed class LifecycleStateDto {
    abstract fun toDomain(): LifecycleState

    @Serializable
    @SerialName("active")
    data class Active(
        @SerialName("slot_number") val slotNumber: Int? = null,
        val parked: Boolean = false,
    ) : LifecycleStateDto() {
        override fun toDomain(): LifecycleState = LifecycleState.Active(slotNumber, parked)
    }

    @Serializable
    @SerialName("archived")
    data class Archived(
        @SerialName("archived_at_ms") val archivedAtMs: Long,
        @SerialName("parked_before_archive") val parkedBeforeArchive: Boolean = false,
    ) : LifecycleStateDto() {
        override fun toDomain(): LifecycleState = LifecycleState.Archived(archivedAtMs, parkedBeforeArchive)
    }

    val isActive: Boolean get() = this is Active
    val isArchived: Boolean get() = this is Archived
    val slotNumberOrNull: Int? get() = (this as? Active)?.slotNumber
    val isParked: Boolean get() = (this as? Active)?.parked ?: false
}

@Serializable
enum class SessionPhase {
    @SerialName("idle") IDLE,
    @SerialName("working") WORKING,
    @SerialName("waiting_input") WAITING_INPUT,
    @SerialName("aborted") ABORTED,
    @SerialName("failed") FAILED,
}

@Serializable
enum class PermissionMode {
    @SerialName("default") DEFAULT,
    @SerialName("auto") AUTO,
    @SerialName("plan") PLAN;

    fun cycleNext(): PermissionMode = when (this) {
        DEFAULT -> AUTO
        AUTO -> PLAN
        PLAN -> DEFAULT
    }

    fun label(): String = when (this) {
        DEFAULT -> "Default"
        AUTO -> "Auto"
        PLAN -> "Plan"
    }
}

@Serializable
enum class EffortLevel {
    @SerialName("off") OFF,
    @SerialName("minimal") MINIMAL,
    @SerialName("low") LOW,
    @SerialName("medium") MEDIUM,
    @SerialName("high") HIGH,
    @SerialName("xhigh") XHIGH,
    @SerialName("max") MAX;

    fun shortLabel(): String = when (this) {
        OFF -> "off"
        MINIMAL -> "min"
        LOW -> "low"
        MEDIUM -> "med"
        HIGH -> "high"
        XHIGH -> "xhigh"
        MAX -> "max"
    }
}

@Serializable
enum class ProviderSourceKind {
    @SerialName("extension") EXTENSION,
    @SerialName("models.json") MODELS_JSON,
    @SerialName("auth") AUTH,
    @SerialName("env") ENV,
    @SerialName("runtime") RUNTIME,
    @SerialName("built-in") BUILT_IN,
}

@Serializable(with = ProviderKindSerializer::class)
enum class ProviderKind(val wireName: String, val slug: String) {
    ANTIGRAVITY_ACP("antigravity_acp", "antigravity"),
    GEMINI_WEB_TASKS("gemini_web_tasks", "gemini-web"),
    EXTERNAL("external", "external"),
}

object ProviderKindSerializer : kotlinx.serialization.KSerializer<ProviderKind> {
    override val descriptor = kotlinx.serialization.descriptors.PrimitiveSerialDescriptor(
        "ProviderKind",
        kotlinx.serialization.descriptors.PrimitiveKind.STRING,
    )

    override fun serialize(encoder: kotlinx.serialization.encoding.Encoder, value: ProviderKind) {
        encoder.encodeString(value.wireName)
    }

    override fun deserialize(decoder: kotlinx.serialization.encoding.Decoder): ProviderKind =
        when (decoder.decodeString()) {
            "antigravity_acp" -> ProviderKind.ANTIGRAVITY_ACP
            "gemini_web_tasks" -> ProviderKind.GEMINI_WEB_TASKS
            else -> ProviderKind.EXTERNAL
        }
}

@Serializable
enum class PromptDelivery {
    @SerialName("immediate_or_queue") IMMEDIATE_OR_QUEUE,
    @SerialName("steer_interrupt") STEER_INTERRUPT,
}

@Serializable
data class AttachmentPayload(
    val filename: String,
    @SerialName("mime_type") val mimeType: String,
    @SerialName("base64_data") val base64Data: String,
)

@Serializable
data class ModelEntry(
    val id: String = "",
    val name: String = "",
    val family: String = "",
    @SerialName("supported_efforts") val supportedEfforts: List<EffortLevel> = emptyList(),
    @SerialName("quota_group_key") val quotaGroupKey: String? = null,
    @SerialName("leaving_soon") val leavingSoon: Boolean = false,
    val provider: ProviderKind = ProviderKind.ANTIGRAVITY_ACP,
    @SerialName("provider_slug") val providerSlug: String? = null,
    @SerialName("provider_source") val providerSource: ProviderSourceKind = ProviderSourceKind.BUILT_IN,
    @SerialName("default_effort") val defaultEffort: EffortLevel? = null,
) {
    fun effectiveProviderSlug(): String =
        providerSlug?.takeIf { it.isNotEmpty() } ?: provider.slug

    fun canonicalKey(): String = "${effectiveProviderSlug()}/$id"
}

@Serializable
data class QueuedModelSwitch(
    @SerialName("model_id") val modelId: String,
    @SerialName("desired_effort") val desiredEffort: EffortLevel,
    @SerialName("effective_effort") val effectiveEffort: EffortLevel,
    @SerialName("expected_seq") val expectedSeq: Long,
)

@Serializable
data class GitSummary(
    val branch: String? = null,
    val added: Int = 0,
    val modified: Int = 0,
    @SerialName("is_auto_worktree") val isAutoWorktree: Boolean = false,
    @SerialName("worktree_path") val worktreePath: String? = null,
)

@Serializable
data class PlanStep(
    val text: String = "",
    val status: String = "",
)

@Serializable
data class MarginTake(
    val stance: String = "",
    val label: String = "",
    val why: String? = null,
)

@Serializable
data class MarginOutcome(
    val kind: String = "",
    val mark: String = "",
    val label: String = "",
    val summary: String? = null,
    @SerialName("has_follow_up_pause") val hasFollowUpPause: Boolean = false,
)

@Serializable
data class UsedItem(
    val name: String = "",
    @SerialName("paste_path") val pastePath: String? = null,
)

@Serializable
data class UsedCategory(
    val count: Int = 0,
    @SerialName("agent_count") val agentCount: Int = 0,
    val items: List<UsedItem> = emptyList(),
)

@Serializable
data class DiagAlert(
    val file: String = "",
    val summary: String = "",
)

@Serializable
data class MarginSummary(
    val topic: String? = null,
    val ask: String? = null,
    @SerialName("take_label") val takeLabel: String? = null,
    @SerialName("take_ok") val takeOk: Boolean = true,
    @SerialName("outcome_label") val outcomeLabel: String? = null,
    @SerialName("diag_ok") val diagOk: Boolean = true,
    @SerialName("watchdog_ok") val watchdogOk: Boolean = true,
    @SerialName("used_counts") val usedCounts: Map<String, Int> = emptyMap(),
    @SerialName("sess_summary") val sessSummary: String? = null,
    val topics: List<String> = emptyList(),
    val wants: String? = null,
    val take: MarginTake? = null,
    val steps: List<PlanStep> = emptyList(),
    val outcome: MarginOutcome? = null,
    @SerialName("used_details") val usedDetails: Map<String, UsedCategory> = emptyMap(),
    @SerialName("diag_enabled") val diagEnabled: Boolean = false,
    @SerialName("diag_errors") val diagErrors: Int = 0,
    @SerialName("diag_items") val diagItems: List<DiagAlert> = emptyList(),
    @SerialName("watchdog_enabled") val watchdogEnabled: Boolean = false,
    @SerialName("watchdog_status") val watchdogStatus: String? = null,
    @SerialName("watchdog_alert") val watchdogAlert: String? = null,
    @SerialName("elapsed_ms") val elapsedMs: Long? = null,
    @SerialName("last_step_at_ms") val lastStepAtMs: Long? = null,
    @SerialName("playwright_enabled") val playwrightEnabled: Boolean = false,
    @SerialName("used_new_items") val usedNewItems: Map<String, List<String>> = emptyMap(),
) {
    fun toPreview(): MarginPreview {
        val goalText = wants?.trim()?.takeIf { it.isNotEmpty() }
            ?: ask?.trim()?.takeIf { it.isNotEmpty() }
            ?: topic?.trim()?.takeIf { it.isNotEmpty() }
        val stanceText = take?.stance?.trim()?.takeIf { it.isNotEmpty() }
        val resolvedTakeLabel = takeLabel?.trim()?.takeIf { it.isNotEmpty() }
            ?: take?.label?.trim()?.takeIf { it.isNotEmpty() }
        val resolvedOutcomeLabel = outcomeLabel?.trim()?.takeIf { it.isNotEmpty() }
            ?: outcome?.label?.trim()?.takeIf { it.isNotEmpty() }
        val resolvedOutcomeKind = outcome?.kind?.trim()?.takeIf { it.isNotEmpty() }
        val doneCount = steps.count {
            it.status.equals("done", ignoreCase = true) ||
                it.status.equals("completed", ignoreCase = true)
        }
        val effectiveErrors = maxOf(diagErrors, diagItems.size)
        return MarginPreview(
            goal = goalText,
            stance = stanceText,
            takeLabel = resolvedTakeLabel,
            takeOk = takeOk,
            outcomeLabel = resolvedOutcomeLabel,
            outcomeKind = resolvedOutcomeKind,
            stepsDone = doneCount,
            stepsTotal = steps.size,
            diagErrors = effectiveErrors,
            watchdogOk = watchdogOk,
        )
    }
}

@Serializable
data class MarginPreview(
    val goal: String? = null,
    val stance: String? = null,
    @SerialName("take_label") val takeLabel: String? = null,
    @SerialName("take_ok") val takeOk: Boolean = true,
    @SerialName("outcome_label") val outcomeLabel: String? = null,
    @SerialName("outcome_kind") val outcomeKind: String? = null,
    @SerialName("steps_done") val stepsDone: Int = 0,
    @SerialName("steps_total") val stepsTotal: Int = 0,
    @SerialName("diag_errors") val diagErrors: Int = 0,
    @SerialName("watchdog_ok") val watchdogOk: Boolean = true,
)

@Serializable
data class ToolCallView(
    val id: String = "",
    val kind: String = "",
    @SerialName("verb_done") val verbDone: String = "",
    @SerialName("verb_active") val verbActive: String = "",
    @SerialName("badge_glyph") val badgeGlyph: String = "",
    @SerialName("badge_role") val badgeRole: String = "",
    val target: String = "",
    @SerialName("line_range") val lineRange: String? = null,
    val added: Int = 0,
    val removed: Int = 0,
    val status: String = "",
    @SerialName("error_preview") val errorPreview: String? = null,
    @SerialName("raw_output") val rawOutput: String? = null,
    val expanded: Boolean = false,
) {
    fun withFallbacks(): ToolCallView = copy(
        kind = kind.ifEmpty { "run" },
        verbDone = verbDone.ifEmpty { "Ran" },
        verbActive = verbActive.ifEmpty { "Running" },
        badgeGlyph = badgeGlyph.ifEmpty { "·" },
        badgeRole = badgeRole.ifEmpty { "cmd" },
    )

    fun mergeUpdate(patch: ToolCallView): ToolCallView {
        val patchLacksIdentity = patch.kind.isEmpty() || (
            patch.target.isEmpty() &&
                (patch.kind == "run" || patch.kind == "execute") &&
                target.isNotEmpty()
            )
        val nextKind = if (!patchLacksIdentity) patch.kind else kind
        val nextVerbDone = if (!patchLacksIdentity && patch.verbDone.isNotEmpty()) patch.verbDone else verbDone
        val nextVerbActive = if (!patchLacksIdentity && patch.verbActive.isNotEmpty()) patch.verbActive else verbActive
        val updateBadge = patch.badgeGlyph.isNotEmpty() &&
            (badgeGlyph.isEmpty() || badgeGlyph == "·" || patch.badgeGlyph != "·")
        val nextBadgeGlyph = if (updateBadge) patch.badgeGlyph else badgeGlyph
        val nextBadgeRole = if (updateBadge) patch.badgeRole else badgeRole
        val nextTarget = patch.target.ifEmpty { target }
        val nextLineRange = patch.lineRange ?: lineRange
        val hasDiffCounts = patch.added > 0 || patch.removed > 0
        val nextAdded = if (hasDiffCounts) patch.added else added
        val nextRemoved = if (hasDiffCounts) patch.removed else removed
        val nextStatus = patch.status.ifEmpty { status }
        val nextErrorPreview = patch.errorPreview ?: errorPreview
        val isErr = nextStatus.equals("failed", ignoreCase = true) ||
            nextStatus.equals("error", ignoreCase = true)
        val isRead = nextKind.equals("read", ignoreCase = true)
        val nextRawOutput = when {
            patch.rawOutput != null && (!isRead || isErr) -> patch.rawOutput
            isRead && !isErr -> null
            else -> rawOutput
        }
        return copy(
            kind = nextKind,
            verbDone = nextVerbDone,
            verbActive = nextVerbActive,
            badgeGlyph = nextBadgeGlyph,
            badgeRole = nextBadgeRole,
            target = nextTarget,
            lineRange = nextLineRange,
            added = nextAdded,
            removed = nextRemoved,
            status = nextStatus,
            errorPreview = nextErrorPreview,
            rawOutput = nextRawOutput,
            expanded = expanded || patch.expanded,
        )
    }
}

@Serializable
enum class MessageRole {
    @SerialName("user") USER,
    @SerialName("assistant") ASSISTANT,
    @SerialName("tool") TOOL,
    @SerialName("system") SYSTEM,
}

@Serializable
data class ChatMessage(
    val id: String,
    val role: MessageRole,
    val text: String,
    val thought: String? = null,
    @SerialName("created_at_ms") val createdAtMs: Long,
    @SerialName("tool_calls") val toolCalls: List<ToolCallView> = emptyList(),
    @SerialName("is_recovered") val isRecovered: Boolean = false,
)

@Serializable
data class BtwTab(
    val id: String,
    val index: Int,
    @SerialName("model_name") val modelName: String,
    val messages: List<ChatMessage>,
    val working: Boolean,
    @SerialName("queued_prompts") val queuedPrompts: List<String> = emptyList(),
    @SerialName("conversation_id") val conversationId: String? = null,
)

@Serializable
data class BgTaskInfo(
    val id: String = "",
    val description: String = "",
    val running: Boolean = false,
    @SerialName("updated_at_ms") val updatedAtMs: Long = 0L,
)

@Serializable
data class SubagentStatus(
    val cid: String = "",
    val title: String = "",
    val running: Boolean = false,
    val done: Boolean = false,
    @SerialName("steps_count") val stepsCount: Int = 0,
)

@Serializable
data class GeminiWebStatus(
    val phase: String = "",
    @SerialName("subagents_running") val subagentsRunning: Int = 0,
    @SerialName("subagents_total") val subagentsTotal: Int = 0,
    @SerialName("steps_count") val stepsCount: Int = 0,
    val subagents: List<SubagentStatus> = emptyList(),
)

@Serializable
data class SessionSummaryLite(
    val id: SessionId = SessionId(""),
    val rev: Long = 0L,
    val title: String = "",
    @SerialName("repo_group") val repoGroup: String = "",
    val cwd: String = "",
    @SerialName("parent_id") val parentId: SessionId? = null,
    val lifecycle: LifecycleStateDto = LifecycleStateDto.Active(),
    val phase: SessionPhase = SessionPhase.IDLE,
    val triage: TriageMeta = TriageMeta(),
    val bucket: TriageBucket? = null,
    @SerialName("organizer_triage") val organizerTriage: Boolean = false,
    @SerialName("started_work_at_ms") val startedWorkAtMs: Long? = null,
    @SerialName("updated_at_ms") val updatedAtMs: Long = 0L,
    @SerialName("message_count") val messageCount: Int = 0,
    val touched: Boolean = false,
    @SerialName("last_completed_turn_seq") val lastCompletedTurnSeq: Long = 0L,
    @SerialName("last_read_seq") val lastReadSeq: Long = 0L,
    @SerialName("unread_done") val unreadDone: Boolean = false,
    @SerialName("has_pending_prompt") val hasPendingPrompt: Boolean = false,
    @SerialName("model_id") val modelId: String = "",
    @SerialName("model_name") val modelName: String = "",
    @SerialName("desired_effort") val desiredEffort: EffortLevel = EffortLevel.MEDIUM,
    @SerialName("effective_effort") val effectiveEffort: EffortLevel = EffortLevel.MEDIUM,
    val mode: PermissionMode = PermissionMode.DEFAULT,
    @SerialName("model_locked_by") val modelLockedBy: String? = null,
    @SerialName("queued_switch") val queuedSwitch: QueuedModelSwitch? = null,
    @SerialName("context_tokens") val contextTokens: Long = 0L,
    @SerialName("max_context_tokens") val maxContextTokens: Long = 0L,
    val git: GitSummary = GitSummary(),
    @SerialName("margin_preview") val marginPreview: MarginPreview = MarginPreview(),
    @SerialName("last_message_preview") val lastMessagePreview: String? = null,
    val provider: ProviderKind = ProviderKind.ANTIGRAVITY_ACP,
    @SerialName("provider_slug") val providerSlug: String? = null,
    @SerialName("acp_session_id") val acpSessionId: String? = null,
    @SerialName("bg_tasks") val bgTasks: List<BgTaskInfo> = emptyList(),
    @SerialName("queued_prompts") val queuedPrompts: List<String> = emptyList(),
    @SerialName("post_compact_stale") val postCompactStale: Boolean = false,
    @SerialName("gw_status") val gwStatus: GeminiWebStatus? = null,
    @SerialName("busy_step") val busyStep: String? = null,
) {
    fun effectiveProviderSlug(): String =
        providerSlug?.takeIf { it.isNotEmpty() } ?: provider.slug
}

@Serializable
data class SessionDetailEnvelope(
    @SerialName("hub_epoch") val hubEpoch: Long,
    @SerialName("snapshot_seq") val snapshotSeq: Long,
    val summary: SessionSummaryLite,
    val messages: List<ChatMessage>,
    @SerialName("btw_tabs") val btwTabs: List<BtwTab>,
    @SerialName("active_btw_tab") val activeBtwTab: String? = null,
    @SerialName("full_margin") val fullMargin: MarginSummary = MarginSummary(),
    @SerialName("has_older") val hasOlder: Boolean = false,
    @SerialName("total_messages") val totalMessages: Int = 0,
)

@Serializable
enum class QuotaSeverity {
    @SerialName("critical_red") CRITICAL_RED,
    @SerialName("warning_amber") WARNING_AMBER,
    @SerialName("healthy_blue") HEALTHY_BLUE,
}

@Serializable
data class QuotaBucket(
    val id: String,
    val window: String,
    @SerialName("remaining_pct") val remainingPct: Int,
    @SerialName("reset_at_ms") val resetAtMs: Long? = null,
    val disabled: Boolean = false,
)

@Serializable
data class QuotaGroup(
    val key: String,
    val name: String,
    @SerialName("short_name") val shortName: String,
    val buckets: List<QuotaBucket>,
)

@Serializable
data class QuotaSnapshot(
    val groups: List<QuotaGroup> = emptyList(),
    @SerialName("fetched_at_ms") val fetchedAtMs: Long = 0L,
)

@Serializable
enum class ToastSeverity {
    @SerialName("info") INFO,
    @SerialName("success") SUCCESS,
    @SerialName("warning") WARNING,
    @SerialName("error") ERROR,
    @SerialName("action_required") ACTION_REQUIRED,
}

@Serializable
data class ToastAction(
    val id: String,
    val label: String,
    @SerialName("hotkey_hint") val hotkeyHint: String? = null,
    @SerialName("dialog_request_id") val dialogRequestId: String? = null,
    @SerialName("undo_token") val undoToken: String? = null,
)

@Serializable
data class ToastRecord(
    val id: String,
    @SerialName("dedupe_key") val dedupeKey: String? = null,
    @SerialName("session_id") val sessionId: String? = null,
    val severity: ToastSeverity,
    val title: String,
    val body: String,
    @SerialName("progress_pct") val progressPct: Int? = null,
    @SerialName("repeat_count") val repeatCount: Int = 1,
    val actions: List<ToastAction> = emptyList(),
    @SerialName("created_at_ms") val createdAtMs: Long,
    @SerialName("updated_at_ms") val updatedAtMs: Long,
    @SerialName("expires_at_ms") val expiresAtMs: Long? = null,
    val resolved: Boolean = false,
)

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("kind")
sealed class ToastEvent {
    @Serializable
    @SerialName("upsert")
    data class Upsert(val record: ToastRecord) : ToastEvent()

    @Serializable
    @SerialName("resolve")
    data class Resolve(
        @SerialName("toast_id") val toastId: String,
        @SerialName("by_action") val byAction: String? = null,
    ) : ToastEvent()

    @Serializable
    @SerialName("snapshot")
    data class Snapshot(
        val active: List<ToastRecord>,
        val inbox: List<ToastRecord>,
    ) : ToastEvent()
}

@Serializable
data class DialogRequest(
    @SerialName("request_id") val requestId: String,
    @SerialName("session_id") val sessionId: String,
    @SerialName("toast_id") val toastId: String,
    val title: String,
    val prompt: String,
    val options: List<String>,
    @SerialName("created_at_ms") val createdAtMs: Long,
)

@Serializable
enum class CasOutcome {
    @SerialName("applied") APPLIED,
    @SerialName("conflict") CONFLICT,
    @SerialName("gone") GONE,
}

@Serializable
data class CasOutcomeEnvelope(
    val outcome: CasOutcome,
)

@Serializable
data class WebChatImportEntry(
    val id: String,
    val title: String,
    @SerialName("model_hint") val modelHint: String? = null,
    @SerialName("updated_at_ms") val updatedAtMs: Long,
)

@OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
@Serializable
@kotlinx.serialization.json.JsonClassDiscriminator("type")
sealed class ElicitFieldKind {
    @Serializable
    @SerialName("text")
    data class Text(
        @SerialName("max_len") val maxLen: Int? = null,
        val pattern: String? = null,
    ) : ElicitFieldKind()

    @Serializable
    @SerialName("number")
    data object Number : ElicitFieldKind()

    @Serializable
    @SerialName("boolean")
    data object BooleanKind : ElicitFieldKind()

    @Serializable
    @SerialName("enum")
    data class EnumKind(
        val options: List<String>,
        val multi: Boolean = false,
    ) : ElicitFieldKind()
}

@Serializable
data class ElicitField(
    val name: String,
    val label: String,
    val required: Boolean,
    val kind: ElicitFieldKind,
)

@Serializable
data class ElicitationRequest(
    @SerialName("request_id") val requestId: String,
    @SerialName("session_id") val sessionId: String,
    @SerialName("toast_id") val toastId: String,
    @SerialName("is_url") val isUrl: Boolean = false,
    val title: String,
    val message: String,
    val url: String? = null,
    val fields: List<ElicitField> = emptyList(),
    @SerialName("created_at_ms") val createdAtMs: Long,
)

@Serializable
enum class ElicitationReplyAction {
    @SerialName("accept") ACCEPT,
    @SerialName("decline") DECLINE,
    @SerialName("cancel") CANCEL,
}

@Serializable
data class ElicitationReplyRequest(
    val action: ElicitationReplyAction,
    val values: Map<String, JsonElement> = emptyMap(),
)

@Serializable
data class PublicRuntimeConfig(
    @SerialName("auto_compact_enabled") val autoCompactEnabled: Boolean = true,
    @SerialName("auto_compact_threshold_pct") val autoCompactThresholdPct: Int = 30,
    @SerialName("gemini_web_enabled") val geminiWebEnabled: Boolean = true,
    @SerialName("hidden_providers") val hiddenProviders: List<String> = emptyList(),
)
