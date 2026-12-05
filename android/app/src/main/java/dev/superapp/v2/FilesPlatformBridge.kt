/**
 * Android platform bridges for the Files browser & Universal File Viewer:
 * - `MANAGE_EXTERNAL_STORAGE` (All files access) status & settings launcher
 * - Safe `FileProvider` `ACTION_VIEW` opener (blocks active installers for Mail attachments)
 * - Binary JNI PDF page decoder (`[w:u32][h:u32][linksLen:u32][linksJson][rgba]`) -> `Bitmap`
 * - Multi-window Drag-and-Drop `ClipData` URI resolver -> local paths
 * - Strict one-at-a-time `AndroidMediaCoordinator` wrapping `MediaPlayer` + `Surface`
 */
package dev.superapp.v2

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.media.MediaPlayer
import android.net.Uri
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.provider.Settings
import android.system.Os
import android.system.OsConstants
import android.util.Log
import android.util.LruCache
import android.view.Surface
import androidx.core.content.FileProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.UUID

@Serializable
data class PdfLinkTargetWire(
    val Url: String? = null,
    val Page: Int? = null,
)

@Serializable
data class PdfLinkBoxWire(
    val left_bp: Int = 0,
    val top_bp: Int = 0,
    val right_bp: Int = 0,
    val bottom_bp: Int = 0,
    val target: PdfLinkTargetWire = PdfLinkTargetWire(),
)

data class DecodedPdfPage(
    val bitmap: Bitmap,
    val links: List<PdfLinkBoxWire>,
)

object FilesPlatformBridge {
    private const val TAG = "SuperappFilesBridge"
    private const val AUTHORITY = "dev.superapp.v2.fileprovider"
    private const val MAX_DROP_FILE_BYTES = 100L * 1024L * 1024L
    private const val MAX_DROP_ITEM_COUNT = 20
    private const val DROP_STALE_MS = 60L * 60L * 1000L
    private const val PDF_BITMAP_CACHE_MAX_KB = 24 * 1024 // 24 MiB bounded LRU

    private val linkJson = Json { ignoreUnknownKeys = true }

    /** Single-flight gate preventing concurrent JNI PDF raster fanout / Java heap OOM. */
    private val pdfRenderSemaphore = Semaphore(permits = 1)

    /** Byte-bounded LRU cache for rendered Android PDF page bitmaps (<= 24 MiB). */
    private val pdfBitmapCache = object : LruCache<String, DecodedPdfPage>(PDF_BITMAP_CACHE_MAX_KB) {
        override fun sizeOf(key: String, value: DecodedPdfPage): Int {
            return (value.bitmap.allocationByteCount / 1024).coerceAtLeast(1)
        }
    }

    fun getCachedPdfPage(docId: Long, pageIndex: Int, widthPx: Int): DecodedPdfPage? {
        return pdfBitmapCache.get("$docId:$pageIndex:$widthPx")
    }

    suspend fun renderPdfPageSingleFlight(
        docId: Long,
        pageIndex: Int,
        widthPx: Int,
    ): DecodedPdfPage? {
        val key = "$docId:$pageIndex:$widthPx"
        pdfBitmapCache.get(key)?.let { return it }
        return pdfRenderSemaphore.withPermit {
            pdfBitmapCache.get(key)?.let { return@withPermit it }
            val raw = runCatching {
                CoreBridge.nativeRenderPdfPage(docId, pageIndex, widthPx)
            }.getOrNull() ?: return@withPermit null
            val decoded = decodePdfPageBinary(raw) ?: return@withPermit null
            pdfBitmapCache.put(key, decoded)
            decoded
        }
    }

    fun evictPdfDoc(docId: Long) {
        val prefix = "$docId:"
        val snap = pdfBitmapCache.snapshot()
        for (k in snap.keys) {
            if (k.startsWith(prefix)) {
                pdfBitmapCache.remove(k)
            }
        }
    }

    fun hasAllFilesAccess(): Boolean = Environment.isExternalStorageManager()

    fun launchAllFilesAccessSettings(context: Context) {
        val pkgUri = Uri.parse("package:${context.packageName}")
        val specific = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, pkgUri).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        runCatching { context.startActivity(specific) }.onFailure {
            val general = Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            runCatching { context.startActivity(general) }.onFailure { err ->
                Log.e(TAG, "Failed to open All files access settings", err)
            }
        }
    }

    fun openLocalFile(
        context: Context,
        localPath: String,
        mimeType: String,
        isAttachment: Boolean,
    ) {
        val file = File(localPath)
        if (!file.exists()) {
            Log.w(TAG, "openLocalFile: missing path $localPath")
            return
        }
        val lowerName = file.name.lowercase()
        // Always neutralize Android installer packages by content/extension regardless of origin
        // (prevents bypassing the attachment guard by copying an APK into Files first).
        val isInstaller = lowerName.endsWith(".apk") ||
            lowerName.endsWith(".apks") ||
            lowerName.endsWith(".xapk") ||
            mimeType.equals("application/vnd.android.package-archive", ignoreCase = true)
        val effectiveMime = if (isInstaller) {
            "application/octet-stream"
        } else if (mimeType.isBlank()) {
            "*/*"
        } else {
            mimeType
        }
        val directUri = runCatching {
            FileProvider.getUriForFile(context, AUTHORITY, file)
        }.getOrNull()
        if (directUri != null) {
            launchViewIntent(context, directUri, effectiveMime, file.name, isAttachment)
            return
        }
        // External SD card / USB OTG paths outside FileProvider roots: stage a bounded
        // regular-file copy (<= 50 MiB, verified via Os.fstat S_ISREG) strictly OFF the main thread!
        val appCtx = context.applicationContext
        openStagingScope.launch {
            val stagedUri = runCatching {
                stageExternalRegularFileForOpen(appCtx, file)
            }.onFailure { err ->
                Log.e(TAG, "openLocalFile(attachment=$isAttachment) failed for $localPath", err)
            }.getOrNull() ?: return@launch
            withContext(Dispatchers.Main) {
                launchViewIntent(appCtx, stagedUri, effectiveMime, file.name, isAttachment)
            }
        }
    }

    private val openStagingScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private fun launchViewIntent(
        context: Context,
        uri: Uri,
        effectiveMime: String,
        title: String,
        isAttachment: Boolean,
    ) {
        runCatching {
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, effectiveMime)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(Intent.createChooser(intent, title).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            })
        }.onFailure { err ->
            Log.e(TAG, "launchViewIntent(attachment=$isAttachment) failed for $title", err)
        }
    }

    private fun stageExternalRegularFileForOpen(context: Context, file: File): Uri {
        val maxBytes = 50L * 1024L * 1024L
        val openDir = File(context.cacheDir, "files/dropped").apply { mkdirs() }
        pruneDropCache(openDir)
        val sub = File(openDir, "open-${UUID.randomUUID().toString().take(8)}").apply { mkdirs() }
        val safeName = file.name.replace('/', '_').replace('\\', '_').ifBlank { "file.bin" }
        val staged = File(sub, safeName)
        var ok = false
        try {
            ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY).use { pfd ->
                val st = Os.fstat(pfd.fileDescriptor)
                if (!OsConstants.S_ISREG(st.st_mode)) {
                    throw IllegalStateException("Only regular files can be opened from external volumes")
                }
                if (st.st_size > maxBytes) {
                    throw IllegalStateException("File exceeds 50 MB external-volume open limit")
                }
                var total = 0L
                val buf = ByteArray(64 * 1024)
                FileInputStream(pfd.fileDescriptor).use { input ->
                    FileOutputStream(staged).use { output ->
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            total += n.toLong()
                            if (total > maxBytes) {
                                throw IllegalStateException("File grew past 50 MB external-volume open limit")
                            }
                            output.write(buf, 0, n)
                        }
                    }
                }
            }
            val uri = FileProvider.getUriForFile(context, AUTHORITY, staged)
            ok = true
            return uri
        } finally {
            if (!ok) {
                staged.delete()
                sub.delete()
            }
        }
    }

    /**
     * Parses `[width: u32 BE][height: u32 BE][linksLen: u32 BE][linksJson][rgba]` returned by
     * `CoreBridge.nativeRenderPdfPage` into a hardware-uploadable `ARGB_8888` `Bitmap` + links.
     */
    fun decodePdfPageBinary(bytes: ByteArray): DecodedPdfPage? {
        if (bytes.size < 12) return null
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN)
        val width = buf.int
        val height = buf.int
        val linksLen = buf.int
        if (width <= 0 || height <= 0 || linksLen < 0) return null
        val rgbaOffset = 12 + linksLen
        val expectedRgba = width.toLong() * height.toLong() * 4L
        if (rgbaOffset < 12 || bytes.size.toLong() < rgbaOffset.toLong() + expectedRgba) {
            return null
        }
        val links = if (linksLen > 0) {
            val jsonStr = String(bytes, 12, linksLen, Charsets.UTF_8)
            runCatching { linkJson.decodeFromString<List<PdfLinkBoxWire>>(jsonStr) }
                .getOrDefault(emptyList())
        } else {
            emptyList()
        }
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(bytes, rgbaOffset, expectedRgba.toInt()))
        return DecodedPdfPage(bitmap = bitmap, links = links)
    }

    /**
     * Resolves dropped Android `ClipData` items (from multi-window Samsung My Files / Gallery)
     * into bounded local cache copies.
     *
     * Security: strictly rejects ALL `file://` URIs (defeating confused-deputy exfiltration of
     * Superapp's own `/data/user/0/dev.superapp.v2/...` private DB/tokens), accepts only
     * `content://` streams capped at 20 items × 100 MiB, and prunes stale drop cache entries.
     */
    /**
     * Pure JVM-testable security validator for dropped `ClipData` URIs.
     *
     * Rejects:
     * - any non-`content://` scheme (e.g. `file://` confused-deputy attacks),
     * - ANY user-info / `@` / `%40` in authority (defeating Android's `ContentProvider.getAuthorityWithoutUserId`
     *   normalization of `content://0@dev.superapp.v2.fileprovider/...`),
     * - our own `FileProvider` authority (both normalized authority and host, case-insensitive).
     */
    internal fun isBlockedDropUriParts(
        scheme: String?,
        userInfo: String?,
        authority: String?,
        encodedAuthority: String?,
        host: String?,
        ownAuthority: String = AUTHORITY,
    ): Boolean {
        if (!scheme.equals("content", ignoreCase = true)) return true
        if (!userInfo.isNullOrEmpty()) return true
        if (authority.isNullOrBlank() || encodedAuthority.isNullOrBlank()) return true
        if (authority.contains('@') ||
            encodedAuthority.contains('@') ||
            encodedAuthority.contains("%40", ignoreCase = true)
        ) {
            return true
        }
        val normalizedAuth = authority.substringAfterLast('@').substringBefore(':').trim()
        val normalizedHost = host?.trim().orEmpty()
        if (normalizedAuth.equals(ownAuthority, ignoreCase = true) ||
            normalizedHost.equals(ownAuthority, ignoreCase = true)
        ) {
            return true
        }
        return false
    }

    internal fun isBlockedDropUri(uri: Uri, ownAuthority: String = AUTHORITY): Boolean =
        isBlockedDropUriParts(
            scheme = uri.scheme,
            userInfo = uri.userInfo,
            authority = uri.authority,
            encodedAuthority = uri.encodedAuthority,
            host = uri.host,
            ownAuthority = ownAuthority,
        )

    fun resolveDroppedClipData(context: Context, clipData: ClipData?): List<String> {
        if (clipData == null || clipData.itemCount == 0) return emptyList()
        val out = mutableListOf<String>()
        val dropDir = File(context.cacheDir, "files/dropped").apply { mkdirs() }
        pruneDropCache(dropDir)
        val count = clipData.itemCount.coerceAtMost(MAX_DROP_ITEM_COUNT)
        for (i in 0 until count) {
            val uri = clipData.getItemAt(i)?.uri ?: continue
            if (isBlockedDropUri(uri)) {
                Log.w(TAG, "Rejecting blocked dropped URI: scheme=${uri.scheme} authority=${uri.encodedAuthority}")
                continue
            }
            val copied = copyContentUriToDropDir(context, uri, dropDir)
            if (copied != null) {
                out.add(copied)
            }
        }
        return out
    }

    private fun pruneDropCache(dropDir: File) {
        val cutoff = System.currentTimeMillis() - DROP_STALE_MS
        runCatching {
            dropDir.listFiles()?.forEach { child ->
                if (child.lastModified() < cutoff) {
                    child.deleteRecursively()
                }
            }
        }
    }

    private fun copyContentUriToDropDir(context: Context, uri: Uri, dropDir: File): String? {
        return runCatching {
            val cr = context.contentResolver
            var displayName = "dropped-${UUID.randomUUID().toString().take(8)}"
            cr.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val raw = c.getString(0)?.trim().orEmpty()
                    if (raw.isNotEmpty()) {
                        displayName = raw.replace('/', '_').replace('\\', '_')
                    }
                }
            }
            val subDir = File(dropDir, UUID.randomUUID().toString().take(12)).apply { mkdirs() }
            val dst = File(subDir, displayName)
            var total = 0L
            cr.openInputStream(uri)?.use { input ->
                FileOutputStream(dst).use { output ->
                    val buf = ByteArray(16 * 1024)
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        total += n
                        if (total > MAX_DROP_FILE_BYTES) {
                            dst.delete()
                            return null
                        }
                        output.write(buf, 0, n)
                    }
                }
            } ?: return null
            dst.absolutePath
        }.getOrNull()
    }
}

data class MediaProgressUpdate(
    val panelId: Long,
    val playing: Boolean,
    val positionMs: Long,
    val durationMs: Long?,
    val aspectW: Int?,
    val aspectH: Int?,
    val error: String?,
)

/**
 * Strict one-at-a-time native Android `MediaPlayer` coordinator.
 * Binds cleanly to Compose `AndroidEmbeddedExternalSurface` (`TextureView`-backed) so Video
 * clips clip to rounded panel cards and scale smoothly inside 120 FPS Overview zoom!
 */
class AndroidMediaCoordinator(
    private val onProgress: (MediaProgressUpdate) -> Unit,
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var player: MediaPlayer? = null
    private var activePanelId: Long? = null
    private var activeMediaId: Long = 0L
    private var activePath: String? = null
    private var prepared: Boolean = false
    private var wantPlaying: Boolean = false
    private var pendingSeekMs: Long? = null
    private var videoWidth: Int? = null
    private var videoHeight: Int? = null
    private val surfaces = mutableMapOf<Long, Surface>()

    private val ticker = object : Runnable {
        override fun run() {
            val mp = player ?: return
            val pid = activePanelId ?: return
            if (!prepared) return
            val playing = runCatching { mp.isPlaying }.getOrDefault(false)
            val pos = runCatching { mp.currentPosition.toLong().coerceAtLeast(0L) }.getOrDefault(0L)
            val dur = runCatching { mp.duration.toLong().takeIf { it > 0L } }.getOrNull()
            onProgress(
                MediaProgressUpdate(
                    panelId = pid,
                    playing = playing,
                    positionMs = pos,
                    durationMs = dur,
                    aspectW = videoWidth,
                    aspectH = videoHeight,
                    error = null,
                ),
            )
            if (playing) {
                mainHandler.postDelayed(this, 250L)
            }
        }
    }

    fun activePlayingPanelId(): Long? =
        if (wantPlaying && player != null) activePanelId else null

    fun attachSurface(panelId: Long, surface: Surface) {
        surfaces[panelId] = surface
        if (activePanelId == panelId) {
            runCatching { player?.setSurface(surface) }
        }
    }

    fun detachSurface(panelId: Long, surface: Surface) {
        if (surfaces[panelId] === surface) {
            surfaces.remove(panelId)
        }
        if (activePanelId == panelId) {
            runCatching { player?.setSurface(null) }
        }
    }

    fun applyControl(
        panelId: Long,
        mediaId: Long,
        localPath: String,
        playing: Boolean,
        seekMs: Long?,
        release: Boolean = false,
    ) {
        val ownsActive = activePanelId == panelId || (mediaId == 0L && localPath.isEmpty())
        if (release) {
            if (ownsActive) {
                releaseInternal()
            }
            return
        }
        if (!playing) {
            // Pause any active session on this panel even if `mediaId` changed during a reload!
            if (ownsActive && player != null) {
                wantPlaying = false
                val mp = player ?: return
                if (prepared) {
                    if (seekMs != null) {
                        runCatching { mp.seekTo(seekMs.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()) }
                    }
                    runCatching {
                        if (mp.isPlaying) mp.pause()
                    }
                    mainHandler.removeCallbacks(ticker)
                    emitImmediateSnapshot(activePanelId ?: panelId, false, null)
                } else {
                    if (seekMs != null) pendingSeekMs = seekMs
                    mainHandler.removeCallbacks(ticker)
                }
            }
            return
        }

        val same = activePanelId == panelId && activeMediaId == mediaId && activePath == localPath && player != null
        if (!same) {
            releaseInternal()
            openNew(panelId, mediaId, localPath, true, seekMs)
            return
        }
        wantPlaying = true
        val mp = player ?: return
        if (!prepared) {
            if (seekMs != null) pendingSeekMs = seekMs
            return
        }
        if (seekMs != null) {
            runCatching { mp.seekTo(seekMs.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()) }
        }
        runCatching {
            if (!mp.isPlaying) mp.start()
        }
        mainHandler.removeCallbacks(ticker)
        mainHandler.post(ticker)
    }

    fun pauseIfPlaying() {
        val pid = activePanelId ?: return
        val mp = player ?: return
        wantPlaying = false
        mainHandler.removeCallbacks(ticker)
        if (prepared) {
            runCatching { if (mp.isPlaying) mp.pause() }
            emitImmediateSnapshot(pid, false, null)
        }
    }

    fun releaseAll() {
        surfaces.clear()
        releaseInternal()
    }

    private fun openNew(
        panelId: Long,
        mediaId: Long,
        localPath: String,
        playing: Boolean,
        seekMs: Long?,
    ) {
        activePanelId = panelId
        activeMediaId = mediaId
        activePath = localPath
        wantPlaying = playing
        pendingSeekMs = seekMs
        prepared = false
        videoWidth = null
        videoHeight = null

        val mp = MediaPlayer()
        player = mp
        runCatching {
            mp.setDataSource(localPath)
            surfaces[panelId]?.let { mp.setSurface(it) }
            mp.setOnVideoSizeChangedListener { _, w, h ->
                if (w > 0 && h > 0) {
                    videoWidth = w
                    videoHeight = h
                }
            }
            mp.setOnPreparedListener { ready ->
                if (player !== ready) return@setOnPreparedListener
                prepared = true
                surfaces[panelId]?.let { runCatching { ready.setSurface(it) } }
                pendingSeekMs?.let { ms ->
                    pendingSeekMs = null
                    runCatching { ready.seekTo(ms.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()) }
                }
                if (wantPlaying) {
                    runCatching { ready.start() }
                    mainHandler.removeCallbacks(ticker)
                    mainHandler.post(ticker)
                } else {
                    emitImmediateSnapshot(panelId, false, null)
                }
            }
            mp.setOnCompletionListener { done ->
                if (player !== done) return@setOnCompletionListener
                wantPlaying = false
                mainHandler.removeCallbacks(ticker)
                emitImmediateSnapshot(panelId, false, null)
            }
            mp.setOnErrorListener { failed, what, extra ->
                if (player !== failed) return@setOnErrorListener true
                wantPlaying = false
                prepared = false
                mainHandler.removeCallbacks(ticker)
                onProgress(
                    MediaProgressUpdate(
                        panelId = panelId,
                        playing = false,
                        positionMs = 0L,
                        durationMs = null,
                        aspectW = null,
                        aspectH = null,
                        error = "Media playback failed (code $what/$extra)",
                    ),
                )
                releaseInternal()
                true
            }
            mp.prepareAsync()
        }.onFailure { err ->
            releaseInternal()
            onProgress(
                MediaProgressUpdate(
                    panelId = panelId,
                    playing = false,
                    positionMs = 0L,
                    durationMs = null,
                    aspectW = null,
                    aspectH = null,
                    error = err.message ?: "Unable to open media file",
                ),
            )
        }
    }

    private fun emitImmediateSnapshot(panelId: Long, playing: Boolean, error: String?) {
        val mp = player
        val pos = if (mp != null && prepared) {
            runCatching { mp.currentPosition.toLong().coerceAtLeast(0L) }.getOrDefault(0L)
        } else {
            0L
        }
        val dur = if (mp != null && prepared) {
            runCatching { mp.duration.toLong().takeIf { it > 0L } }.getOrNull()
        } else {
            null
        }
        onProgress(
            MediaProgressUpdate(
                panelId = panelId,
                playing = playing,
                positionMs = pos,
                durationMs = dur,
                aspectW = videoWidth,
                aspectH = videoHeight,
                error = error,
            ),
        )
    }

    private fun releaseInternal() {
        mainHandler.removeCallbacks(ticker)
        player?.let { mp ->
            runCatching { mp.setSurface(null) }
            runCatching { mp.reset() }
            runCatching { mp.release() }
        }
        player = null
        activePanelId = null
        activeMediaId = 0L
        activePath = null
        prepared = false
        wantPlaying = false
        pendingSeekMs = null
        videoWidth = null
        videoHeight = null
    }
}
