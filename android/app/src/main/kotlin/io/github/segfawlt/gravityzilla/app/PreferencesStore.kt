package io.github.segfawlt.gravityzilla.app

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import io.github.segfawlt.gravityzilla.wire.AgyWireJson
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer

private val Context.agyDataStore: DataStore<Preferences> by preferencesDataStore(
    name = "gravityzilla_prefs",
)

data class SavedClientPrefs(
    val serverUrl: String = "",
    val viewedSessionId: String? = null,
    val preferDarkTheme: Boolean = true,
    val promptDrafts: Map<String, String> = emptyMap(),
    val btwDrafts: Map<String, String> = emptyMap(),
)

interface ClientPrefsRepository {
    val prefsFlow: Flow<SavedClientPrefs>
    suspend fun loadOnce(): SavedClientPrefs
    suspend fun saveServerUrl(url: String)
    suspend fun saveViewedSessionId(sessionId: String?)
    suspend fun savePreferDarkTheme(preferDark: Boolean)
    suspend fun saveDrafts(promptDrafts: Map<String, String>, btwDrafts: Map<String, String>)
}

class DataStorePrefsRepository(context: Context) : ClientPrefsRepository {
    private val store = context.applicationContext.agyDataStore

    private object Keys {
        val SERVER_URL = stringPreferencesKey("server_url")
        val VIEWED_SESSION_ID = stringPreferencesKey("viewed_session_id")
        val PREFER_DARK = booleanPreferencesKey("prefer_dark_theme")
        val PROMPT_DRAFTS_JSON = stringPreferencesKey("prompt_drafts_json")
        val BTW_DRAFTS_JSON = stringPreferencesKey("btw_drafts_json")
    }

    private val mapSer = MapSerializer(String.serializer(), String.serializer())

    override val prefsFlow: Flow<SavedClientPrefs> = store.data.map { prefs ->
        SavedClientPrefs(
            serverUrl = prefs[Keys.SERVER_URL].orEmpty(),
            viewedSessionId = prefs[Keys.VIEWED_SESSION_ID]?.takeIf { it.isNotBlank() },
            preferDarkTheme = prefs[Keys.PREFER_DARK] ?: true,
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
        store.edit { it[Keys.PREFER_DARK] = preferDark }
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
        return runCatching { AgyWireJson.decodeFromString(mapSer, raw) }.getOrDefault(emptyMap())
    }
}

class InMemoryPrefsRepository(
    initial: SavedClientPrefs = SavedClientPrefs(),
) : ClientPrefsRepository {
    private val state = kotlinx.coroutines.flow.MutableStateFlow(initial)
    override val prefsFlow: Flow<SavedClientPrefs> = state

    override suspend fun loadOnce(): SavedClientPrefs = state.value

    override suspend fun saveServerUrl(url: String) {
        state.value = state.value.copy(serverUrl = url)
    }

    override suspend fun saveViewedSessionId(sessionId: String?) {
        state.value = state.value.copy(viewedSessionId = sessionId)
    }

    override suspend fun savePreferDarkTheme(preferDark: Boolean) {
        state.value = state.value.copy(preferDarkTheme = preferDark)
    }

    override suspend fun saveDrafts(
        promptDrafts: Map<String, String>,
        btwDrafts: Map<String, String>,
    ) {
        state.value = state.value.copy(promptDrafts = promptDrafts, btwDrafts = btwDrafts)
    }
}
