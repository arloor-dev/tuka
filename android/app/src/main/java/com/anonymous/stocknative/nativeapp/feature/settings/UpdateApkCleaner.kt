package com.anonymous.stocknative.nativeapp.feature.settings

import android.content.Context
import java.io.File

object UpdateApkCleaner {
    fun ensureUpdateDir(context: Context): File {
        return File(context.cacheDir, "updates").apply { mkdirs() }
    }

    fun cleanupDownloadedApks(context: Context, keepFile: File? = null) {
        val updateDir = File(context.cacheDir, "updates")
        if (!updateDir.exists() || !updateDir.isDirectory) {
            return
        }

        val keepPath = keepFile?.absoluteFile?.normalize()?.absolutePath
        updateDir.listFiles()?.forEach { file ->
            runCatching {
                if (file.isFile && file.extension.equals("apk", ignoreCase = true)) {
                    val shouldKeep = keepPath != null &&
                        file.absoluteFile.normalize().absolutePath == keepPath
                    if (!shouldKeep) {
                        file.delete()
                    }
                }
            }
        }

        runCatching {
            if (updateDir.listFiles().isNullOrEmpty()) {
                updateDir.delete()
            }
        }
    }
}
