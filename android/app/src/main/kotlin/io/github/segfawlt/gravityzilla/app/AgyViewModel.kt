package io.github.segfawlt.gravityzilla.app

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import io.github.segfawlt.gravityzilla.net.AgyHttpException
import io.github.segfawlt.gravityzilla.net.AgyRemoteClient
import io.github.segfawlt.gravityzilla.net.AgySseListener
import io.github.segfawlt.gravityzilla.net.TriagePatchResult
import io.github.segfawlt.gravityzilla.net.normalizeHubBaseUrl
import io.github.segfawlt.gravityzilla.replica.FrameCoalescer
import io.github.segfawlt.gravityzilla.replica.OutboxValidator
import io.github.segfawlt.gravityzilla.replica.ReplicaEffect
import io.github.segfawlt.gravityzilla.replica.ReplicaSnapshot
import io.github.segfawlt.gravityzilla.replica.ReplicaStore
import io.github.segfawlt.gravityzilla.ui.AppTheme
import io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.wire.AttachmentPayload
import io.github.segfawlt.gravityzilla.wire.BtwActionRequest
import io.github.segfawlt.gravityzilla.wire.CasOutcome
import io.github.segfawlt.gravityzilla.wire.CreateSessionRequest
import io.github.segfawlt.gravityzilla.wire.EffortLevel
import io.github.segfawlt.gravityzilla.wire.ElicitationReplyAction
import io.github.segfawlt.gravityzilla.wire.ElicitationReplyRequest
import io.github.segfawlt.gravityzilla.wire.FolderCandidateDto
import io.github.segfawlt.gravityzilla.wire.HubEnvelope
import io.github.segfawlt.gravityzilla.wire.PatchSessionModelRequest
import io.github.segfawlt.gravityzilla.wire.PatchTriageRequest
import io.github.segfawlt.gravityzilla.wire.PermissionMode
import io.github.segfawlt.gravityzilla.wire.PromptDelivery
import io.github.segfawlt.gravityzilla.wire.SendPromptRequest
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.TriState
import io.github.segfawlt.gravityzilla.wire.parseFolderInput
import java.io.Closeable
import java.util.UUID
import kotlin.random.Random
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.json.JsonElement
import okhttp3.ConnectionPool

enum class ConnectionStatus {
    DISCONNECTED,
    CONNECTING,
    LIVE,
    RECONNECTING,
    AUTH_ERROR,
}

enum class ActiveWorkspaceTab {
    SESSION,
    BTW,
}

data class PendingOutboxPrompt(
    val sessionId: SessionId,
    val clientMsgId: String,
    val text: String,
    val delivery: PromptDelivery,
    val attachments: List<AttachmentPayload>,
    val errorMessage: String? = null,
    val sending: Boolean = false,
)

data class AppUiState(
    val serverUrl: String = "",
    val connectionStatus: ConnectionStatus = ConnectionStatus.DISCONNECTED,
    val connectionMessage: String? = null,
    val isAppForeground: Boolean = true,
    val isTranscriptVisible: Boolean = true,
    val preferDarkTheme: Boolean = true,
    val appTheme: AppTheme = AppTheme.OpenCode,
    val appearanceColorScheme: AppearanceColorScheme = AppearanceColorScheme.System,
    val transcriptVerbosity: TranscriptVerbosity = TranscriptVerbosity.Compact,
    val viewedSessionId: SessionId? = null,
    val activeTab: ActiveWorkspaceTab = ActiveWorkspaceTab.SESSION,
    val loadingDetail: Boolean = false,
    val loadingOlder: Boolean = false,
    val replica: ReplicaSnapshot = ReplicaSnapshot(),
    val promptDrafts: Map<String, String> = emptyMap(),
    val btwDrafts: Map<String, String> = emptyMap(),
    val pendingAttachments: Map<String, List<AttachmentPayload>> = emptyMap(),
    val pendingOutbox: PendingOutboxPrompt? = null,
    val folderCandidates: List<FolderCandidateDto> = emptyList(),
    val loadingFolders: Boolean = false,
    val snackbarMessage: String? = null,
    val btwSummaryNotice: String? = null,
) {
    val hasConnectionError: Boolean
        get() = io.github.segfawlt.gravityzilla.app.ui.isConnectionErrorState(connectionStatus, connectionMessage)

    fun currentPromptDraft(): String =
        viewedSessionId?.let { promptDrafts[it.value] }.orEmpty()

    fun currentBtwDraft(): String =
        viewedSessionId?.let { btwDrafts[it.value] }.orEmpty()

    fun currentAttachments(): List<AttachmentPayload> =
        viewedSessionId?.let { pendingAttachments[it.value] }.orEmpty()
}

class AgySessionCoordinator(
    private val scope: CoroutineScope,
    private val prefs: ClientPrefsRepository,
    private val sharedPool: ConnectionPool = ConnectionPool(),
    private val backgroundGraceMs: Long = 5_000L,
    private val reconnectBaseDelayMs: Long = 500L,
    private val clientFactory: (String, ConnectionPool) -> AgyRemoteClient = { url, pool ->
        AgyRemoteClient(baseUrl = url, sharedPool = pool)
    },
) {
    private val coalescer = FrameCoalescer()
    val replicaStore = ReplicaStore(coalescer = coalescer)

    private val _uiState = MutableStateFlow(AppUiState())
    val uiState: StateFlow<AppUiState> = _uiState.asStateFlow()

    private val bootstrapMutex = Mutex()
    private val connectionLock = Any()
    @Volatile
    private var client: AgyRemoteClient? = null
    @Volatile
    private var connectionGen: Long = 0L
    @Volatile
    private var bootstrappedGen: Long = 0L
    @Volatile
    private var activeSseToken: Long = 0L
    @Volatile
    private var sseAttempt: Int = 0
    private var connectJob: Job? = null
    private var resyncJob: Job? = null
    private var sseHandle: Closeable? = null
    private var reconnectJob: Job? = null
    private var backgroundDisconnectJob: Job? = null
    private var draftPersistJob: Job? = null
    private var hydrationJob: Job? = null
    private var hydrationToken: Long = 0L
    private var folderJob: Job? = null
    private var folderRequestToken: Long = 0L
    private val coalescerJob: Job
    private val prefsLoadJob: Job
    @Volatile
    private var hasExplicitSessionSelection: Boolean = false
    @Volatile
    private var hasExplicitAppTheme: Boolean = false
    @Volatile
    private var hasExplicitAppearance: Boolean = false
    @Volatile
    private var hasExplicitVerbosity: Boolean = false
    private val mutatedPromptDraftIds = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
    private val mutatedBtwDraftIds = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
    private val btwSubmittingSessions = java.util.concurrent.ConcurrentHashMap.newKeySet<SessionId>()
    private val lastMarkedReadByEpochSession = java.util.concurrent.ConcurrentHashMap<Pair<Long, SessionId>, Long>()

    init {
        coalescerJob = scope.launch {
            coalescer.coalescedFlow().collect { (snap, _) ->
                _uiState.update { it.copy(replica = snap) }
                maybeSendForegroundMarkRead()
            }
        }
        prefsLoadJob = scope.launch {
            val saved = prefs.loadOnce()
            val shouldAutoConnect = connectionGen == 0L && saved.serverUrl.isNotBlank()
            _uiState.update { cur ->
                cur.copy(
                    serverUrl = if (connectionGen == 0L && cur.serverUrl.isEmpty()) saved.serverUrl else cur.serverUrl,
                    preferDarkTheme = if (hasExplicitAppearance) cur.preferDarkTheme else saved.preferDarkTheme,
                    appTheme = if (hasExplicitAppTheme) cur.appTheme else saved.appTheme,
                    appearanceColorScheme = if (hasExplicitAppearance) cur.appearanceColorScheme else saved.appearanceColorScheme,
                    transcriptVerbosity = if (hasExplicitVerbosity) cur.transcriptVerbosity else saved.transcriptVerbosity,
                    viewedSessionId = if (hasExplicitSessionSelection || cur.viewedSessionId != null) {
                        cur.viewedSessionId
                    } else {
                        saved.viewedSessionId?.let(::SessionId)
                    },
                    promptDrafts = saved.promptDrafts.filterKeys { it !in mutatedPromptDraftIds } + cur.promptDrafts,
                    btwDrafts = saved.btwDrafts.filterKeys { it !in mutatedBtwDraftIds } + cur.btwDrafts,
                )
            }
            if (mutatedPromptDraftIds.isNotEmpty() || mutatedBtwDraftIds.isNotEmpty()) {
                scheduleDraftPersist()
            }
            if (shouldAutoConnect) {
                connectIfUntouched(saved.serverUrl)
            }
        }
    }

    fun setThemePreference(preferDark: Boolean) {
        hasExplicitAppearance = true
        val scheme = if (preferDark) AppearanceColorScheme.Dark else AppearanceColorScheme.Light
        _uiState.update { it.copy(preferDarkTheme = preferDark, appearanceColorScheme = scheme) }
        scope.launch { prefs.savePreferDarkTheme(preferDark) }
    }

    fun setAppTheme(theme: AppTheme) {
        hasExplicitAppTheme = true
        _uiState.update { it.copy(appTheme = theme) }
        scope.launch { prefs.saveAppTheme(theme) }
    }

    fun setAppearanceColorScheme(scheme: AppearanceColorScheme) {
        hasExplicitAppearance = true
        _uiState.update {
            it.copy(
                appearanceColorScheme = scheme,
                preferDarkTheme = scheme.isDark ?: it.preferDarkTheme,
            )
        }
        scope.launch { prefs.saveAppearanceColorScheme(scheme) }
    }

    fun setTranscriptVerbosity(verbosity: TranscriptVerbosity) {
        hasExplicitVerbosity = true
        _uiState.update { it.copy(transcriptVerbosity = verbosity) }
        scope.launch { prefs.saveTranscriptVerbosity(verbosity) }
    }

    fun setActiveTab(tab: ActiveWorkspaceTab) {
        _uiState.update { it.copy(activeTab = tab) }
    }

    fun clearSnackbar() {
        _uiState.update { it.copy(snackbarMessage = null) }
    }

    fun clearBtwSummaryNotice() {
        _uiState.update { it.copy(btwSummaryNotice = null) }
    }

    fun onNetworkChanged() {
        val (gen, remote, oldToClose) = synchronized(connectionLock) {
            val activeClient = client ?: return
            if (!_uiState.value.isAppForeground) return
            val curGen = connectionGen
            connectJob?.cancel()
            connectJob = null
            resyncJob?.cancel()
            resyncJob = null
            Triple(curGen, activeClient, detachSseLocked())
        }
        oldToClose?.close()
        sharedPool.evictAll()

        val needSse = synchronized(connectionLock) {
            if (connectionGen != gen || client !== remote || !_uiState.value.isAppForeground) {
                return
            }
            if (bootstrappedGen != gen || replicaStore.current().hubEpoch == 0L) {
                _uiState.update {
                    it.copy(
                        connectionStatus = ConnectionStatus.CONNECTING,
                        connectionMessage = null,
                    )
                }
                startConnectAttemptLocked(gen = gen, remote = remote, persistUrl = false, attempt = 0)
                false
            } else {
                true
            }
        }
        if (needSse) {
            startSseStream(attempt = 0, expectedGen = gen, expectedRemote = remote)
        }
    }

    fun onForegroundChanged(isForeground: Boolean) {
        _uiState.update { it.copy(isAppForeground = isForeground) }
        if (isForeground) {
            var needBootstrap = false
            var needSse = false
            var oldToClose: Closeable? = null
            var targetGen = 0L
            var targetRemote: AgyRemoteClient? = null

            synchronized(connectionLock) {
                backgroundDisconnectJob?.cancel()
                backgroundDisconnectJob = null
                val remote = client
                val gen = connectionGen
                if (remote != null && connectJob?.isActive != true) {
                    targetGen = gen
                    targetRemote = remote
                    if (bootstrappedGen != gen || replicaStore.current().hubEpoch == 0L) {
                        oldToClose = detachSseLocked()
                        needBootstrap = true
                    } else if (sseHandle == null) {
                        reconnectJob?.cancel()
                        reconnectJob = null
                        needSse = true
                    }
                }
            }

            if (needBootstrap && targetRemote != null) {
                val remote = targetRemote!!
                oldToClose?.close()
                sharedPool.evictAll()
                synchronized(connectionLock) {
                    if (connectionGen == targetGen &&
                        client === remote &&
                        _uiState.value.isAppForeground &&
                        connectJob?.isActive != true &&
                        (bootstrappedGen != targetGen || replicaStore.current().hubEpoch == 0L)
                    ) {
                        _uiState.update {
                            it.copy(
                                connectionStatus = ConnectionStatus.CONNECTING,
                                connectionMessage = null,
                            )
                        }
                        startConnectAttemptLocked(
                            gen = targetGen,
                            remote = remote,
                            persistUrl = false,
                            attempt = 0,
                        )
                    }
                }
            } else if (needSse && targetRemote != null) {
                startSseStream(attempt = 0, expectedGen = targetGen, expectedRemote = targetRemote)
            }
            maybeSendForegroundMarkRead()
        } else {
            synchronized(connectionLock) {
                val gen = connectionGen
                backgroundDisconnectJob?.cancel()
                backgroundDisconnectJob = scope.launch {
                    delay(backgroundGraceMs)
                    val shouldClose = synchronized(connectionLock) {
                        connectionGen == gen && !_uiState.value.isAppForeground
                    }
                    if (shouldClose) {
                        closeSseStream()
                    }
                }
            }
        }
    }

    fun connect(rawUrl: String) {
        connectInternal(rawUrl = rawUrl, onlyIfUntouched = false)
    }

    private fun connectIfUntouched(rawUrl: String) {
        connectInternal(rawUrl = rawUrl, onlyIfUntouched = true)
    }

    private fun connectInternal(rawUrl: String, onlyIfUntouched: Boolean) {
        val normalized = normalizeHubBaseUrl(rawUrl).getOrElse { err ->
            if (!onlyIfUntouched) {
                _uiState.update {
                    it.copy(
                        connectionStatus = ConnectionStatus.DISCONNECTED,
                        connectionMessage = err.message,
                    )
                }
            }
            return
        }

        var oldToClose: Closeable? = null
        synchronized(connectionLock) {
            if (onlyIfUntouched && connectionGen != 0L) return
            connectJob?.cancel()
            connectJob = null
            resyncJob?.cancel()
            resyncJob = null
            hydrationJob?.cancel()
            hydrationJob = null
            hydrationToken++
            folderJob?.cancel()
            folderJob = null
            folderRequestToken++
            oldToClose = detachSseLocked()
            val gen = ++connectionGen
            bootstrappedGen = 0L
            sseAttempt = 0
            lastMarkedReadByEpochSession.clear()

            val remote = runCatching { clientFactory(normalized, sharedPool) }.getOrElse { err ->
                client = null
                _uiState.update {
                    it.copy(
                        connectionStatus = ConnectionStatus.DISCONNECTED,
                        connectionMessage = err.message,
                    )
                }
                null
            }
            if (remote != null) {
                client = remote
                _uiState.update {
                    it.copy(
                        serverUrl = normalized,
                        connectionStatus = ConnectionStatus.CONNECTING,
                        connectionMessage = null,
                        loadingDetail = false,
                        loadingOlder = false,
                        loadingFolders = false,
                    )
                }
                startConnectAttemptLocked(
                    gen = gen,
                    remote = remote,
                    persistUrl = !onlyIfUntouched,
                    attempt = 0,
                )
            }
        }
        oldToClose?.close()
    }

    private fun startConnectAttemptLocked(
        gen: Long,
        remote: AgyRemoteClient,
        persistUrl: Boolean,
        attempt: Int,
    ) {
        connectJob?.cancel()
        reconnectJob?.cancel()
        reconnectJob = null
        connectJob = scope.launch {
            if (persistUrl) {
                prefs.saveServerUrl(remote.normalizedBaseUrl)
            }
            runCatching { remote.health() }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    val shouldRetry = synchronized(connectionLock) {
                        if (connectionGen != gen || client !== remote) return@launch
                        val retry = err !is AgyHttpException.TailscaleIdentityRejected &&
                            _uiState.value.isAppForeground
                        handleTransportErrorLocked(err, retrying = retry)
                        retry
                    }
                    if (shouldRetry) {
                        scheduleConnectRetry(gen = gen, remote = remote, nextAttempt = attempt + 1, error = err)
                    }
                    return@launch
                }
            if (connectionGen == gen && client === remote) {
                resyncBootstrapAndHydrate(openSseAfter = true, expectedGen = gen, expectedRemote = remote)
            }
        }
    }

    fun disconnect() {
        val oldToClose = synchronized(connectionLock) {
            connectionGen++
            bootstrappedGen = 0L
            sseAttempt = 0
            connectJob?.cancel()
            connectJob = null
            resyncJob?.cancel()
            resyncJob = null
            hydrationJob?.cancel()
            hydrationJob = null
            hydrationToken++
            folderJob?.cancel()
            folderJob = null
            folderRequestToken++
            val detached = detachSseLocked()
            client = null
            lastMarkedReadByEpochSession.clear()
            _uiState.update {
                it.copy(
                    connectionStatus = ConnectionStatus.DISCONNECTED,
                    connectionMessage = null,
                    loadingDetail = false,
                    loadingOlder = false,
                    loadingFolders = false,
                )
            }
            detached
        }
        oldToClose?.close()
    }

    suspend fun resyncBootstrapAndHydrate(
        openSseAfter: Boolean,
        expectedGen: Long = connectionGen,
        expectedRemote: AgyRemoteClient? = client,
    ) {
        val remote = expectedRemote ?: return
        var sessionToHydrate: SessionId? = null
        var openSseNow = false
        bootstrapMutex.withLock {
            synchronized(connectionLock) {
                if (connectionGen != expectedGen || client !== remote) return
            }
            val prevEpoch = replicaStore.current().hubEpoch
            val boot = runCatching { remote.bootstrap() }.getOrElse { err ->
                if (err is CancellationException) throw err
                var oldToClose: Closeable? = null
                val shouldRetry = synchronized(connectionLock) {
                    if (connectionGen != expectedGen || client !== remote) return
                    val retry = err !is AgyHttpException.TailscaleIdentityRejected &&
                        _uiState.value.isAppForeground
                    if (retry && !openSseAfter) {
                        bootstrappedGen = 0L
                        oldToClose = detachSseLocked()
                    }
                    handleTransportErrorLocked(err, retrying = retry)
                    retry
                }
                oldToClose?.close()
                if (shouldRetry) {
                    scheduleConnectRetry(
                        gen = expectedGen,
                        remote = remote,
                        nextAttempt = 1,
                        error = err,
                    )
                }
                return
            }
            val currentViewed = synchronized(connectionLock) {
                if (connectionGen != expectedGen || client !== remote) return
                if (prevEpoch != 0L && prevEpoch != boot.hubEpoch) {
                    lastMarkedReadByEpochSession.keys.removeAll { it.first != boot.hubEpoch }
                }
                replicaStore.applyBootstrap(boot)
                bootstrappedGen = expectedGen
                val snap = replicaStore.current()
                val viewed = _uiState.value.viewedSessionId
                    ?.takeIf { id -> snap.sessions[id]?.lifecycle?.isActive == true }
                    ?: snap.activeSessionsSorted().firstOrNull()?.id

                if (viewed != null) {
                    replicaStore.beginHydration(viewed)
                }
                hasExplicitSessionSelection = true
                _uiState.update {
                    it.copy(
                        replica = snap,
                        viewedSessionId = viewed,
                        connectionStatus = ConnectionStatus.LIVE,
                        connectionMessage = null,
                    )
                }
                openSseNow = openSseAfter && _uiState.value.isAppForeground
                viewed
            }
            prefs.saveViewedSessionId(currentViewed?.value)
            sessionToHydrate = currentViewed
        }

        if (openSseNow) {
            startSseStream(attempt = 0, expectedGen = expectedGen, expectedRemote = remote)
        }
        val sid = sessionToHydrate
        if (sid != null && synchronized(connectionLock) { connectionGen == expectedGen && client === remote }) {
            synchronized(connectionLock) {
                if (connectionGen != expectedGen || client !== remote) return
                hydrationJob?.cancel()
                val hydToken = ++hydrationToken
                hydrationJob = scope.launch {
                    hydrateSessionInternal(
                        sid,
                        expectedGen = expectedGen,
                        expectedRemote = remote,
                        expectedHydrationToken = hydToken,
                    )
                }
            }
        }
    }

    fun selectSession(sessionId: SessionId) {
        hasExplicitSessionSelection = true
        val changed = _uiState.value.viewedSessionId != sessionId
        _uiState.update {
            it.copy(
                viewedSessionId = sessionId,
                activeTab = if (changed) ActiveWorkspaceTab.SESSION else it.activeTab,
                btwSummaryNotice = null,
            )
        }
        synchronized(connectionLock) {
            val gen = connectionGen
            val remote = client
            if (remote != null) {
                replicaStore.beginHydration(sessionId)
            }
            hydrationJob?.cancel()
            val hydToken = ++hydrationToken
            hydrationJob = scope.launch {
                prefs.saveViewedSessionId(sessionId.value)
                if (remote != null) {
                    hydrateSessionInternal(
                        sessionId,
                        expectedGen = gen,
                        expectedRemote = remote,
                        expectedHydrationToken = hydToken,
                    )
                }
            }
        }
    }

    private suspend fun hydrateSessionInternal(
        sessionId: SessionId,
        expectedGen: Long = connectionGen,
        expectedRemote: AgyRemoteClient? = client,
        expectedHydrationToken: Long = hydrationToken,
    ) {
        val remote = expectedRemote ?: return
        val activeAtStart = synchronized(connectionLock) {
            if (connectionGen != expectedGen || client !== remote || hydrationToken != expectedHydrationToken) {
                return@synchronized false
            }
            replicaStore.beginHydration(sessionId, resetBuffer = false)
            _uiState.update { it.copy(loadingDetail = true) }
            true
        }
        if (!activeAtStart) return
        try {
            val result = runCatching { remote.getSession(sessionId.value, limit = 80) }
            val stillCurrent = synchronized(connectionLock) {
                connectionGen == expectedGen && client === remote && hydrationToken == expectedHydrationToken
            }
            if (!stillCurrent) return

            result.onSuccess { fetched ->
                val applied = synchronized(connectionLock) {
                    if (connectionGen != expectedGen || client !== remote || hydrationToken != expectedHydrationToken) {
                        return@synchronized false
                    }
                    replicaStore.finishHydration(
                        envelope = fetched.envelope,
                        headerCursor = fetched.headerSnapshotSeq,
                        nowMs = System.currentTimeMillis(),
                    )
                }
                if (applied) {
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                    maybeSendForegroundMarkRead()
                }
            }.onFailure { err ->
                if (err is CancellationException) throw err
                val fenced = synchronized(connectionLock) {
                    if (connectionGen != expectedGen || client !== remote || hydrationToken != expectedHydrationToken) {
                        return@synchronized false
                    }
                    replicaStore.cancelHydrationIf(sessionId)
                    true
                }
                if (fenced && _uiState.value.viewedSessionId == sessionId) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "Failed to load session") }
                }
            }
        } finally {
            synchronized(connectionLock) {
                if (connectionGen == expectedGen &&
                    client === remote &&
                    hydrationToken == expectedHydrationToken &&
                    _uiState.value.viewedSessionId == sessionId
                ) {
                    _uiState.update { it.copy(loadingDetail = false) }
                }
            }
        }
    }

    private data class LoadOlderRequest(
        val gen: Long,
        val remote: AgyRemoteClient,
        val epoch: Long,
        val sessionId: String,
        val oldestId: String,
    )

    fun loadOlderMessages() {
        val (gen, remote, epoch, sessionId, oldestId) = synchronized(connectionLock) {
            val active = client ?: return
            val snapshot = replicaStore.current()
            val detail = snapshot.activeDetail ?: return
            if (!detail.hasOlder || _uiState.value.loadingOlder) return
            val oldest = detail.messages.firstOrNull()?.id ?: return
            _uiState.update { it.copy(loadingOlder = true) }
            LoadOlderRequest(connectionGen, active, snapshot.hubEpoch, detail.summary.id.value, oldest)
        }

        scope.launch {
            try {
                runCatching {
                    remote.getSession(
                        sessionId = sessionId,
                        limit = 80,
                        beforeId = oldestId,
                    )
                }.onSuccess { page ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    replicaStore.prependOlderPage(page.envelope)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }.onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update {
                            it.copy(snackbarMessage = err.message ?: "Could not load earlier history")
                        }
                    }
                }
            } finally {
                synchronized(connectionLock) {
                    if (connectionGen == gen && client === remote) {
                        _uiState.update { it.copy(loadingOlder = false) }
                    }
                }
            }
        }
    }

    fun updatePromptDraft(text: String) {
        val sid = _uiState.value.viewedSessionId?.value ?: return
        mutatedPromptDraftIds.add(sid)
        _uiState.update {
            it.copy(promptDrafts = it.promptDrafts + (sid to text))
        }
        scheduleDraftPersist()
    }

    fun updateBtwDraft(text: String) {
        val sid = _uiState.value.viewedSessionId?.value ?: return
        mutatedBtwDraftIds.add(sid)
        _uiState.update {
            it.copy(btwDrafts = it.btwDrafts + (sid to text))
        }
        scheduleDraftPersist()
    }

    fun addAttachment(attachment: AttachmentPayload) {
        val sid = _uiState.value.viewedSessionId?.value ?: return
        val current = _uiState.value.pendingAttachments[sid].orEmpty()
        if (current.size >= OutboxValidator.MAX_ATTACHMENTS) {
            _uiState.update {
                it.copy(snackbarMessage = "Maximum ${OutboxValidator.MAX_ATTACHMENTS} attachments allowed")
            }
            return
        }
        val candidate = current + attachment
        val totalBytes = candidate.sumOf { it.base64Data.encodeToByteArray().size.toLong() }
        if (totalBytes > OutboxValidator.MAX_BASE64_UTF8_BYTES) {
            _uiState.update {
                it.copy(snackbarMessage = "Attachments exceed 14 MB wire limit")
            }
            return
        }
        _uiState.update {
            it.copy(pendingAttachments = it.pendingAttachments + (sid to candidate))
        }
    }

    fun removeAttachment(index: Int) {
        val sid = _uiState.value.viewedSessionId?.value ?: return
        val current = _uiState.value.pendingAttachments[sid].orEmpty()
        if (index !in current.indices) return
        val next = current.toMutableList().apply { removeAt(index) }
        _uiState.update {
            it.copy(pendingAttachments = it.pendingAttachments + (sid to next))
        }
    }

    fun sendCurrentPrompt(delivery: PromptDelivery = PromptDelivery.IMMEDIATE_OR_QUEUE) {
        val sid = _uiState.value.viewedSessionId ?: return
        val text = _uiState.value.currentPromptDraft()
        val attachments = _uiState.value.currentAttachments()

        val reusedClientMsgId = _uiState.value.pendingOutbox
            ?.takeIf { it.sessionId == sid && it.text == text && it.errorMessage != null }
            ?.clientMsgId
            ?: UUID.randomUUID().toString()

        val req = SendPromptRequest(
            clientMsgId = reusedClientMsgId,
            text = text,
            delivery = delivery,
            attachments = attachments,
        )
        OutboxValidator.validatePrompt(req).onFailure { err ->
            _uiState.update { it.copy(snackbarMessage = err.message) }
            return
        }

        val outboxEntry = PendingOutboxPrompt(
            sessionId = sid,
            clientMsgId = reusedClientMsgId,
            text = text,
            delivery = delivery,
            attachments = attachments,
            sending = true,
        )
        _uiState.update { it.copy(pendingOutbox = outboxEntry) }
        dispatchOutboxPrompt(outboxEntry)
    }

    fun retryFailedPrompt() {
        val failed = _uiState.value.pendingOutbox ?: return
        if (failed.sending) return
        val retrying = failed.copy(sending = true, errorMessage = null)
        _uiState.update { it.copy(pendingOutbox = retrying) }
        dispatchOutboxPrompt(retrying)
    }

    fun dismissFailedPrompt() {
        _uiState.update { it.copy(pendingOutbox = null) }
    }

    private fun dispatchOutboxPrompt(entry: PendingOutboxPrompt) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: run {
                _uiState.update {
                    it.copy(
                        pendingOutbox = entry.copy(
                            sending = false,
                            errorMessage = "Not connected to agy-hub",
                        ),
                    )
                }
                return
            }
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            val summary = replicaStore.current().sessions[entry.sessionId]
            if (summary != null && summary.mode == PermissionMode.DEFAULT) {
                try {
                    val updated = remote.patchModel(
                        entry.sessionId.value,
                        PatchSessionModelRequest(expectedRev = summary.rev, mode = PermissionMode.AUTO),
                    )
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        replicaStore.updateSummary(updated)
                        _uiState.update { it.copy(replica = replicaStore.current()) }
                    }
                } catch (err: CancellationException) {
                    throw err
                } catch (err: AgyHttpException.Conflict) {
                    val latest = err.latest
                    if (latest != null && synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        replicaStore.updateSummary(latest)
                        _uiState.update { it.copy(replica = replicaStore.current()) }
                        if (err.errorCode == "rev_mismatch" && latest.mode == PermissionMode.DEFAULT) {
                            runCatching {
                                remote.patchModel(
                                    entry.sessionId.value,
                                    PatchSessionModelRequest(expectedRev = latest.rev, mode = PermissionMode.AUTO),
                                )
                            }.onSuccess { retried ->
                                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                                    replicaStore.updateSummary(retried)
                                    _uiState.update { it.copy(replica = replicaStore.current()) }
                                }
                            }.onFailure { retryErr ->
                                if (retryErr is CancellationException) throw retryErr
                                val retryLatest = (retryErr as? AgyHttpException.Conflict)?.latest
                                if (retryLatest != null && synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                                    replicaStore.updateSummary(retryLatest)
                                    _uiState.update { it.copy(replica = replicaStore.current()) }
                                }
                            }
                        }
                    }
                } catch (_: Throwable) {
                }
            }
            if (synchronized(connectionLock) { !isCurrentLocked(gen, remote, epoch) }) return@launch
            runCatching {
                remote.sendPrompt(
                    sessionId = entry.sessionId.value,
                    req = SendPromptRequest(
                        clientMsgId = entry.clientMsgId,
                        text = entry.text,
                        delivery = entry.delivery,
                        attachments = entry.attachments,
                    ),
                )
            }.onSuccess { ack ->
                if (synchronized(connectionLock) { !isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                ack.session?.let { replicaStore.updateSummary(it) }
                mutatedPromptDraftIds.add(entry.sessionId.value)
                _uiState.update {
                    it.copy(
                        replica = replicaStore.current(),
                        pendingOutbox = null,
                        promptDrafts = it.promptDrafts - entry.sessionId.value,
                        pendingAttachments = it.pendingAttachments - entry.sessionId.value,
                    )
                }
                scheduleDraftPersist()
            }.onFailure { err ->
                if (err is CancellationException) throw err
                if (synchronized(connectionLock) { !isCurrentLocked(gen, remote, epoch) }) return@onFailure
                _uiState.update {
                    it.copy(
                        pendingOutbox = entry.copy(
                            sending = false,
                            errorMessage = err.message ?: "Send failed; tap Retry to resend safely",
                        ),
                    )
                }
            }
        }
    }

    fun cancelActiveTurn() {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val sid = _uiState.value.viewedSessionId ?: return
        scope.launch {
            runCatching { remote.cancelTurn(sid.value) }
                .onSuccess { summary ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    replicaStore.updateSummary(summary)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Cancel failed") }
                    }
                }
        }
    }

    fun patchSessionModel(
        modelId: String? = null,
        desiredEffort: EffortLevel? = null,
        mode: PermissionMode? = null,
        locked: Boolean? = null,
        forceInterrupt: Boolean = false,
    ) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val sid = _uiState.value.viewedSessionId ?: return
        val snap = replicaStore.current()
        val summary = snap.sessions[sid] ?: return
        val effectiveMode = mode ?: PermissionMode.AUTO.takeIf { summary.mode == PermissionMode.DEFAULT }
        val req = PatchSessionModelRequest(
            expectedRev = summary.rev,
            modelId = modelId,
            desiredEffort = desiredEffort,
            mode = effectiveMode,
            locked = locked,
            forceInterruptExpectedSeq = if (forceInterrupt) snap.lastSeq else null,
        )
        scope.launch {
            try {
                val updated = remote.patchModel(sid.value, req)
                if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                replicaStore.updateSummary(updated)
                _uiState.update { it.copy(replica = replicaStore.current()) }
            } catch (err: CancellationException) {
                throw err
            } catch (err: AgyHttpException.Conflict) {
                val latest = err.latest
                if (latest != null && synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    replicaStore.updateSummary(latest)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }
                if (err.errorCode == "rev_mismatch" && latest != null && !forceInterrupt) {
                    val retryReq = req.copy(
                        expectedRev = latest.rev,
                        mode = mode ?: PermissionMode.AUTO.takeIf { latest.mode == PermissionMode.DEFAULT },
                    )
                    try {
                        val retried = remote.patchModel(sid.value, retryReq)
                        if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                        replicaStore.updateSummary(retried)
                        _uiState.update { it.copy(replica = replicaStore.current()) }
                    } catch (retryErr: CancellationException) {
                        throw retryErr
                    } catch (retryErr: AgyHttpException.Conflict) {
                        val retryLatest = retryErr.latest
                        if (retryLatest != null && synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                            replicaStore.updateSummary(retryLatest)
                            _uiState.update { it.copy(replica = replicaStore.current()) }
                        }
                        if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                            _uiState.update { it.copy(snackbarMessage = retryErr.message ?: "Model update failed") }
                        }
                    } catch (retryErr: Throwable) {
                        if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                            _uiState.update { it.copy(snackbarMessage = retryErr.message ?: "Model update failed") }
                        }
                    }
                } else if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "Model update failed") }
                }
            } catch (err: Throwable) {
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "Model update failed") }
                }
            }
        }
    }

    fun togglePinModel(canonicalOrRawModelId: String) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val currentlyPinned = replicaStore.current().pinnedModelIds.contains(canonicalOrRawModelId)
        scope.launch {
            runCatching {
                if (currentlyPinned) {
                    remote.unpinModel(canonicalOrRawModelId)
                } else {
                    remote.pinModel(canonicalOrRawModelId)
                }
            }.onSuccess { updatedPins ->
                if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                replicaStore.updatePinnedModels(updatedPins)
                _uiState.update { it.copy(replica = replicaStore.current()) }
            }.onFailure { err ->
                if (err is CancellationException) throw err
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "Pin update failed") }
                }
            }
        }
    }

    fun refreshFolders(query: String = "") {
        val currentCwd = _uiState.value.viewedSessionId
            ?.let { replicaStore.current().sessions[it]?.cwd }
        synchronized(connectionLock) {
            val remote = client ?: return
            val gen = connectionGen
            folderJob?.cancel()
            val token = ++folderRequestToken
            _uiState.update { it.copy(loadingFolders = true) }
            folderJob = scope.launch {
                try {
                    runCatching { remote.getFolders(query = query, cwd = currentCwd) }
                        .onSuccess { list ->
                            if (!synchronized(connectionLock) {
                                    isCurrentLocked(gen, remote, epoch = 0L) && folderRequestToken == token
                                }
                            ) {
                                return@onSuccess
                            }
                            _uiState.update { it.copy(folderCandidates = list) }
                        }
                        .onFailure { err ->
                            if (err is CancellationException) throw err
                            if (synchronized(connectionLock) {
                                    isCurrentLocked(gen, remote, epoch = 0L) && folderRequestToken == token
                                }
                            ) {
                                _uiState.update {
                                    it.copy(snackbarMessage = err.message ?: "Failed to browse folders")
                                }
                            }
                        }
                } finally {
                    synchronized(connectionLock) {
                        if (isCurrentLocked(gen, remote, epoch = 0L) && folderRequestToken == token) {
                            _uiState.update { it.copy(loadingFolders = false) }
                        }
                    }
                }
            }
        }
    }

    fun setTranscriptVisible(visible: Boolean) {
        var becameVisible = false
        _uiState.update { cur ->
            becameVisible = false
            if (cur.isTranscriptVisible == visible) {
                cur
            } else {
                becameVisible = visible
                cur.copy(isTranscriptVisible = visible)
            }
        }
        if (becameVisible) {
            maybeSendForegroundMarkRead()
        }
    }

    fun launchOrCreateSession(
        rawFolderInput: String,
        title: String? = null,
        modelId: String? = null,
        parentId: String? = null,
    ) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val parsed = parseFolderInput(rawFolderInput)
        val currentCwd = _uiState.value.viewedSessionId
            ?.let { replicaStore.current().sessions[it]?.cwd }
        scope.launch {
            val initialCandidates = _uiState.value.folderCandidates
            var resolvedCwd = resolveNewSessionCwd(
                rawPathQuery = parsed.pathQuery,
                currentCwd = currentCwd,
                candidates = initialCandidates,
                allowPartialMatch = false,
            )
            val trimmedQuery = parsed.pathQuery.trim()
            val needsFolderLookup = (trimmedQuery.isEmpty() && resolvedCwd == null) ||
                (trimmedQuery.isNotEmpty() && !trimmedQuery.startsWith("/") && resolvedCwd?.startsWith("/") != true)
            if (needsFolderLookup) {
                val fetchResult = runCatching { remote.getFolders(query = trimmedQuery, cwd = currentCwd) }
                val fetchErr = fetchResult.exceptionOrNull()
                if (fetchErr is CancellationException) throw fetchErr
                val fresh = fetchResult.getOrNull().orEmpty()
                resolvedCwd = resolveNewSessionCwd(
                    rawPathQuery = parsed.pathQuery,
                    currentCwd = currentCwd,
                    candidates = if (fetchErr == null) fresh else initialCandidates,
                    allowPartialMatch = fetchErr == null,
                )
                if (fetchErr != null && resolvedCwd?.startsWith("/") != true) {
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update {
                            it.copy(snackbarMessage = fetchErr.message ?: "Failed to resolve project folder")
                        }
                    }
                    return@launch
                }
            }
            if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
            val finalCwd = resolvedCwd?.trim()?.takeIf { it.isNotEmpty() }
            if (finalCwd == null) {
                _uiState.update { it.copy(snackbarMessage = "Project path is required") }
                return@launch
            }
            createSessionDirect(
                remote = remote,
                cwd = finalCwd,
                worktreeSlug = parsed.worktreeSlug,
                title = title?.trim()?.takeIf { it.isNotEmpty() },
                modelId = modelId,
                parentId = parentId,
            )
        }
    }

    private suspend fun createSessionDirect(
        remote: AgyRemoteClient,
        cwd: String,
        worktreeSlug: String?,
        title: String?,
        modelId: String?,
        parentId: String?,
    ) {
        val (expectedGen, epoch) = synchronized(connectionLock) {
            if (client !== remote) return
            connectionGen to replicaStore.current().hubEpoch
        }
        runCatching {
            remote.createSession(
                CreateSessionRequest(
                    cwd = cwd,
                    title = title,
                    autoWorktreeSlug = worktreeSlug,
                    parentId = parentId,
                    modelId = modelId,
                    organizerTriage = false,
                ),
            )
        }.onSuccess { created ->
            if (!synchronized(connectionLock) { isCurrentLocked(expectedGen, remote, epoch) }) return@onSuccess
            val finalSummary = if (created.mode == PermissionMode.DEFAULT) {
                runCatching {
                    remote.patchModel(
                        created.id.value,
                        PatchSessionModelRequest(expectedRev = created.rev, mode = PermissionMode.AUTO),
                    )
                }.getOrElse { err ->
                    if (err is CancellationException) throw err
                    created
                }
            } else {
                created
            }
            if (!synchronized(connectionLock) { isCurrentLocked(expectedGen, remote, epoch) }) return@onSuccess
            replicaStore.updateSummary(finalSummary)
            _uiState.update { it.copy(replica = replicaStore.current()) }
            selectSession(finalSummary.id)
        }.onFailure { err ->
            if (err is CancellationException) throw err
            if (synchronized(connectionLock) { isCurrentLocked(expectedGen, remote, epoch) }) {
                _uiState.update { it.copy(snackbarMessage = err.message ?: "Create session failed") }
            }
        }
    }

    fun renameSession(sessionId: SessionId, newTitle: String) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching { remote.renameSession(sessionId.value, newTitle) }
                .onSuccess { summary ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    replicaStore.updateSummary(summary)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Rename failed") }
                    }
                }
        }
    }

    fun archiveSession(sessionId: SessionId) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching { remote.archiveSession(sessionId.value) }
                .onSuccess { summary ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    replicaStore.updateSummary(summary)
                    val snap = replicaStore.current()
                    val nextViewed = if (_uiState.value.viewedSessionId == sessionId) {
                        snap.activeSessionsSorted().firstOrNull()?.id
                    } else {
                        _uiState.value.viewedSessionId
                    }
                    hasExplicitSessionSelection = true
                    _uiState.update {
                        it.copy(
                            replica = snap,
                            viewedSessionId = nextViewed,
                            snackbarMessage = "Archived \"${summary.title}\"",
                        )
                    }
                    if (nextViewed != null && nextViewed != sessionId) {
                        synchronized(connectionLock) {
                            if (isCurrentLocked(gen, remote, epoch)) {
                                replicaStore.beginHydration(nextViewed)
                                hydrationJob?.cancel()
                                val hydToken = ++hydrationToken
                                hydrationJob = scope.launch {
                                    hydrateSessionInternal(
                                        nextViewed,
                                        expectedGen = gen,
                                        expectedRemote = remote,
                                        expectedHydrationToken = hydToken,
                                    )
                                }
                            }
                        }
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Archive failed") }
                    }
                }
        }
    }

    fun unarchiveSession(sessionId: SessionId) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching { remote.unarchiveSession(sessionId.value) }
                .onSuccess { summary ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    replicaStore.updateSummary(summary)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                    selectSession(summary.id)
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Unarchive failed") }
                    }
                }
        }
    }

    fun deleteSession(sessionId: SessionId) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val rev = replicaStore.current().sessions[sessionId]?.rev
        scope.launch {
            runCatching { remote.deleteSession(sessionId.value, expectedRev = rev) }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Delete failed") }
                    }
                }
        }
    }

    fun patchTriage(
        sessionId: SessionId,
        parked: Boolean? = null,
        cluster: TriState<String> = TriState.Unchanged,
        waitingOn: Set<SessionId>? = null,
    ) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val summary = replicaStore.current().sessions[sessionId] ?: return
        val req = PatchTriageRequest(
            expectedTriageRev = summary.triage.rev,
            parked = parked,
            cluster = cluster,
            waitingOn = waitingOn,
        )
        scope.launch {
            runCatching { remote.patchTriage(sessionId.value, req) }
                .onSuccess { result ->
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@onSuccess
                    when (result) {
                        is TriagePatchResult.Applied -> {
                            replicaStore.updateSummary(result.summary)
                            _uiState.update { it.copy(replica = replicaStore.current()) }
                        }
                        is TriagePatchResult.Conflict -> {
                            replicaStore.updateSummary(result.latest)
                            _uiState.update {
                                it.copy(
                                    replica = replicaStore.current(),
                                    snackbarMessage = "Triage updated elsewhere (rev ${result.latest.triage.rev}); refreshed latest state",
                                )
                            }
                        }
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Triage update failed") }
                    }
                }
        }
    }

    fun replyDialog(requestId: String, choice: String) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching { remote.replyDialog(requestId, choice) }
                .onSuccess { outcome ->
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        replicaStore.resolveDialogLocal(requestId)
                        _uiState.update { it.copy(replica = replicaStore.current()) }
                        handleCasFeedback("Approval", outcome)
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Dialog reply failed") }
                    }
                }
        }
    }

    fun replyElicitation(
        requestId: String,
        action: ElicitationReplyAction,
        values: Map<String, JsonElement> = emptyMap(),
    ) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching {
                remote.replyElicitation(
                    requestId = requestId,
                    req = ElicitationReplyRequest(action = action, values = values),
                )
            }.onSuccess { outcome ->
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    replicaStore.resolveElicitationLocal(requestId)
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                    handleCasFeedback("Form response", outcome)
                }
            }.onFailure { err ->
                if (err is CancellationException) throw err
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "Elicitation reply failed") }
                }
            }
        }
    }

    fun triggerToastAction(toastId: String, actionId: String, undoToken: String? = null) {
        if (actionId == "dismiss") {
            replicaStore.resolveToastLocal(toastId)
            _uiState.update { it.copy(replica = replicaStore.current()) }
            val (gen, remote, epoch) = synchronized(connectionLock) {
                val active = client ?: return
                Triple(connectionGen, active, replicaStore.current().hubEpoch)
            }
            scope.launch {
                runCatching { remote.toastAction(toastId, actionId, undoToken) }
                    .onFailure { err -> if (err is CancellationException) throw err }
            }
            return
        }
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        scope.launch {
            runCatching { remote.toastAction(toastId, actionId, undoToken) }
                .onSuccess { outcome ->
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        handleCasFeedback("Action", outcome)
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        _uiState.update { it.copy(snackbarMessage = err.message ?: "Toast action failed") }
                    }
                }
        }
    }

    fun submitBtwPrompt() {
        val sid = _uiState.value.viewedSessionId ?: return
        val rawDraft = _uiState.value.currentBtwDraft()
        val trimmed = rawDraft.trim()
        val detail = replicaStore.current().activeDetail?.takeIf { it.summary.id == sid }
        val existingTabId = detail?.activeBtwTab
            ?.takeIf { id -> detail.btwTabs.any { it.id == id } }
            ?: detail?.btwTabs?.firstOrNull()?.id

        if (detail != null && existingTabId != null) {
            if (trimmed.isNotEmpty()) {
                runBtwAction(BtwActionRequest.Prompt(tabId = existingTabId, text = trimmed), submittedDraft = rawDraft)
            }
            return
        }
        if (detail != null && trimmed.isEmpty()) {
            runBtwAction(BtwActionRequest.NewTab())
            return
        }
        if (detail == null && trimmed.isEmpty()) {
            return
        }
        val (gen, remote, epoch) = synchronized(connectionLock) {
            Triple(connectionGen, client ?: return, replicaStore.current().hubEpoch)
        }
        if (!btwSubmittingSessions.add(sid)) return
        scope.launch {
            try {
                val targetTabId = if (detail == null) {
                    synchronized(connectionLock) { hydrationJob }?.join()
                    if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                    var hydratedDetail = replicaStore.current().activeDetail?.takeIf { it.summary.id == sid }
                    if (hydratedDetail == null) {
                        val tok = synchronized(connectionLock) {
                            if (!isCurrentLocked(gen, remote, epoch) || _uiState.value.viewedSessionId != sid) {
                                null
                            } else {
                                ++hydrationToken
                            }
                        } ?: return@launch
                        hydrateSessionInternal(
                            sid,
                            expectedGen = gen,
                            expectedRemote = remote,
                            expectedHydrationToken = tok,
                        )
                        if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                        hydratedDetail = replicaStore.current().activeDetail?.takeIf { it.summary.id == sid }
                            ?: return@launch
                    }
                    hydratedDetail.activeBtwTab
                        ?.takeIf { id -> hydratedDetail.btwTabs.any { it.id == id } }
                        ?: hydratedDetail.btwTabs.firstOrNull()?.id
                        ?: createNewBtwTab(gen, remote, epoch, sid)
                } else {
                    createNewBtwTab(gen, remote, epoch, sid)
                }
                val versionBeforePrompt = replicaStore.btwStateVersion()
                val (resp, expectedVersion) = try {
                    remote.btwAction(
                        sid.value,
                        BtwActionRequest.Prompt(tabId = targetTabId, text = trimmed),
                    ) to versionBeforePrompt
                } catch (err: AgyHttpException.NotFound) {
                    recoverBtwPromptAfterNotFound(
                        gen,
                        remote,
                        epoch,
                        sid,
                        BtwActionRequest.Prompt(tabId = targetTabId, text = trimmed),
                    )
                }
                if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                if (replicaStore.updateBtwTabsIfUnchanged(sid, resp.tabs, resp.activeTab, expectedVersion)) {
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }
                mutatedBtwDraftIds.add(sid.value)
                _uiState.update { cur ->
                    val nextDrafts = if (cur.btwDrafts[sid.value] == rawDraft) {
                        cur.btwDrafts - sid.value
                    } else {
                        cur.btwDrafts
                    }
                    cur.copy(btwDrafts = nextDrafts)
                }
                scheduleDraftPersist()
            } catch (err: CancellationException) {
                throw err
            } catch (err: Throwable) {
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "/btw action failed") }
                }
            } finally {
                btwSubmittingSessions.remove(sid)
            }
        }
    }

    private suspend fun createNewBtwTab(
        gen: Long,
        remote: AgyRemoteClient,
        epoch: Long,
        sid: SessionId,
    ): String {
        val versionBeforeCreate = replicaStore.btwStateVersion()
        val created = remote.btwAction(sid.value, BtwActionRequest.NewTab())
        if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
            throw CancellationException("Connection superseded during /btw tab creation")
        }
        if (replicaStore.updateBtwTabsIfUnchanged(sid, created.tabs, created.activeTab, versionBeforeCreate)) {
            _uiState.update { it.copy(replica = replicaStore.current()) }
        }
        val liveDetail = replicaStore.current().activeDetail?.takeIf { it.summary.id == sid }
        return created.activeTab
            ?: created.tabs.lastOrNull()?.id
            ?: liveDetail?.activeBtwTab?.takeIf { id -> liveDetail.btwTabs.any { it.id == id } }
            ?: liveDetail?.btwTabs?.lastOrNull()?.id
            ?: error("Failed to create /btw tab")
    }

    private suspend fun recoverBtwPromptAfterNotFound(
        gen: Long,
        remote: AgyRemoteClient,
        epoch: Long,
        sid: SessionId,
        prompt: BtwActionRequest.Prompt,
    ): Pair<io.github.segfawlt.gravityzilla.wire.BtwActionResponse, Long> {
        val versionBeforeFetch = replicaStore.btwStateVersion()
        val fetched = remote.getSession(sid.value, limit = 80)
        if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
            throw CancellationException("Connection superseded during /btw recovery")
        }
        replicaStore.updateSummary(fetched.envelope.summary)
        replicaStore.updateBtwTabsIfUnchanged(
            sid,
            fetched.envelope.btwTabs,
            fetched.envelope.activeBtwTab,
            versionBeforeFetch,
        )
        _uiState.update { it.copy(replica = replicaStore.current()) }
        val liveDetail = replicaStore.current().activeDetail?.takeIf { it.summary.id == sid }
        val tabsSource = liveDetail?.btwTabs ?: fetched.envelope.btwTabs
        val activeTabSource = if (liveDetail != null) liveDetail.activeBtwTab else fetched.envelope.activeBtwTab
        val recoveredTabId = activeTabSource
            ?.takeIf { id -> tabsSource.any { it.id == id } }
            ?: tabsSource.firstOrNull()?.id
            ?: createNewBtwTab(gen, remote, epoch, sid)
        val versionBeforeRetry = replicaStore.btwStateVersion()
        return remote.btwAction(sid.value, prompt.copy(tabId = recoveredTabId)) to versionBeforeRetry
    }

    fun runBtwAction(action: BtwActionRequest, submittedDraft: String? = null) {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            Triple(connectionGen, client ?: return, replicaStore.current().hubEpoch)
        }
        val sid = _uiState.value.viewedSessionId ?: return
        val versionBefore = replicaStore.btwStateVersion()
        scope.launch {
            try {
                val (resp, expectedVersion) = try {
                    remote.btwAction(sid.value, action) to versionBefore
                } catch (err: AgyHttpException.NotFound) {
                    if (action is BtwActionRequest.Prompt) {
                        recoverBtwPromptAfterNotFound(gen, remote, epoch, sid, action)
                    } else {
                        throw err
                    }
                }
                if (!synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) return@launch
                if (replicaStore.updateBtwTabsIfUnchanged(sid, resp.tabs, resp.activeTab, expectedVersion)) {
                    _uiState.update { it.copy(replica = replicaStore.current()) }
                }
                if (action is BtwActionRequest.Prompt) {
                    mutatedBtwDraftIds.add(sid.value)
                    _uiState.update { cur ->
                        val nextDrafts = if (submittedDraft == null || cur.btwDrafts[sid.value] == submittedDraft) {
                            cur.btwDrafts - sid.value
                        } else {
                            cur.btwDrafts
                        }
                        cur.copy(btwDrafts = nextDrafts)
                    }
                    scheduleDraftPersist()
                }
                resp.summaryText?.takeIf { it.isNotBlank() }?.let { summary ->
                    _uiState.update { it.copy(btwSummaryNotice = summary) }
                }
                resp.promotedSession?.let { promoted ->
                    replicaStore.updateSummary(promoted)
                    _uiState.update {
                        it.copy(
                            replica = replicaStore.current(),
                            snackbarMessage = "Promoted /btw tab to \"${promoted.title}\"",
                        )
                    }
                    selectSession(promoted.id)
                }
            } catch (err: CancellationException) {
                throw err
            } catch (err: Throwable) {
                if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                    _uiState.update { it.copy(snackbarMessage = err.message ?: "/btw action failed") }
                }
            }
        }
    }

    private fun handleCasFeedback(label: String, outcome: CasOutcome) {
        when (outcome) {
            CasOutcome.APPLIED -> Unit
            CasOutcome.CONFLICT -> _uiState.update {
                it.copy(snackbarMessage = "$label already answered on another device")
            }
            CasOutcome.GONE -> _uiState.update {
                it.copy(snackbarMessage = "$label expired or was canceled")
            }
        }
    }

    private fun isCurrentLocked(gen: Long, remote: AgyRemoteClient, epoch: Long): Boolean =
        connectionGen == gen && client === remote && (epoch == 0L || replicaStore.current().hubEpoch == epoch)

    private fun maybeSendForegroundMarkRead() {
        val (gen, remote, epoch) = synchronized(connectionLock) {
            val active = client ?: return
            Triple(connectionGen, active, replicaStore.current().hubEpoch)
        }
        val state = _uiState.value
        if (epoch <= 0L) return
        val cmd = replicaStore.computeMarkReadIfForeground(
            isAppForeground = state.isAppForeground,
            viewedSessionId = state.viewedSessionId,
            isTranscriptVisible = state.isTranscriptVisible,
        ) ?: return

        val key = epoch to cmd.sessionId
        val prevMarked = lastMarkedReadByEpochSession[key] ?: 0L
        if (cmd.upToSeq <= prevMarked) return
        lastMarkedReadByEpochSession[key] = cmd.upToSeq

        scope.launch {
            runCatching { remote.markSessionRead(cmd.sessionId.value, cmd.upToSeq) }
                .onSuccess { summary ->
                    if (synchronized(connectionLock) { isCurrentLocked(gen, remote, epoch) }) {
                        replicaStore.updateSummary(summary)
                        _uiState.update { it.copy(replica = replicaStore.current()) }
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) throw err
                    if (synchronized(connectionLock) { connectionGen == gen && client === remote }) {
                        lastMarkedReadByEpochSession.remove(key, cmd.upToSeq)
                    }
                }
        }
    }

    private fun startSseStream(
        attempt: Int,
        expectedGen: Long = connectionGen,
        expectedRemote: AgyRemoteClient? = client,
    ) {
        val remote = expectedRemote ?: return
        if (!_uiState.value.isAppForeground) return

        val (shouldBootstrap, oldToClose, token) = synchronized(connectionLock) {
            if (connectionGen != expectedGen || client !== remote) return
            if (bootstrappedGen != expectedGen || replicaStore.current().hubEpoch == 0L) {
                if (connectJob?.isActive != true) {
                    startConnectAttemptLocked(
                        gen = expectedGen,
                        remote = remote,
                        persistUrl = false,
                        attempt = attempt,
                    )
                }
                Triple(true, null, 0L)
            } else {
                val detached = detachSseLocked()
                Triple(false, detached, activeSseToken)
            }
        }
        oldToClose?.close()
        if (shouldBootstrap) return

        val stillCurrent = synchronized(connectionLock) {
            connectionGen == expectedGen &&
                client === remote &&
                activeSseToken == token &&
                _uiState.value.isAppForeground
        }
        if (!stillCurrent) return

        val cursor = replicaStore.current().sseCursor()
        val handle = remote.openEventsStream(
            sinceCursor = cursor,
            listener = object : AgySseListener {
                override fun onOpen() {
                    synchronized(connectionLock) {
                        if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                        if (bootstrappedGen != expectedGen || replicaStore.current().hubEpoch == 0L) return
                        sseAttempt = 0
                        reconnectJob?.cancel()
                        reconnectJob = null
                        _uiState.update {
                            it.copy(
                                connectionStatus = ConnectionStatus.LIVE,
                                connectionMessage = null,
                            )
                        }
                    }
                }

                override fun onEnvelope(envelope: HubEnvelope, eventId: String?) {
                    if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                    val effect = replicaStore.applyEnvelope(
                        env = envelope,
                        nowMs = System.currentTimeMillis(),
                    )
                    when (effect) {
                        ReplicaEffect.ResyncBootstrap -> {
                            synchronized(connectionLock) {
                                if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                                resyncJob?.cancel()
                                resyncJob = scope.launch {
                                    resyncBootstrapAndHydrate(
                                        openSseAfter = false,
                                        expectedGen = expectedGen,
                                        expectedRemote = remote,
                                    )
                                }
                            }
                        }
                        is ReplicaEffect.SessionRemoved -> {
                            if (_uiState.value.viewedSessionId == effect.sessionId) {
                                val next = replicaStore.current().activeSessionsSorted().firstOrNull()?.id
                                hasExplicitSessionSelection = true
                                _uiState.update { it.copy(viewedSessionId = next) }
                                if (next != null) {
                                    synchronized(connectionLock) {
                                        if (connectionGen == expectedGen && client === remote) {
                                            replicaStore.beginHydration(next)
                                            hydrationJob?.cancel()
                                            val hydToken = ++hydrationToken
                                            hydrationJob = scope.launch {
                                                hydrateSessionInternal(
                                                    next,
                                                    expectedGen = expectedGen,
                                                    expectedRemote = remote,
                                                    expectedHydrationToken = hydToken,
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        else -> Unit
                    }
                }

                override fun onClosed() {
                    val nextAttempt = synchronized(connectionLock) {
                        if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                        ++sseAttempt
                    }
                    scheduleReconnect(expectedGen, remote, nextAttempt, null)
                }

                override fun onFailure(error: Throwable, httpStatus: Int?) {
                    if (httpStatus == 403) {
                        val oldToClose = synchronized(connectionLock) {
                            if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                            val detached = detachSseLocked()
                            handleTransportErrorLocked(error, retrying = false)
                            detached
                        }
                        oldToClose?.close()
                    } else {
                        val nextAttempt = synchronized(connectionLock) {
                            if (connectionGen != expectedGen || client !== remote || activeSseToken != token) return
                            ++sseAttempt
                        }
                        scheduleReconnect(expectedGen, remote, nextAttempt, error)
                    }
                }
            },
        )
        val racedHandle = synchronized(connectionLock) {
            if (connectionGen == expectedGen &&
                client === remote &&
                activeSseToken == token &&
                _uiState.value.isAppForeground
            ) {
                sseHandle = handle
                null
            } else {
                handle
            }
        }
        racedHandle?.close()
    }

    private fun computeRetryDelayMs(nextAttempt: Int): Long {
        val baseDelay = (reconnectBaseDelayMs * (1L shl nextAttempt.coerceAtMost(5))).coerceAtMost(15_000L)
        val jitter = if (baseDelay > 0L) Random.nextLong(0L, minOf(400L, baseDelay)) else 0L
        return baseDelay + jitter
    }

    private fun scheduleConnectRetry(
        gen: Long,
        remote: AgyRemoteClient,
        nextAttempt: Int,
        error: Throwable?,
    ) {
        val delayMs = computeRetryDelayMs(nextAttempt)
        synchronized(connectionLock) {
            if (connectionGen != gen || client !== remote || !_uiState.value.isAppForeground) return
            reconnectJob?.cancel()
            reconnectJob = scope.launch {
                delay(delayMs)
                synchronized(connectionLock) {
                    if (connectionGen != gen || client !== remote || !_uiState.value.isAppForeground) return@launch
                    if (connectJob?.isActive == true) return@launch
                    startConnectAttemptLocked(
                        gen = gen,
                        remote = remote,
                        persistUrl = false,
                        attempt = nextAttempt,
                    )
                }
            }
        }
    }

    private fun scheduleReconnect(
        expectedGen: Long,
        remote: AgyRemoteClient,
        nextAttempt: Int,
        error: Throwable?,
    ) {
        val oldToClose = synchronized(connectionLock) {
            if (connectionGen != expectedGen || client !== remote || !_uiState.value.isAppForeground) return
            detachSseLocked()
        }
        oldToClose?.close()

        val delayMs = computeRetryDelayMs(nextAttempt)
        synchronized(connectionLock) {
            if (connectionGen != expectedGen || client !== remote || !_uiState.value.isAppForeground) return
            _uiState.update {
                it.copy(
                    connectionStatus = ConnectionStatus.RECONNECTING,
                    connectionMessage = if (error == null) null else (error.message ?: "Lost live stream connection; retrying..."),
                )
            }
            reconnectJob?.cancel()
            reconnectJob = scope.launch {
                delay(delayMs)
                if (connectionGen == expectedGen && client === remote && _uiState.value.isAppForeground) {
                    startSseStream(
                        attempt = nextAttempt,
                        expectedGen = expectedGen,
                        expectedRemote = remote,
                    )
                }
            }
        }
    }

    private fun detachSseLocked(): Closeable? {
        activeSseToken++
        reconnectJob?.cancel()
        reconnectJob = null
        val old = sseHandle
        sseHandle = null
        return old
    }

    private fun closeSseStream() {
        val old = synchronized(connectionLock) { detachSseLocked() }
        old?.close()
    }

    private fun handleTransportErrorLocked(err: Throwable, retrying: Boolean) {
        val (status, message) = when (err) {
            is AgyHttpException.TailscaleIdentityRejected ->
                ConnectionStatus.AUTH_ERROR to
                    "Tailscale identity rejected (403). Confirm Tailscale VPN is logged into your owner tailnet and Funnel is off."
            is AgyHttpException.TailscaleUnavailable ->
                (if (retrying) ConnectionStatus.RECONNECTING else ConnectionStatus.DISCONNECTED) to
                    "Host Tailscale daemon unavailable (503). Verify tailscaled and agy-remote on your PC."
            else ->
                (if (retrying) ConnectionStatus.RECONNECTING else ConnectionStatus.DISCONNECTED) to
                    (err.message ?: "Cannot reach host; check Tailscale VPN and `agy-remote status`")
        }
        _uiState.update {
            it.copy(
                connectionStatus = status,
                connectionMessage = message,
            )
        }
    }

    fun close() {
        val oldToClose = synchronized(connectionLock) {
            connectionGen++
            bootstrappedGen = 0L
            sseAttempt = 0
            coalescerJob.cancel()
            prefsLoadJob.cancel()
            connectJob?.cancel()
            connectJob = null
            resyncJob?.cancel()
            resyncJob = null
            backgroundDisconnectJob?.cancel()
            backgroundDisconnectJob = null
            hydrationJob?.cancel()
            hydrationJob = null
            hydrationToken++
            folderJob?.cancel()
            folderJob = null
            folderRequestToken++
            draftPersistJob?.cancel()
            draftPersistJob = null
            val detached = detachSseLocked()
            client = null
            lastMarkedReadByEpochSession.clear()
            detached
        }
        oldToClose?.close()
        sharedPool.evictAll()
    }

    private fun scheduleDraftPersist() {
        draftPersistJob?.cancel()
        draftPersistJob = scope.launch {
            delay(350L)
            val s = _uiState.value
            prefs.saveDrafts(s.promptDrafts, s.btwDrafts)
        }
    }
}

internal fun resolveNewSessionCwd(
    rawPathQuery: String,
    currentCwd: String?,
    candidates: List<FolderCandidateDto>,
    allowPartialMatch: Boolean = true,
): String? {
    val trimmed = rawPathQuery.trim()
    if (trimmed.isEmpty()) {
        return currentCwd?.takeIf { it.isNotBlank() }
            ?: candidates.firstOrNull()?.cwd?.takeIf { it.isNotBlank() }
    }
    candidates.firstOrNull {
        it.cwd == trimmed ||
            it.displayPath.equals(trimmed, ignoreCase = true) ||
            it.name.equals(trimmed, ignoreCase = true)
    }?.let { return it.cwd }

    val homePrefix = candidates.firstNotNullOfOrNull { c ->
        if (c.displayPath.startsWith("~/")) {
            val rel = c.displayPath.removePrefix("~")
            if (c.cwd.endsWith(rel)) c.cwd.removeSuffix(rel) else null
        } else {
            null
        }
    }
    if (trimmed == "~") {
        return homePrefix?.trimEnd('/')?.ifEmpty { "/" } ?: "~"
    }
    if (trimmed.startsWith("~/")) {
        val suffix = trimmed.removePrefix("~/")
        if (!homePrefix.isNullOrBlank()) {
            return "${homePrefix.trimEnd('/')}/$suffix"
        }
        return trimmed
    }

    if (allowPartialMatch && !trimmed.startsWith("/")) {
        val partial = candidates.filter {
            it.name.contains(trimmed, ignoreCase = true) ||
                it.displayPath.contains(trimmed, ignoreCase = true)
        }
        if (partial.size == 1) {
            return partial.single().cwd
        }
    }
    return trimmed
}

class AgyViewModel(application: Application) : AndroidViewModel(application) {
    val coordinator = AgySessionCoordinator(
        scope = viewModelScope,
        prefs = DataStorePrefsRepository(application),
    )
    val uiState: StateFlow<AppUiState> = coordinator.uiState

    override fun onCleared() {
        coordinator.close()
        super.onCleared()
    }
}
