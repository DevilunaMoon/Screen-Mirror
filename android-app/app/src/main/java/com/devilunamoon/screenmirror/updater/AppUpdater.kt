package com.devilunamoon.screenmirror.updater

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import androidx.core.content.FileProvider
import com.devilunamoon.screenmirror.BuildConfig
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL

data class ReleaseUpdate(
    val versionTag: String,
    val downloadUrl: String
)

object AppUpdater {
    private const val TAG = "AppUpdater"
    private const val LATEST_RELEASE_API =
        "https://api.github.com/repos/DevilunaMoon/Screen-Mirror/releases/latest"
    private const val USER_AGENT = "ScreenMirror-Android-Updater"
    private const val APK_ASSET_NAME = "screen-mirror.apk"

    /**
     * Checks GitHub Releases for a newer version than BuildConfig.VERSION_NAME.
     */
    suspend fun checkForUpdate(): ReleaseUpdate? = withContext(Dispatchers.IO) {
        try {
            val conn = (URL(LATEST_RELEASE_API).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 6_000
                readTimeout = 10_000
                setRequestProperty("User-Agent", USER_AGENT)
                setRequestProperty("Accept", "application/vnd.github+json")
            }

            if (conn.responseCode != HttpURLConnection.HTTP_OK) {
                Log.i(TAG, "Update check returned HTTP ${conn.responseCode}")
                conn.disconnect()
                return@withContext null
            }

            val body = conn.inputStream.bufferedReader().use { it.readText() }
            conn.disconnect()

            val json = JSONObject(body)
            val tagName = json.optString("tag_name", "").trim()
            if (tagName.isEmpty() || !isNewerVersion(tagName, BuildConfig.VERSION_NAME)) {
                Log.i(TAG, "App v${BuildConfig.VERSION_NAME} is up to date (latest: $tagName)")
                return@withContext null
            }

            val assets = json.optJSONArray("assets") ?: return@withContext null
            var apkUrl: String? = null
            for (i in 0 until assets.length()) {
                val asset = assets.getJSONObject(i)
                val name = asset.optString("name", "")
                if (name.equals(APK_ASSET_NAME, ignoreCase = true) || name.endsWith(".apk", ignoreCase = true)) {
                    apkUrl = asset.optString("browser_download_url", "")
                    if (name.equals(APK_ASSET_NAME, ignoreCase = true)) break
                }
            }

            if (apkUrl.isNullOrBlank()) {
                Log.w(TAG, "Release $tagName has no APK asset")
                return@withContext null
            }

            val displayTag = if (tagName.startsWith("v", ignoreCase = true)) tagName else "v$tagName"
            ReleaseUpdate(versionTag = displayTag, downloadUrl = apkUrl)
        } catch (e: Exception) {
            Log.i(TAG, "Update check skipped: ${e.message}")
            null
        }
    }

    /**
     * Downloads the release APK into `cacheDir/updates/screen-mirror.apk` with progress callbacks.
     */
    suspend fun downloadApk(
        context: Context,
        downloadUrl: String,
        onProgress: (percent: Int) -> Unit
    ): File = withContext(Dispatchers.IO) {
        val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
        val apkFile = File(updatesDir, APK_ASSET_NAME)
        val tempFile = File(updatesDir, "$APK_ASSET_NAME.tmp")
        if (tempFile.exists()) tempFile.delete()

        val conn = (URL(downloadUrl).openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            instanceFollowRedirects = true
            connectTimeout = 10_000
            readTimeout = 60_000
            setRequestProperty("User-Agent", USER_AGENT)
        }

        if (conn.responseCode !in 200..299) {
            val code = conn.responseCode
            conn.disconnect()
            throw IllegalStateException("Download failed with HTTP $code")
        }

        val totalBytes = conn.contentLengthLong
        var downloaded = 0L
        var lastPct = -1

        BufferedInputStream(conn.inputStream).use { input ->
            FileOutputStream(tempFile).use { output ->
                val buf = ByteArray(16_384)
                while (true) {
                    val n = input.read(buf)
                    if (n <= 0) break
                    output.write(buf, 0, n)
                    downloaded += n
                    if (totalBytes > 0) {
                        val pct = ((downloaded * 100L) / totalBytes).toInt().coerceIn(0, 100)
                        if (pct != lastPct) {
                            lastPct = pct
                            withContext(Dispatchers.Main) { onProgress(pct) }
                        }
                    }
                }
                output.flush()
            }
        }
        conn.disconnect()

        if (apkFile.exists()) apkFile.delete()
        if (!tempFile.renameTo(apkFile)) {
            tempFile.copyTo(apkFile, overwrite = true)
            tempFile.delete()
        }
        apkFile
    }

    /**
     * Launches the Android system package installer via FileProvider.
     * Returns false if the user needs to grant "Install unknown apps" permission first.
     */
    fun launchApkInstaller(context: Context, apkFile: File): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !context.packageManager.canRequestPackageInstalls()
        ) {
            val settingsIntent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}")
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(settingsIntent)
            return false
        }

        val apkUri = FileProvider.getUriForFile(
            context,
            "${context.packageName}.fileprovider",
            apkFile
        )
        val installIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(apkUri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        context.startActivity(installIntent)
        return true
    }

    fun isNewerVersion(remoteTag: String, localVersion: String): Boolean {
        fun parse(s: String): List<Int> =
            s.trim().removePrefix("v").removePrefix("V")
                .split(".")
                .map { it.toIntOrNull() ?: 0 }

        val r = parse(remoteTag)
        val l = parse(localVersion)
        val maxLen = maxOf(r.size, l.size)
        for (i in 0 until maxLen) {
            val rv = r.getOrElse(i) { 0 }
            val lv = l.getOrElse(i) { 0 }
            if (rv != lv) return rv > lv
        }
        return false
    }
}

