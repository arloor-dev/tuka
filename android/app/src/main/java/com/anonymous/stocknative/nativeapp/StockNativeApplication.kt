package com.anonymous.stocknative.nativeapp

import android.app.Application
import coil.ImageLoader
import coil.ImageLoaderFactory
import com.anonymous.stocknative.nativeapp.core.agent.AgentImageAuthInterceptor
import com.anonymous.stocknative.nativeapp.di.AppContainer
import okhttp3.OkHttpClient

class StockNativeApplication : Application(), ImageLoaderFactory {
    lateinit var appContainer: AppContainer
        private set

    override fun onCreate() {
        super.onCreate()
        appContainer = AppContainer(this)
    }

    override fun newImageLoader(): ImageLoader =
        ImageLoader.Builder(this)
            .okHttpClient {
                OkHttpClient.Builder()
                    .addInterceptor(
                        AgentImageAuthInterceptor(
                            appContainer.tukaTargetStore,
                            appContainer.sessionStore,
                        ),
                    )
                    .build()
            }
            .build()
}
