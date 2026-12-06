package com.anonymous.stocknative.nativeapp.core.data

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import com.anonymous.stocknative.nativeapp.core.model.MobileUser
import com.anonymous.stocknative.nativeapp.core.network.ApiException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import okio.ByteString.Companion.decodeBase64

private val Context.authDataStore: DataStore<Preferences> by preferencesDataStore(name = "stock_native_auth")

private val TOKEN_KEY = stringPreferencesKey("token")
private val USER_KEY = stringPreferencesKey("user")
private const val REFRESH_INTERVAL_MS = 24 * 60 * 60 * 1000L
private const val RETRY_INTERVAL_MS = 60 * 1000L

data class AuthState(
    val token: String? = null,
    val user: MobileUser? = null,
    val loading: Boolean = true,
    val authenticating: Boolean = false,
)

class AuthManager internal constructor(
    private val dataStore: DataStore<Preferences>,
    private val sessionStore: SessionStore,
    private val repository: MobileApiRepository,
    private val scope: CoroutineScope,
    private val nowMillis: () -> Long = System::currentTimeMillis,
) {
    constructor(
        context: Context,
        sessionStore: SessionStore,
        repository: MobileApiRepository,
    ) : this(
        context.authDataStore,
        sessionStore,
        repository,
        CoroutineScope(SupervisorJob() + Dispatchers.IO),
    )

    private val json = Json { ignoreUnknownKeys = true }
    // Serialize restore/login/logout so a late validation cannot resurrect a logged-out account.
    private val sessionMutex = Mutex()
    private var lastValidatedAt: Long? = null
    private var lastAttemptAt: Long? = null
    private var foregroundJob: Job? = null

    private val _state = MutableStateFlow(AuthState())
    val state: StateFlow<AuthState> = _state.asStateFlow()

    init {
        restoreSession()
    }

    fun restoreSession() {
        scope.launch {
            sessionMutex.withLock {
                val now = nowMillis()
                if (lastValidatedAt?.let { now - it in 0 until REFRESH_INTERVAL_MS } == true ||
                    lastAttemptAt?.let { now - it in 0 until RETRY_INTERVAL_MS } == true
                ) return@withLock
                lastAttemptAt = now

                try {
                    val saved = dataStore.data.first()
                    val savedToken = saved[TOKEN_KEY]
                    if (savedToken.isNullOrBlank()) {
                        sessionStore.clear()
                        _state.value = AuthState(loading = false)
                        return@withLock
                    }

                    // The v1 payload is only an offline display cache; the server still verifies
                    // every protected request. This also migrates installs that only saved a token.
                    val cachedUser = decodeUser(saved[USER_KEY]) ?: decodeLegacyUser(savedToken)
                    sessionStore.setToken(savedToken)
                    _state.value = AuthState(token = savedToken, user = cachedUser, loading = false)

                    val response = repository.getMe()
                    val token = response.token?.takeIf { it.isNotBlank() } ?: savedToken
                    saveSession(token, response.user)
                    sessionStore.setToken(token)
                    _state.value = AuthState(token = token, user = response.user, loading = false)
                    lastValidatedAt = nowMillis()
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Exception) {
                    // Connectivity, timeouts, 5xx and malformed responses do not revoke a session.
                    if (error is ApiException && error.statusCode == 401) {
                        clearSession()
                        _state.value = AuthState(loading = false)
                    } else {
                        _state.value = _state.value.copy(loading = false)
                    }
                }
            }
        }
    }

    fun onAppForeground() {
        if (foregroundJob?.isActive == true) return
        foregroundJob = scope.launch {
            while (isActive) {
                restoreSession()
                delay(RETRY_INTERVAL_MS)
            }
        }
    }

    fun onAppBackground() {
        foregroundJob?.cancel()
        foregroundJob = null
    }

    suspend fun login(username: String, password: String) = sessionMutex.withLock {
        _state.value = _state.value.copy(authenticating = true)
        try {
            val (token, user) = repository.login(username, password)
            saveSession(token, user)
            sessionStore.setToken(token)
            lastValidatedAt = nowMillis()
            _state.value = AuthState(
                token = token,
                user = user,
                loading = false,
                authenticating = false,
            )
        } catch (error: Exception) {
            _state.value = _state.value.copy(authenticating = false)
            throw error
        }
    }

    suspend fun logout() = sessionMutex.withLock {
        // The current server logout endpoint does not revoke tokens; local deletion is sufficient.
        clearSession()
        _state.value = AuthState(loading = false)
        lastValidatedAt = null
        lastAttemptAt = null
    }

    private fun decodeUser(value: String?): MobileUser? =
        value?.let { runCatching { json.decodeFromString<MobileUser>(it) }.getOrNull() }

    private fun decodeLegacyUser(token: String): MobileUser? {
        val parts = token.split('.')
        if (parts.size != 3 || parts[0] != "v1") return null
        return decodeUser(parts[1].decodeBase64()?.utf8())
    }

    private suspend fun saveSession(token: String, user: MobileUser) {
        dataStore.edit { prefs ->
            prefs[TOKEN_KEY] = token
            prefs[USER_KEY] = json.encodeToString(user)
        }
    }

    private suspend fun clearSession() {
        dataStore.edit { prefs ->
            prefs.remove(TOKEN_KEY)
            prefs.remove(USER_KEY)
        }
        sessionStore.clear()
    }
}
