package io.github.segfawlt.gravityzilla.app

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import io.github.segfawlt.gravityzilla.ui.AppTheme
import io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer

private val Context.agyDataStore: DataStore<Preferences> by preferencesDataStore(
    name = "gravityzilla_prefs",
)

data class SavedClientPrefs(
    val serverUrl: String = "",
    val viewedSessionId: String? = null,
    val preferDarkTheme: Boolean = true,
    val appTheme: AppTheme = AppTheme.OpenCode,
    val appearanceColorScheme: AppearanceColorScheme = AppearanceColorScheme.System,
    val transcriptVerbosity: TranscriptVerbosity = TranscriptVerbosity.Expanded,
    val promptDrafts: Map<String, String> = emptyMap(),
    val btwDrafts: Map<String, String> = emptyMap(),
)

interface ClientPrefsRepository {
    val prefsFlow: Flow<SavedClientPrefs>
    suspend fun loadOnce(): SavedClientPrefs
    suspend fun saveServerUrl(url: String)
    suspend fun saveViewedSessionId(sessionId: String?)
    suspend fun savePreferDarkTheme(preferDark: Boolean)
    suspend fun saveAppTheme(theme: AppTheme)
    suspend fun saveAppearanceColorScheme(scheme: AppearanceColorScheme)
    suspend fun saveTranscriptVerbosity(verbosity: TranscriptVerbosity)
    suspend fun saveDrafts(promptDrafts: Map<String, String>, btwDrafts: Map<String, String>)
}

internal fun resolveAppearanceFromPrefs(rawScheme: String?, legacyDark: Boolean?): AppearanceColorScheme =
    rawScheme?.let(AppearanceColorScheme::fromRawValue)
        ?: when (legacyDark) {
            true -> AppearanceColorScheme.Dark
            false -> AppearanceColorScheme.Light
            null -> AppearanceColorScheme.System
        }

class DataStorePrefsRepository(context: Context) : ClientPrefsRepository {
    private val store = context.applicationContext.agyDataStore

    private object Keys {
        val SERVER_URL = stringPreferencesKey("server_url")
        val VIEWED_SESSION_ID = stringPreferencesKey("viewed_session_id")
        val PREFER_DARK = booleanPreferencesKey("prefer_dark_theme")
        val APP_THEME = stringPreferencesKey("app_theme")
        val APPEARANCE_COLOR_SCHEME = stringPreferencesKey("appearance_color_scheme")
        val TRANSCRIPT_VERBOSITY = stringPreferencesKey("transcript_verbosity")
        val PROMPT_DRAFTS_JSON = stringPreferencesKey("prompt_drafts_json")
        val BTW_DRAFTS_JSON = stringPreferencesKey("btw_drafts_json")
    }

    private val mapSer = MapSerializer(String.serializer(), String.serializer())

    override val prefsFlow: Flow<SavedClientPrefs> = store.data.map { prefs ->
        val rawLegacyDark = prefs[Keys.PREFER_DARK]
        val scheme = resolveAppearanceFromPrefs(prefs[Keys.APPEARANCE_COLOR_SCHEME], rawLegacyDark)
        SavedClientPrefs(
            serverUrl = prefs[Keys.SERVER_URL].orEmpty(),
            viewedSessionId = prefs[Keys.VIEWED_SESSION_ID]?.takeIf { it.isNotBlank() },
            preferDarkTheme = rawLegacyDark ?: true,
            appTheme = prefs[Keys.APP_THEME]?.let(AppTheme::fromRawValue) ?: AppTheme.OpenCode,
            appearanceColorScheme = scheme,
            transcriptVerbosity = prefs[Keys.TRANSCRIPT_VERBOSITY]
                ?.let(TranscriptVerbosity::fromRawValue)
                ?: TranscriptVerbosity.Expanded,
            promptDrafts = decodeMap(prefs[Keys.PROMPT_DRAFTS_JSON]),
            btwDrafts = decodeMap(prefs[Keys.BTW_DRAFTS_JSON]),
        )
    }

    override suspend fun loadOnce(): SavedClientPrefs = prefsFlow.first()

    override suspend fun saveServerUrl(url: String) {
        store.edit { it[Keys.SERVER_URL] = url }
    }

    override suspend fun saveViewedSessionId(sessionId: String?) {
        store.edit {
            if (sessionId.isNullOrBlank()) {
                it.remove(Keys.VIEWED_SESSION_ID)
            } else {
                it[Keys.VIEWED_SESSION_ID] = sessionId
            }
        }
    }

    override suspend fun savePreferDarkTheme(preferDark: Boolean) {
        store.edit {
            it[Keys.PREFER_DARK] = preferDark
            it[Keys.APPEARANCE_COLOR_SCHEME] =
                (if (preferDark) AppearanceColorScheme.Dark else AppearanceColorScheme.Light).rawValue
        }
    }

    override suspend fun saveAppTheme(theme: AppTheme) {
        store.edit { it[Keys.APP_THEME] = theme.rawValue }
    }

    override suspend fun saveAppearanceColorScheme(scheme: AppearanceColorScheme) {
        store.edit {
            it[Keys.APPEARANCE_COLOR_SCHEME] = scheme.rawValue
            when (scheme) {
                AppearanceColorScheme.Dark -> it[Keys.PREFER_DARK] = true
                AppearanceColorScheme.Light -> it[Keys.PREFER_DARK] = false
                AppearanceColorScheme.System -> Unit
            }
        }
    }

    override suspend fun saveTranscriptVerbosity(verbosity: TranscriptVerbosity) {
        store.edit { it[Keys.TRANSCRIPT_VERBOSITY] = verbosity.rawValue }
    }

    override suspend fun saveDrafts(
        promptDrafts: Map<String, String>,
        btwDrafts: Map<String, String>,
    ) {
        val cleanPrompts = promptDrafts.filterValues { it.isNotEmpty() }
        val cleanBtw = btwDrafts.filterValues { it.isNotEmpty() }
        store.edit {
            it[Keys.PROMPT_DRAFTS_JSON] = AgyWireJson.encodeToString(mapSer, cleanPrompts)
            it[Keys.BTW_DRAFTS_JSON] = AgyWireJson.encodeToString(mapSer, cleanBtw)
        }
    }

    private fun decodeMap(raw: String?): Map<String, String> {
        if (raw.isNullOrBlank()) return emptyMap()
        return runCatching { AgyWireJson.decodeFromString(mapSer, raw) }
            .onFailure { err ->
                runCatching { android.util.Log.w("PreferencesStore", "Corrupt drafts JSON; resetting map", err) }
            }
            .getOrDefault(emptyMap())
    }
}

class InMemoryPrefsRepository(
    initial: SavedClientPrefs = SavedClientPrefs(),
) : ClientPrefsRepository {
    private val state = MutableStateFlow(initial)
    override val prefsFlow: Flow<SavedClientPrefs> = state

    override suspend fun loadOnce(): SavedClientPrefs = state.value

    override suspend fun saveServerUrl(url: String) {
        state.update { it.copy(serverUrl = url) }
    }

    override suspend fun saveViewedSessionId(sessionId: String?) {
        state.update { it.copy(viewedSessionId = sessionId) }
    }

    override suspend fun savePreferDarkTheme(preferDark: Boolean) {
        state.update {
            it.copy(
                preferDarkTheme = preferDark,
                appearanceColorScheme = if (preferDark) AppearanceColorScheme.Dark else AppearanceColorScheme.Light,
            )
        }
    }

    override suspend fun saveAppTheme(theme: AppTheme) {
        state.update { it.copy(appTheme = theme) }
    }

    override suspend fun saveAppearanceColorScheme(scheme: AppearanceColorScheme) {
        state.update {
            it.copy(
                appearanceColorScheme = scheme,
                preferDarkTheme = scheme.isDark ?: it.preferDarkTheme,
            )
        }
    }

    override suspend fun saveTranscriptVerbosity(verbosity: TranscriptVerbosity) {
        state.update { it.copy(transcriptVerbosity = verbosity) }
    }

    override suspend fun saveDrafts(
        promptDrafts: Map<String, String>,
        btwDrafts: Map<String, String>,
    ) {
        state.update { it.copy(promptDrafts = promptDrafts, btwDrafts = btwDrafts) }
    }
}
