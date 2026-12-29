package com.arloor.tuka.feature

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

internal enum class ReadIntent { READ, CHANGED, RELOAD }

/** Main-thread only. One instance per replaceable result in a ViewModel, never per URL.
 * READ reuses the running read, CHANGED requests a fresh snapshot after it, and
 * RELOAD (e.g. after a write) supersedes it even when the arguments match. */
internal class PageRead<K : Any> {
    private var key: K? = null
    private var job: Job? = null
    private var pending: (suspend CoroutineScope.() -> Unit)? = null
    val isActive: Boolean get() = job?.isActive == true

    fun cancel() {
        key = null
        pending = null
        val previous = job
        job = null
        previous?.cancel()
    }

    fun launch(
        scope: CoroutineScope,
        request: K,
        intent: ReadIntent = ReadIntent.READ,
        read: suspend CoroutineScope.() -> Unit,
    ) {
        if (intent != ReadIntent.RELOAD && key == request && isActive) {
            if (intent == ReadIntent.CHANGED) pending = read
            return
        }
        cancel()
        key = request
        // Main.immediate may enter read synchronously; publish ownership first.
        val next = scope.launch(start = CoroutineStart.LAZY) {
            try {
                var action = read
                while (this.isActive) {
                    action()
                    if (!this.isActive) break
                    action = pending ?: break
                    pending = null
                }
            } finally {
                if (job === coroutineContext[Job]) {
                    job = null
                    key = null
                    pending = null
                }
            }
        }
        job = next
        next.start()
    }
}
