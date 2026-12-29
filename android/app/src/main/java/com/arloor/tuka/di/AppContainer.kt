package com.arloor.tuka.di

import android.content.Context
import com.arloor.tuka.BuildConfig
import com.arloor.tuka.core.agent.AgentAttachmentDownloader
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.AgentStreamKeepAlive
import com.arloor.tuka.core.agent.TukaTargetStore
import com.arloor.tuka.core.data.AppPreferences
import com.arloor.tuka.core.data.AuthManager
import com.arloor.tuka.core.data.MobileApiRepository
import com.arloor.tuka.core.data.SessionStore
import com.arloor.tuka.core.network.AuthInterceptor
import com.arloor.tuka.core.network.MobileApiService
import com.arloor.tuka.core.network.NetworkConnectivityMonitor
import com.arloor.tuka.core.realtime.RealtimeQuoteClient
import com.arloor.tuka.core.realtime.RealtimeRepository
import com.arloor.tuka.core.update.AppUpdateChecker
import com.jakewharton.retrofit2.converter.kotlinx.serialization.asConverterFactory
import kotlinx.serialization.json.Json
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.logging.HttpLoggingInterceptor
import retrofit2.Retrofit

internal fun createAppJson(): Json = Json {
    ignoreUnknownKeys = true
    isLenient = true
    explicitNulls = false
    coerceInputValues = true
}

class AppContainer(context: Context) {
    private val appContext = context.applicationContext

    val json: Json = createAppJson()

    val sessionStore = SessionStore()
    val appPreferences = AppPreferences(appContext)
    val networkMonitor = NetworkConnectivityMonitor(appContext)
    val tukaTargetStore = TukaTargetStore(
        context = appContext,
        json = json,
    )

    private val apiHttpClient: OkHttpClient = OkHttpClient.Builder()
        .addInterceptor(AuthInterceptor(sessionStore))
        .apply {
            if (BuildConfig.LOG_HTTP) {
                addInterceptor(HttpLoggingInterceptor().apply {
                    level = HttpLoggingInterceptor.Level.BODY
                })
            }
        }
        .build()

    private val quoteHttpClient: OkHttpClient = OkHttpClient.Builder()
        .apply {
            if (BuildConfig.LOG_HTTP) {
                addInterceptor(HttpLoggingInterceptor().apply {
                    level = HttpLoggingInterceptor.Level.BASIC
                })
            }
        }
        .build()

    /**
     * Agent 的 SSE 响应不能经过 BODY 日志拦截器。BODY 级别会先完整读取响应体，
     * 导致调试包直到 run 结束后才收到事件，看起来像是没有流式传输。
     * Tuka 鉴权按当前选中的 TukaTarget 动态附带，不再复用 android-bff 的登录 Token。
     */
    private val agentHttpClient: OkHttpClient = OkHttpClient.Builder()
        .apply {
            if (BuildConfig.LOG_HTTP) {
                addInterceptor(HttpLoggingInterceptor().apply {
                    level = HttpLoggingInterceptor.Level.BASIC
                })
            }
        }
        .build()

    private val retrofit: Retrofit = Retrofit.Builder()
        .baseUrl("${BuildConfig.API_BASE_URL}/")
        .client(apiHttpClient)
        .addConverterFactory(json.asConverterFactory("application/json".toMediaType()))
        .build()

    val mobileApiService: MobileApiService = retrofit.create(MobileApiService::class.java)

    val mobileApiRepository = MobileApiRepository(
        apiService = mobileApiService,
        json = json,
    )

    val appUpdateChecker = AppUpdateChecker(
        context = appContext,
        mobileApiRepository = mobileApiRepository,
    )

    val realtimeRepository = RealtimeRepository(
        quoteClient = RealtimeQuoteClient(
            httpClient = quoteHttpClient,
            json = json,
        ),
    )

    val agentRepository = AgentRepository(
        httpClient = agentHttpClient,
        json = json,
        targetStore = tukaTargetStore,
    )

    val agentAttachmentDownloader = AgentAttachmentDownloader(
        context = appContext,
        baseHttpClient = agentHttpClient,
        repository = agentRepository,
        targetStore = tukaTargetStore,
    )

    /** AI 助手流式生成保活:前台服务 + wake lock。 */
    val agentStreamKeepAlive = AgentStreamKeepAlive(appContext)

    val authManager = AuthManager(
        context = appContext,
        sessionStore = sessionStore,
        repository = mobileApiRepository,
    )
}
