package com.anonymous.stocknative.nativeapp.core.data

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.preferencesOf
import androidx.datastore.preferences.core.stringPreferencesKey
import com.anonymous.stocknative.nativeapp.core.model.*
import com.anonymous.stocknative.nativeapp.core.network.MobileApiService
import java.io.IOException
import java.util.Base64
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Assert.*
import org.junit.Test
import retrofit2.HttpException
import retrofit2.Response

@OptIn(ExperimentalCoroutinesApi::class)
class AuthManagerTest {
    private val user = MobileUser("1", "demo@example.com", "demo", "demo@example.com")
    private val tokenKey = stringPreferencesKey("token")
    private val userKey = stringPreferencesKey("user")
    private val day = 24 * 60 * 60 * 1000L

    @Test
    fun offlineRestartKeepsCredentialsAndCachedUser() = runTest {
        val store = savedStore()
        val session = SessionStore()
        val manager = manager(store, FakeApi { throw IOException("offline") }, session)
        runCurrent()
        assertEquals("old-token", manager.state.value.token)
        assertEquals(user, manager.state.value.user)
        assertFalse(manager.state.value.loading)
        assertEquals("old-token", session.getToken())
        assertEquals("old-token", store.data.value[tokenKey])
    }

    @Test
    fun serverErrorsAndMalformedResponsesDoNotLogOut() = runTest {
        for (error in listOf(httpError(503), httpError(403), IllegalArgumentException("bad JSON"))) {
            val store = savedStore()
            val manager = manager(store, FakeApi { throw error })
            runCurrent()
            assertEquals(user, manager.state.value.user)
            assertEquals("old-token", store.data.value[tokenKey])
        }
    }

    @Test
    fun onlyUnauthorizedClearsPersistedSession() = runTest {
        val store = savedStore()
        val session = SessionStore()
        val manager = manager(store, FakeApi { throw httpError(401) }, session)
        runCurrent()
        assertNull(manager.state.value.token)
        assertNull(manager.state.value.user)
        assertNull(session.getToken())
        assertNull(store.data.value[tokenKey])
        assertNull(store.data.value[userKey])
    }

    @Test
    fun cancellationDoesNotDeleteCredentials() = runTest {
        val store = savedStore()
        manager(store, FakeApi { throw CancellationException("cancelled") })
        runCurrent()
        assertEquals("old-token", store.data.value[tokenKey])
    }

    @Test
    fun renewalSurvivesAnOfflineProcessRestart() = runTest {
        val store = savedStore()
        val session = SessionStore()
        manager(store, FakeApi { MeResponse(true, user, "renewed-token") }, session)
        runCurrent()
        assertEquals("renewed-token", store.data.value[tokenKey])
        assertEquals("renewed-token", session.getToken())

        val restarted = manager(store, FakeApi { throw IOException("offline") })
        runCurrent()
        assertEquals("renewed-token", restarted.state.value.token)
        assertEquals(user, restarted.state.value.user)
    }

    @Test
    fun olderServerCanOmitRenewedToken() = runTest {
        val store = savedStore()
        val manager = manager(store, FakeApi { MeResponse(true, user) })
        runCurrent()
        assertEquals("old-token", manager.state.value.token)
        assertEquals("old-token", store.data.value[tokenKey])
    }

    @Test
    fun legacyTokenOnlyInstallRestoresDisplayIdentityOffline() = runTest {
        val payload = Json.encodeToString(user).dropLast(1) + ",\"exp\":9999999999}"
        val token = "v1." + Base64.getUrlEncoder().withoutPadding()
            .encodeToString(payload.toByteArray()) + ".signature"
        val store = MemoryStore(preferencesOf(tokenKey to token))
        val manager = manager(store, FakeApi { throw IOException("offline") })
        runCurrent()
        assertEquals(user, manager.state.value.user)
        assertEquals(token, manager.state.value.token)
    }

    @Test
    fun foregroundRetriesFailuresAndThrottlesSuccessfulRenewal() = runTest {
        var online = false
        var calls = 0
        val api = FakeApi {
            calls++
            if (!online) throw IOException("offline")
            MeResponse(true, user, "renewed-$calls")
        }
        val manager = manager(savedStore(), api)
        manager.onAppForeground()
        runCurrent()
        assertEquals(1, calls)
        online = true
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(2, calls)
        manager.onAppBackground()
        advanceTimeBy(day - 1)
        manager.onAppForeground()
        runCurrent()
        assertEquals(2, calls)
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(3, calls)
        manager.onAppBackground()
        advanceTimeBy(day)
        runCurrent()
        assertEquals(3, calls)
    }

    @Test
    fun logoutDuringValidationCannotBeUndoneByItsResponse() = runTest {
        val response = CompletableDeferred<MeResponse>()
        val store = savedStore()
        val session = SessionStore()
        val manager = manager(store, FakeApi { response.await() }, session)
        runCurrent()
        val logout = launch { manager.logout() }
        runCurrent()
        response.complete(MeResponse(true, user, "renewed-token"))
        runCurrent()
        logout.join()
        assertNull(manager.state.value.token)
        assertNull(store.data.value[tokenKey])
        assertNull(session.getToken())
        manager.restoreSession()
        runCurrent()
        assertNull(manager.state.value.token)
    }

    @Test
    fun loginPersistsUserAndTokenTogether() = runTest {
        val store = MemoryStore(preferencesOf())
        val manager = manager(store, FakeApi { MeResponse(true, user) })
        runCurrent()
        manager.login("demo", "password")
        assertEquals("login-token", store.data.value[tokenKey])
        assertEquals(user, Json.decodeFromString<MobileUser>(store.data.value[userKey]!!))
        manager.logout()
        assertNull(store.data.value[tokenKey])
        assertNull(store.data.value[userKey])
    }

    private fun TestScope.manager(
        store: MemoryStore,
        api: MobileApiService,
        session: SessionStore = SessionStore(),
    ) = AuthManager(
        store, session, MobileApiRepository(api, Json), backgroundScope,
        nowMillis = { testScheduler.currentTime },
    )

    private fun savedStore() = MemoryStore(
        preferencesOf(tokenKey to "old-token", userKey to Json.encodeToString(user)),
    )

    private fun httpError(code: Int) = HttpException(
        Response.error<Any>(code, """{"ok":false,"message":"failed"}""".toResponseBody()),
    )

    private class MemoryStore(initial: Preferences) : DataStore<Preferences> {
        override val data = MutableStateFlow(initial)
        override suspend fun updateData(transform: suspend (Preferences) -> Preferences): Preferences {
            return transform(data.value).also { data.value = it }
        }
    }

    private inner class FakeApi(val me: suspend () -> MeResponse) : MobileApiService {
        override suspend fun getMe() = me()
        override suspend fun login(request: LoginRequest) = LoginResponse(true, "login-token", user)
        override suspend fun logout() = BasicResponse(true)
        override suspend fun getStocks(): ApiEnvelope<List<StockEntry>> = error("unused")
        override suspend fun saveStocks(stocks: SaveStocksRequest): ApiEnvelope<List<StockEntry>> = error("unused")
        override suspend fun getStockRank(date: String, distinctCode: Boolean, name: String): ApiEnvelope<List<StockRankItem>> = error("unused")
        override suspend fun checkAppRelease(currentVersion: String, currentVersionCode: Int): ApiEnvelope<AppReleaseCheckResult> = error("unused")
    }
}
