package com.anonymous.stocknative.nativeapp.di

import android.content.Context
import com.anonymous.stocknative.nativeapp.BuildConfig
import com.anonymous.stocknative.nativeapp.core.agent.AgentAttachmentDownloader
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.AgentStreamKeepAlive
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.data.AppPreferences
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.MobileApiRepository
import com.anonymous.stocknative.nativeapp.core.data.SessionStore
import com.anonymous.stocknative.nativeapp.core.network.AuthInterceptor
import com.anonymous.stocknative.nativeapp.core.network.MobileApiService
import com.anonymous.stocknative.nativeapp.core.network.NetworkConnectivityMonitor
import com.anonymous.stocknative.nativeapp.core.realtime.RealtimeQuoteClient
import com.anonymous.stocknative.nativeapp.core.realtime.RealtimeRepository
import com.anonymous.stocknative.nativeapp.core.update.AppUpdateChecker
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
        defaultProxyBaseUrl = "${BuildConfig.API_BASE_URL}/api/agent/tuka",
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
     * Tuka 鉴权按当前选中的 TukaTarget 动态附带，不再复用 stock-mobile-api 的登录 Token。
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
        sessionStore = sessionStore,
    )

    val agentAttachmentDownloader = AgentAttachmentDownloader(
        context = appContext,
        baseHttpClient = agentHttpClient,
        targetStore = tukaTargetStore,
        sessionStore = sessionStore,
    )

    /** AI 助手流式生成保活:前台服务 + wake lock。 */
    val agentStreamKeepAlive = AgentStreamKeepAlive(appContext)

    val authManager = AuthManager(
        context = appContext,
        sessionStore = sessionStore,
        repository = mobileApiRepository,
    )
}
