package io.github.segfawlt.gravityzilla.net

import io.github.segfawlt.gravityzilla.replica.OutboxValidator
import io.github.segfawlt.gravityzilla.wire.ActionReplyRequest
import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import io.github.segfawlt.gravityzilla.wire.BootstrapResponse
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.BtwActionResponse
import io.github.segfawlt.gravityzilla.wire.CasOutcome
import io.github.segfawlt.gravityzilla.wire.CasOutcomeEnvelope
import io.github.segfawlt.gravityzilla.wire.CreateSessionRequest
import io.github.segfawlt.gravityzilla.wire.DialogReplyRequest
import io.github.segfawlt.gravityzilla.wire.ElicitationReplyRequest
import io.github.segfawlt.gravityzilla.wire.FolderCandidateDto
import io.github.segfawlt.gravityzilla.wire.HealthResponse
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.LaunchCwdAction
import io.github.segfawlt.gravityzilla.wire.MarginSummary
import io.github.segfawlt.gravityzilla.wire.MarkReadRequest
import io.github.segfawlt.gravityzilla.wire.PatchSessionModelRequest
import io.github.segfawlt.gravityzilla.wire.PatchTriageRequest
import io.github.segfawlt.gravityzilla.wire.PinnedModelsResponse
import io.github.segfawlt.gravityzilla.wire.RenameSessionRequest
import io.github.segfawlt.gravityzilla.wire.ResolveLaunchCwdRequest
import io.github.segfawlt.gravityzilla.wire.SendPromptAck
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionDetailEnvelope
import io.github.segfawlt.gravityzilla.wire.SessionSummaryLite
import java.io.Closeable
import java.io.IOException
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.serialization.KSerializer
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.Call
import okhttp3.Callback
import okhttp3.ConnectionPool
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.sse.EventSource
import okhttp3.sse.EventSourceListener
import okhttp3.sse.EventSources

private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()

sealed class AgyHttpException(
    val statusCode: Int,
    override val message: String,
) : IOException(message) {
    class TailscaleIdentityRejected(msg: String) : AgyHttpException(403, msg)
    class TailscaleUnavailable(msg: String) : AgyHttpException(503, msg)
    class NotFound(msg: String) : AgyHttpException(404, msg)
    class Conflict(
        msg: String,
        val errorCode: String? = null,
        val latest: SessionSummaryLite? = null,
    ) : AgyHttpException(409, msg)
    class HttpStatus(code: Int, msg: String) : AgyHttpException(code, msg)
}

data class SessionFetchResult(
    val envelope: SessionDetailEnvelope,
    val headerSnapshotSeq: String?,
)

sealed interface TriagePatchResult {
    data class Applied(val summary: SessionSummaryLite) : TriagePatchResult
    data class Conflict(val latest: SessionSummaryLite) : TriagePatchResult
}

interface AgySseListener {
    fun onOpen() {}
    fun onEnvelope(envelope: HubEnvelope, eventId: String?)
    fun onClosed() {}
    fun onFailure(error: Throwable, httpStatus: Int?)
}

class AgyRemoteClient(
    baseUrl: String,
    sharedPool: ConnectionPool = ConnectionPool(5, 5, TimeUnit.MINUTES),
    baseClientOverride: OkHttpClient? = null,
) {
    val normalizedBaseUrl: String = normalizeHubBaseUrl(baseUrl).getOrThrow()
    private val rootUrl: HttpUrl = normalizedBaseUrl.toHttpUrl()

    val restClient: OkHttpClient = (baseClientOverride ?: OkHttpClient.Builder()
        .connectionPool(sharedPool)
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .retryOnConnectionFailure(true)
        .build())

    val sseClient: OkHttpClient = restClient.newBuilder()
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .build()

    suspend fun health(): HealthResponse =
        executeJsonGet(urlBuilder("v1", "health").build(), HealthResponse.serializer())

    suspend fun bootstrap(): BootstrapResponse =
        executeJsonGet(urlBuilder("v1", "bootstrap").build(), BootstrapResponse.serializer())

    fun openEventsStream(
        sinceCursor: String?,
        listener: AgySseListener,
    ): Closeable {
        val urlBuilder = urlBuilder("v1", "events")
        if (!sinceCursor.isNullOrBlank()) {
            urlBuilder.addQueryParameter("since", sinceCursor)
        }
        val reqBuilder = Request.Builder()
            .url(urlBuilder.build())
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache")
        if (!sinceCursor.isNullOrBlank()) {
            reqBuilder.header("Last-Event-ID", sinceCursor)
        }
        val factory = EventSources.createFactory(sseClient)
        val source = factory.newEventSource(
            reqBuilder.build(),
            object : EventSourceListener() {
                override fun onOpen(eventSource: EventSource, response: Response) {
                    listener.onOpen()
                }

                override fun onEvent(
                    eventSource: EventSource,
                    id: String?,
                    type: String?,
                    data: String,
                ) {
                    if (data.isBlank()) return
                    val parsed = runCatching {
                        AgyWireJson.decodeFromString(HubEnvelope.serializer(), data)
                    }
                    parsed.onSuccess { env -> listener.onEnvelope(env, id) }
                        .onFailure { err ->
                            eventSource.cancel()
                            listener.onFailure(err, null)
                        }
                }

                override fun onClosed(eventSource: EventSource) {
                    listener.onClosed()
                }

                override fun onFailure(
                    eventSource: EventSource,
                    t: Throwable?,
                    response: Response?,
                ) {
                    val code = response?.code
                    val bodyText = runCatching { response?.body?.string().orEmpty() }.getOrDefault("")
                    response?.close()
                    val mapped = when {
                        code != null -> classifyError(code, bodyText)
                        t != null -> t
                        else -> IOException("SSE stream closed unexpectedly")
                    }
                    listener.onFailure(mapped, code)
                }
            },
        )
        return Closeable { source.cancel() }
    }

    suspend fun createSession(req: CreateSessionRequest): SessionSummaryLite {
        val safeReq = req.forRemoteSurface()
        val body = AgyWireJson.encodeToString(CreateSessionRequest.serializer(), safeReq)
        return executeJsonPost(
            url = urlBuilder("v1", "sessions").build(),
            jsonBody = body,
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )
    }

    suspend fun getSession(
        sessionId: String,
        limit: Int? = 80,
        beforeId: String? = null,
    ): SessionFetchResult {
        val builder = urlBuilder("v1", "sessions", sessionId)
        if (limit != null) {
            require(limit in 1..500) { "limit must be between 1 and 500" }
            builder.addQueryParameter("limit", limit.toString())
        }
        if (!beforeId.isNullOrBlank()) {
            builder.addQueryParameter("before_id", beforeId)
        }
        val req = Request.Builder().url(builder.build()).get().build()
        return restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            if (!resp.isSuccessful) {
                throw classifyError(resp.code, raw)
            }
            val headerSeq = resp.header("x-agy-snapshot-seq")
            val env = AgyWireJson.decodeFromString(SessionDetailEnvelope.serializer(), raw)
            SessionFetchResult(envelope = env, headerSnapshotSeq = headerSeq)
        }
    }

    suspend fun getSessionMargin(sessionId: String): MarginSummary =
        executeJsonGet(
            urlBuilder("v1", "sessions", sessionId, "margin").build(),
            MarginSummary.serializer(),
        )

    suspend fun deleteSession(
        sessionId: String,
        expectedRev: Long? = null,
        onlyIfEmpty: Boolean = false,
    ) {
        val builder = urlBuilder("v1", "sessions", sessionId)
        if (expectedRev != null) {
            builder.addQueryParameter("expected_rev", expectedRev.toString())
        }
        if (onlyIfEmpty) {
            builder.addQueryParameter("only_if_empty", "true")
        }
        val req = Request.Builder().url(builder.build()).delete().build()
        restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            if (!resp.isSuccessful) {
                throw classifyError(resp.code, raw)
            }
        }
    }

    suspend fun markSessionRead(sessionId: String, upToSeq: Long): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "read").build(),
            jsonBody = AgyWireJson.encodeToString(
                MarkReadRequest.serializer(),
                MarkReadRequest(upToSeq = upToSeq),
            ),
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun renameSession(sessionId: String, title: String): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "rename").build(),
            jsonBody = AgyWireJson.encodeToString(
                RenameSessionRequest.serializer(),
                RenameSessionRequest(title = title),
            ),
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun archiveSession(sessionId: String): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "archive").build(),
            jsonBody = "{}",
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun unarchiveSession(sessionId: String): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "unarchive").build(),
            jsonBody = "{}",
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun sendPrompt(sessionId: String, req: SendPromptRequest): SendPromptAck {
        val validated = OutboxValidator.validatePrompt(req).getOrThrow()
        val body = AgyWireJson.encodeToString(SendPromptRequest.serializer(), validated)
        return executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "prompt").build(),
            jsonBody = body,
            method = "POST",
            serializer = SendPromptAck.serializer(),
        )
    }

    suspend fun cancelTurn(sessionId: String): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "cancel").build(),
            jsonBody = "{}",
            method = "POST",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun patchModel(sessionId: String, req: PatchSessionModelRequest): SessionSummaryLite =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "model").build(),
            jsonBody = AgyWireJson.encodeToString(PatchSessionModelRequest.serializer(), req),
            method = "PATCH",
            serializer = SessionSummaryLite.serializer(),
        )

    suspend fun btwAction(sessionId: String, req: BtwActionRequest): BtwActionResponse =
        executeJsonPost(
            url = urlBuilder("v1", "sessions", sessionId, "btw").build(),
            jsonBody = AgyWireJson.encodeToString(BtwActionRequest.serializer(), req),
            method = "POST",
            serializer = BtwActionResponse.serializer(),
        )

    suspend fun patchTriage(sessionId: String, req: PatchTriageRequest): TriagePatchResult {
        val body = AgyWireJson.encodeToString(PatchTriageRequest.serializer(), req)
        val httpReq = Request.Builder()
            .url(urlBuilder("v1", "sessions", sessionId, "triage").build())
            .patch(body.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        return restClient.newCall(httpReq).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            when {
                resp.isSuccessful -> TriagePatchResult.Applied(
                    AgyWireJson.decodeFromString(SessionSummaryLite.serializer(), raw),
                )
                resp.code == 409 -> TriagePatchResult.Conflict(
                    AgyWireJson.decodeFromString(SessionSummaryLite.serializer(), raw),
                )
                else -> throw classifyError(resp.code, raw)
            }
        }
    }

    suspend fun pinModel(modelId: String): List<String> =
        mutatePin(modelId = modelId, pin = true)

    suspend fun unpinModel(modelId: String): List<String> =
        mutatePin(modelId = modelId, pin = false)

    private suspend fun mutatePin(modelId: String, pin: Boolean): List<String> {
        val encoded = URLEncoder.encode(modelId, StandardCharsets.UTF_8.name()).replace("+", "%20")
        val url = urlBuilder("v1", "catalog", "pins").addEncodedPathSegment(encoded).build()
        val builder = Request.Builder().url(url)
        val req = if (pin) {
            builder.put("".toRequestBody(null)).build()
        } else {
            builder.delete().build()
        }
        return restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            if (!resp.isSuccessful) throw classifyError(resp.code, raw)
            AgyWireJson.decodeFromString(PinnedModelsResponse.serializer(), raw).pinnedModelIds
        }
    }

    suspend fun getFolders(query: String? = null, cwd: String? = null): List<FolderCandidateDto> {
        val builder = urlBuilder("v1", "folders")
        if (!query.isNullOrBlank()) builder.addQueryParameter("q", query)
        if (!cwd.isNullOrBlank()) builder.addQueryParameter("cwd", cwd)
        return executeJsonGet(builder.build(), ListSerializer(FolderCandidateDto.serializer()))
    }

    suspend fun resolveLaunchCwd(cwd: String): LaunchCwdAction =
        executeJsonPost(
            url = urlBuilder("v1", "folders", "resolve-launch").build(),
            jsonBody = AgyWireJson.encodeToString(
                ResolveLaunchCwdRequest.serializer(),
                ResolveLaunchCwdRequest(cwd = cwd),
            ),
            method = "POST",
            serializer = LaunchCwdAction.serializer(),
        )

    suspend fun replyDialog(requestId: String, choice: String): CasOutcome =
        executeCasPost(
            url = urlBuilder("v1", "dialogs", requestId, "reply").build(),
            jsonBody = AgyWireJson.encodeToString(
                DialogReplyRequest.serializer(),
                DialogReplyRequest(choice = choice),
            ),
        )

    suspend fun replyElicitation(requestId: String, req: ElicitationReplyRequest): CasOutcome =
        executeCasPost(
            url = urlBuilder("v1", "elicitations", requestId, "reply").build(),
            jsonBody = AgyWireJson.encodeToString(ElicitationReplyRequest.serializer(), req),
        )

    suspend fun toastAction(toastId: String, actionId: String, undoToken: String? = null): CasOutcome =
        executeCasPost(
            url = urlBuilder("v1", "toasts", toastId, "action").build(),
            jsonBody = AgyWireJson.encodeToString(
                ActionReplyRequest.serializer(),
                ActionReplyRequest(actionId = actionId, undoToken = undoToken),
            ),
        )

    private fun urlBuilder(vararg segments: String): HttpUrl.Builder {
        val b = rootUrl.newBuilder()
        for (seg in segments) {
            b.addPathSegment(seg)
        }
        return b
    }

    private suspend fun <T> executeJsonGet(url: HttpUrl, serializer: KSerializer<T>): T {
        val req = Request.Builder().url(url).get().build()
        return restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            if (!resp.isSuccessful) throw classifyError(resp.code, raw)
            AgyWireJson.decodeFromString(serializer, raw)
        }
    }

    private suspend fun <T> executeJsonPost(
        url: HttpUrl,
        jsonBody: String,
        method: String,
        serializer: KSerializer<T>,
    ): T {
        val body = jsonBody.toRequestBody(JSON_MEDIA_TYPE)
        val reqBuilder = Request.Builder().url(url)
        val req = when (method) {
            "PATCH" -> reqBuilder.patch(body).build()
            "PUT" -> reqBuilder.put(body).build()
            else -> reqBuilder.post(body).build()
        }
        return restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            if (!resp.isSuccessful) throw classifyError(resp.code, raw)
            AgyWireJson.decodeFromString(serializer, raw)
        }
    }

    private suspend fun executeCasPost(url: HttpUrl, jsonBody: String): CasOutcome {
        val req = Request.Builder()
            .url(url)
            .post(jsonBody.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        return restClient.newCall(req).awaitResponse { resp ->
            val raw = resp.body?.string().orEmpty()
            when (resp.code) {
                200 -> AgyWireJson.decodeFromString(CasOutcomeEnvelope.serializer(), raw).outcome
                409 -> CasOutcome.CONFLICT
                410 -> CasOutcome.GONE
                else -> throw classifyError(resp.code, raw)
            }
        }
    }

    private fun classifyError(code: Int, rawBody: String): AgyHttpException {
        val parsedObj = runCatching {
            AgyWireJson.parseToJsonElement(rawBody).jsonObject
        }.getOrNull()
        val errorCode = runCatching { parsedObj?.get("error")?.jsonPrimitive?.contentOrNull }
            .getOrNull()
            ?.takeIf { it.isNotBlank() }
        val reason = runCatching { parsedObj?.get("reason")?.jsonPrimitive?.contentOrNull }
            .getOrNull()
            ?.takeIf { it.isNotBlank() }
        val serverErr = errorCode ?: reason ?: rawBody.take(200).ifBlank { "HTTP $code" }

        return when (code) {
            403 -> AgyHttpException.TailscaleIdentityRejected(serverErr)
            404 -> AgyHttpException.NotFound(serverErr)
            409 -> {
                val latest = parsedObj?.get("latest")?.let { latestEl ->
                    runCatching {
                        AgyWireJson.decodeFromJsonElement(SessionSummaryLite.serializer(), latestEl)
                    }.getOrNull()?.takeIf { it.id.value.isNotBlank() }
                }
                val msg = when {
                    errorCode != null && reason != null && errorCode != reason -> "$errorCode: $reason"
                    else -> serverErr
                }
                AgyHttpException.Conflict(msg = msg, errorCode = errorCode, latest = latest)
            }
            503 -> AgyHttpException.TailscaleUnavailable(serverErr)
            else -> AgyHttpException.HttpStatus(code, serverErr)
        }
    }
}

private suspend fun <T> Call.awaitResponse(block: (Response) -> T): T =
    suspendCancellableCoroutine { cont ->
        cont.invokeOnCancellation { cancel() }
        enqueue(
            object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (cont.isActive) cont.resumeWithException(e)
                }

                override fun onResponse(call: Call, response: Response) {
                    response.use { resp ->
                        runCatching { block(resp) }
                            .onSuccess { if (cont.isActive) cont.resume(it) }
                            .onFailure { if (cont.isActive) cont.resumeWithException(it) }
                    }
                }
            },
        )
    }
