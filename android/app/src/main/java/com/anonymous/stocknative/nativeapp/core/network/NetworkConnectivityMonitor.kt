package com.anonymous.stocknative.nativeapp.core.network

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow

/**
 * 监听系统默认网络切换（如 Wi-Fi ↔ 移动网络、断网、恢复联网），
 * 仅在网络句柄或传输介质发生变化时发出通知，供 Agent 在前台秒级感知节点失联与恢复。
 */
class NetworkConnectivityMonitor(context: Context) {
    private val _changes = MutableSharedFlow<Unit>(
        extraBufferCapacity = 1,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val changes: SharedFlow<Unit> = _changes.asSharedFlow()

    @Volatile
    private var lastNetworkKey: String? = null

    @Volatile
    private var initialized = false

    init {
        val manager = context.applicationContext
            .getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        if (manager != null) {
            runCatching {
                manager.registerDefaultNetworkCallback(
                    object : ConnectivityManager.NetworkCallback() {
                        override fun onAvailable(network: Network) {
                            val caps = runCatching { manager.getNetworkCapabilities(network) }.getOrNull()
                            val key = networkKey(network, caps)
                            if (!initialized) {
                                initialized = true
                                lastNetworkKey = key
                                return
                            }
                            if (key != lastNetworkKey) {
                                lastNetworkKey = key
                                _changes.tryEmit(Unit)
                            }
                        }

                        override fun onLost(network: Network) {
                            initialized = true
                            lastNetworkKey = null
                            _changes.tryEmit(Unit)
                        }

                        override fun onCapabilitiesChanged(
                            network: Network,
                            networkCapabilities: NetworkCapabilities,
                        ) {
                            val key = networkKey(network, networkCapabilities)
                            if (!initialized) {
                                initialized = true
                                lastNetworkKey = key
                                return
                            }
                            if (key != lastNetworkKey) {
                                lastNetworkKey = key
                                _changes.tryEmit(Unit)
                            }
                        }
                    },
                )
            }
        }
    }

    private fun networkKey(network: Network, caps: NetworkCapabilities?): String {
        val transport = when {
            caps == null -> "unknown"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
            else -> "other"
        }
        return "${network.networkHandle}:$transport"
    }
}
