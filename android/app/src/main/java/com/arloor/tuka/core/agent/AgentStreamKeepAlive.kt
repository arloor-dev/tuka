package com.arloor.tuka.core.agent

import android.content.Context
import androidx.annotation.MainThread

/**
 * ViewModel 侧的流式保活句柄:流式生成期间启动前台服务 + wake lock,
 * 结束后停止。薄封装一层,避免 ViewModel 直接碰 Context 之外的 API。
 */
class AgentStreamKeepAlive(private val context: Context) {
    @MainThread
    fun acquire() = AgentStreamService.start(context)

    @MainThread
    fun release() = AgentStreamService.stop(context)
}
