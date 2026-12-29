package com.arloor.tuka.core.update

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import com.arloor.tuka.BuildConfig
import com.arloor.tuka.core.model.AppReleaseCheckResult
import com.arloor.tuka.feature.settings.UpdateApkCleaner
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request

/**
 * 负责下载新版本 APK 并拉起系统安装流程。
 */
class ApkUpdater(context: Context) {

    private val appContext = context.applicationContext
    private val httpClient = OkHttpClient.Builder().build()

    private val activeCall = AtomicReference<okhttp3.Call?>()

    fun cancelUpdate() {
        activeCall.getAndSet(null)?.cancel()
        clearPendingInstall()
    }

    private fun pendingPrefs() =
        appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    fun pendingInstallApk(): File? {
        val path = pendingPrefs().getString(KEY_PENDING_APK, null) ?: return null
        val file = File(path)
        if (!file.isFile || file.length() <= 0L) {
            clearPendingInstall()
            return null
        }
        return file
    }

    suspend fun downloadApk(
        info: AppReleaseCheckResult,
        onProgress: suspend (downloadedBytes: Long, totalBytes: Long) -> Unit,
    ): File = withContext(Dispatchers.IO) {
        val asset = info.apkAsset ?: throw IllegalStateException("未找到 APK 附件")
        val request = Request.Builder()
            .url(asset.browserDownloadUrl)
            .get()
            .build()

        val updateDir = UpdateApkCleaner.ensureUpdateDir(appContext)
        val outputFile = File.createTempFile("release-", ".apk", updateDir)
        val call = httpClient.newCall(request)
        activeCall.set(call)

        try {
            ensureActive()
            call.execute().use { response ->
                if (!response.isSuccessful) {
                    throw IllegalStateException("下载失败：HTTP ${response.code}")
                }
                val body = response.body ?: throw IllegalStateException("下载失败：响应为空")
                val totalBytes = body.contentLength().takeIf { it > 0 } ?: asset.size
                body.byteStream().use { input ->
                    outputFile.outputStream().use { output ->
                        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
                        var downloadedBytes = 0L
                        var bytes = input.read(buffer)
                        var lastProgressTs = 0L

                        while (bytes >= 0) {
                            ensureActive()
                            output.write(buffer, 0, bytes)
                            downloadedBytes += bytes

                            val now = System.currentTimeMillis()
                            if (now - lastProgressTs >= 200L || downloadedBytes == totalBytes) {
                                withContext(Dispatchers.Main.immediate) {
                                    onProgress(downloadedBytes, totalBytes)
                                }
                                lastProgressTs = now
                            }

                            bytes = input.read(buffer)
                        }
                    }
                }
            }

            if (outputFile.length() <= 0L) {
                throw IllegalStateException("下载失败：文件为空")
            }
        } catch (error: Throwable) {
            outputFile.delete()
            throw error
        } finally {
            activeCall.compareAndSet(call, null)
        }
        outputFile
    }

    fun launchInstall(apkFile: File): ApkInstallLaunchResult {
        return try {
            if (needsUnknownSourcePermission()) {
                val settingsIntent = unknownSourceSettingsIntent()
                    ?: return ApkInstallLaunchResult.Failed("未找到“安装未知应用”设置页")
                savePendingInstall(apkFile)
                ApkInstallLaunchResult.NeedUnknownSourcePermission(settingsIntent)
            } else {
                clearPendingInstall()
                startInstaller(apkFile)
            }
        } catch (_: ActivityNotFoundException) {
            ApkInstallLaunchResult.Failed("系统未找到安装器")
        } catch (error: IllegalArgumentException) {
            ApkInstallLaunchResult.Failed(error.message ?: "FileProvider 配置异常")
        } catch (error: SecurityException) {
            ApkInstallLaunchResult.Failed(error.message ?: "缺少安装权限")
        } catch (error: Throwable) {
            ApkInstallLaunchResult.Failed(error.message ?: "未知错误")
        }
    }

    fun resumePendingInstallIfPossible(): ApkInstallLaunchResult? {
        val apkFile = pendingInstallApk() ?: return null
        if (needsUnknownSourcePermission()) {
            return null
        }
        clearPendingInstall()
        return startInstaller(apkFile)
    }

    private fun startInstaller(apkFile: File): ApkInstallLaunchResult {
        return try {
            val authority = "${BuildConfig.APPLICATION_ID}.fileprovider"
            val uri = FileProvider.getUriForFile(appContext, authority, apkFile)

            // Retain the installer intent for older devices alongside ACTION_VIEW.
            @Suppress("DEPRECATION")
            val installIntent = Intent(Intent.ACTION_INSTALL_PACKAGE).apply {
                data = uri
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }

            val viewIntent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }

            when {
                canResolveActivity(installIntent) -> {
                    appContext.startActivity(installIntent)
                    ApkInstallLaunchResult.InstallerOpened
                }

                canResolveActivity(viewIntent) -> {
                    appContext.startActivity(viewIntent)
                    ApkInstallLaunchResult.InstallerOpened
                }

                else -> ApkInstallLaunchResult.Failed("系统未找到可处理 APK 安装的应用")
            }
        } catch (_: ActivityNotFoundException) {
            ApkInstallLaunchResult.Failed("系统未找到安装器")
        } catch (error: IllegalArgumentException) {
            ApkInstallLaunchResult.Failed(error.message ?: "FileProvider 配置异常")
        } catch (error: SecurityException) {
            ApkInstallLaunchResult.Failed(error.message ?: "缺少安装权限")
        } catch (error: Throwable) {
            ApkInstallLaunchResult.Failed(error.message ?: "未知错误")
        }
    }

    private fun needsUnknownSourcePermission(): Boolean {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !appContext.packageManager.canRequestPackageInstalls()
    }

    private fun unknownSourceSettingsIntent(): Intent? {
        val directIntent = Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            Uri.parse("package:${appContext.packageName}"),
        )

        if (canResolveActivity(directIntent)) {
            return directIntent
        }

        val fallbackIntent = Intent(Settings.ACTION_SECURITY_SETTINGS)
        if (canResolveActivity(fallbackIntent)) {
            return fallbackIntent
        }

        return null
    }

    private fun canResolveActivity(intent: Intent): Boolean {
        return intent.resolveActivity(appContext.packageManager) != null
    }

    private fun savePendingInstall(apkFile: File) {
        pendingPrefs().edit().putString(KEY_PENDING_APK, apkFile.absolutePath).apply()
    }

    private fun clearPendingInstall() {
        pendingPrefs().edit().remove(KEY_PENDING_APK).apply()
    }

    private companion object {
        const val PREFS_NAME = "apk_updater"
        const val KEY_PENDING_APK = "pending_install_apk"
    }
}

sealed class ApkInstallLaunchResult {
    data object InstallerOpened : ApkInstallLaunchResult()

    data class NeedUnknownSourcePermission(val settingsIntent: Intent) : ApkInstallLaunchResult()

    data class Failed(val reason: String) : ApkInstallLaunchResult()
}
