package com.arloor.tuka.core.agent

import android.app.ActivityManager
import android.content.ComponentName
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Rule
import org.junit.Test

class AgentStreamServiceTest {
    @get:Rule val rule = createComposeRule()

    @Test
    fun releaseBeforePromotionAndReacquire() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val context = instrumentation.targetContext
        val manager = context.getSystemService(ActivityManager::class.java)
        val component = ComponentName(context, AgentStreamService::class.java)
        val keepAlive = AgentStreamKeepAlive(context)

        @Suppress("DEPRECATION")
        fun running() = manager.getRunningServices(Int.MAX_VALUE).firstOrNull { it.service == component }

        try {
            repeat(5) {
                // No main-loop turn for the service to promote itself between these calls.
                instrumentation.runOnMainSync {
                    keepAlive.acquire()
                    keepAlive.release()
                }
                rule.waitUntil(10_000) { running() == null }

                // A new stream can arrive before the deferred stop has been handled.
                instrumentation.runOnMainSync {
                    keepAlive.acquire()
                    keepAlive.release()
                    keepAlive.acquire()
                }
                rule.waitUntil(10_000) { running()?.foreground == true }

                // Restart while the old service's onDestroy is still queued.
                instrumentation.runOnMainSync {
                    keepAlive.release()
                    keepAlive.acquire()
                }
                rule.waitUntil(10_000) { running()?.foreground == true }
                instrumentation.runOnMainSync { keepAlive.release() }
                rule.waitUntil(10_000) { running() == null }
            }
        } finally {
            instrumentation.runOnMainSync { keepAlive.release() }
        }
    }
}
