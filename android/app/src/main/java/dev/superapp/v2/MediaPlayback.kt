/**
 * Native Android SDK inline `<video>` and `<audio>` playback coordinator (`docs/RSS_SPEC.md` §5.3).
 *
 * Guarantees:
 * - Zero new Gradle dependencies (pure `android.media.MediaPlayer` + `AndroidEmbeddedExternalSurface`).
 * - Zero `SurfaceView` overlays that break GPU Overview zoom (`AndroidEmbeddedExternalSurface` uses
 *   a `TextureView`-backed Compose `RenderNode` so `graphicsLayer` Overview zoom scales live video cleanly).
 * - Zero prefetch before Play (except >=50% viewport-visible `autoplay && muted` clips when foreground & not Overview).
 * - End-to-end SSRF defense: every URL is routed through the shared Rust loopback `GuardedMediaProxy`
 *   (`CoreBridge.nativePrepareMediaProxyUrl`), which DNS-pins EVERY connection and redirect hop and
 *   blocks private/loopback/metadata IPs & unguardable HLS/DASH playlists before `MediaPlayer` streams bytes.
 * - Strict resource bounds: max 3 concurrent players (non-interactive silent autoplay NEVER evicts
 *   interactive or playing slots; LRU eviction preserves `resumeAtMs`), strict one-at-a-time interactive
 *   playback lock (never pausing silent autoplay loops), immediate off-main-thread `MediaPlayer.release()`
 *   on EVERY pause / off-screen scroll / Overview / locus switch / `Activity.onPause()`, and Android
 *   `AudioFocusRequest` management for unmuted playback.
 */
package dev.superapp.v2

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaPlayer
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Surface
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.State
import androidx.compose.runtime.mutableStateOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.withContext
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

const val MAX_ANDROID_ACTIVE_MEDIA_PLAYERS = 3

@Immutable
data class MediaKey(
    val panelId: Long,
    val mediaId: String,
)

enum class MediaPlaybackStatus {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Failed,
}

@Immutable
data class MediaClipState(
    val status: MediaPlaybackStatus = MediaPlaybackStatus.Idle,
    val positionMs: Long = 0L,
    val durationMs: Long? = null,
    val muted: Boolean = false,
    val hasPreparedPlayer: Boolean = false,
    val error: String? = null,
)

data class MediaClipRequest(
    val key: MediaKey,
    val isVideo: Boolean,
    val srcUrl: String,
    val muted: Boolean,
    val looping: Boolean,
    val autoplay: Boolean,
)

fun formatMediaTimeMs(ms: Long): String {
    val totalSecs = (ms.coerceAtLeast(0L)) / 1000L
    val mins = totalSecs / 60L
    val secs = totalSecs % 60L
    return "%02d:%02d".format(mins, secs)
}

/**
 * Pure JVM-testable gate executed inside `MediaPlayer.OnPreparedListener` so backgrounding
 * (`Activity.onPause`), Overview zoom, or a cancelled slot NEVER starts audio/video unexpectedly.
 */
internal fun shouldStartPreparedMedia(
    slotMatches: Boolean,
    wantPlay: Boolean,
    isForeground: Boolean,
    isOverviewOpen: Boolean,
): Boolean = slotMatches && wantPlay && isForeground && !isOverviewOpen

/**
 * Autoplay eligibility MUST check the effective muted state (including user `mutedOverrides`),
 * so an explicitly unmuted clip NEVER auto-restarts audibly after visibility/Overview transitions.
 */
internal fun isEligibleForSilentAutoplay(
    autoplay: Boolean,
    effectiveMuted: Boolean,
): Boolean = autoplay && effectiveMuted

/**
 * Pure JVM-testable hard cap on live native `MediaPlayer` handles held across main + `Dispatchers.IO`.
 * Permits are acquired BEFORE `MediaPlayer()` instantiation and released ONLY AFTER off-main-thread
 * `mp.stop()` + `mp.release()` actually finish, guaranteeing at most [maxPermits] real codec
 * instances exist simultaneously even across rapid play/pause/visibility churn.
 */
internal class NativePlayerPermitPool(
    private val maxPermits: Int = MAX_ANDROID_ACTIVE_MEDIA_PLAYERS,
) {
    class Permit internal constructor(private val pool: NativePlayerPermitPool) {
        private val released = AtomicBoolean(false)

        fun release() {
            if (released.compareAndSet(false, true)) {
                pool.releaseInternal()
            }
        }
    }

    private val sem = Semaphore(maxPermits)
    private val liveCount = AtomicInteger(0)
    private val peakCount = AtomicInteger(0)

    val activeCount: Int
        get() = liveCount.get()

    val peakActiveCount: Int
        get() = peakCount.get()

    suspend fun acquire(): Permit {
        sem.acquire()
        val cur = liveCount.incrementAndGet()
        while (true) {
            val prev = peakCount.get()
            if (cur <= prev || peakCount.compareAndSet(prev, cur)) break
        }
        return Permit(this)
    }

    private fun releaseInternal() {
        liveCount.decrementAndGet()
        sem.release()
    }
}

/**
 * Pure JVM-testable LRU-3 & one-at-a-time interactive lock tracker backing [MediaPlaybackCoordinator].
 */
internal class MediaSlotPolicy(
    private val maxSlots: Int = MAX_ANDROID_ACTIVE_MEDIA_PLAYERS,
) {
    data class SlotMeta(
        var status: MediaPlaybackStatus,
        var interactive: Boolean,
        var positionMs: Long,
        var lastTouchedSeq: Long,
    )

    data class TouchOutcome(
        val admitted: Boolean,
        val evicted: List<MediaKey>,
    )

    private var seq: Long = 0L
    val slots: MutableMap<MediaKey, SlotMeta> = linkedMapOf()
    val savedPositions: MutableMap<MediaKey, Long> = linkedMapOf()

    fun canAdmit(key: MediaKey, interactive: Boolean): Boolean {
        if (key in slots || slots.size < maxSlots) return true
        if (interactive) return true
        return slots.values.any {
            !it.interactive && it.status != MediaPlaybackStatus.Playing && it.status != MediaPlaybackStatus.Loading
        }
    }

    fun touch(
        key: MediaKey,
        status: MediaPlaybackStatus,
        interactive: Boolean,
        positionMs: Long = savedPositions[key] ?: 0L,
    ): TouchOutcome {
        seq += 1L
        val existing = slots[key]
        if (existing != null) {
            existing.status = status
            existing.interactive = interactive
            existing.positionMs = positionMs
            existing.lastTouchedSeq = seq
            return TouchOutcome(admitted = true, evicted = emptyList())
        }
        if (!canAdmit(key, interactive)) {
            return TouchOutcome(admitted = false, evicted = emptyList())
        }
        val evicted = mutableListOf<MediaKey>()
        while (slots.size >= maxSlots) {
            val victim = if (interactive) {
                slots.entries
                    .minWithOrNull(
                        compareBy<Map.Entry<MediaKey, SlotMeta>>(
                            { if (it.value.status == MediaPlaybackStatus.Playing || it.value.status == MediaPlaybackStatus.Loading) 1 else 0 },
                            { if (it.value.interactive) 1 else 0 },
                            { it.value.lastTouchedSeq },
                        ),
                    )
                    ?.key
            } else {
                // Silent autoplay may NEVER evict an interactive or actively Playing/Loading slot!
                slots.entries
                    .filter {
                        !it.value.interactive &&
                            it.value.status != MediaPlaybackStatus.Playing &&
                            it.value.status != MediaPlaybackStatus.Loading
                    }
                    .minByOrNull { it.value.lastTouchedSeq }
                    ?.key
            } ?: return TouchOutcome(admitted = false, evicted = evicted)
            val removed = slots.remove(victim)
            if (removed != null) {
                savedPositions[victim] = removed.positionMs
                evicted += victim
            }
        }
        slots[key] = SlotMeta(
            status = status,
            interactive = interactive,
            positionMs = positionMs,
            lastTouchedSeq = seq,
        )
        return TouchOutcome(admitted = true, evicted = evicted)
    }

    /**
     * Enforces the one-at-a-time interactive lock: pauses ONLY competing `interactive` slots —
     * NEVER pauses silent autoplay loops!
     */
    fun pauseOthers(keep: MediaKey): List<MediaKey> {
        val paused = mutableListOf<MediaKey>()
        for ((k, meta) in slots) {
            if (k != keep &&
                meta.interactive &&
                (meta.status == MediaPlaybackStatus.Playing || meta.status == MediaPlaybackStatus.Loading)
            ) {
                meta.status = MediaPlaybackStatus.Paused
                savedPositions[k] = meta.positionMs
                paused += k
            }
        }
        return paused
    }

    fun updatePosition(key: MediaKey, positionMs: Long) {
        slots[key]?.positionMs = positionMs
        savedPositions[key] = positionMs
    }

    fun removeSlot(key: MediaKey, keepResumePosition: Boolean) {
        val removed = slots.remove(key)
        if (keepResumePosition && removed != null) {
            savedPositions[key] = removed.positionMs
        } else if (!keepResumePosition) {
            savedPositions.remove(key)
        }
    }

    fun activeKeyForPanel(panelId: Long): MediaKey? =
        slots.entries
            .filter { it.key.panelId == panelId }
            .maxByOrNull { it.value.lastTouchedSeq }
            ?.key
}

class MediaPlaybackCoordinator(
    private val appContext: Context? = null,
    private val prepareProxyUrl: (String) -> String = { url ->
        runCatching { CoreBridge.nativePrepareMediaProxyUrl(url).orEmpty() }
            .getOrElse { "err:Media proxy preparation failed" }
    },
    private val revokeProxyUrl: (String) -> Unit = { url ->
        runCatching { CoreBridge.nativeRevokeMediaProxyUrl(url) }
    },
    private val mediaPlayerFactory: () -> MediaPlayer = { MediaPlayer() },
    private val mainDispatcher: kotlinx.coroutines.CoroutineDispatcher = Dispatchers.Main.immediate,
    private val ioDispatcher: kotlinx.coroutines.CoroutineDispatcher = Dispatchers.IO,
    private val useMainLooperHandler: Boolean = true,
) {
    private companion object {
        const val TAG = "SuperappMedia"
        const val PROGRESS_TICK_MS = 250L
    }

    private class NativeSlot(
        val req: MediaClipRequest,
        var interactive: Boolean,
        var player: MediaPlayer? = null,
        var permit: NativePlayerPermitPool.Permit? = null,
        var proxyUrl: String? = null,
        var prepared: Boolean = false,
        var wantPlay: Boolean = true,
        var muted: Boolean = req.muted,
        var surface: Surface? = null,
        var validationGen: Long = 0L,
    )

    private val policy = MediaSlotPolicy(MAX_ANDROID_ACTIVE_MEDIA_PLAYERS)
    private val playerPermits = NativePlayerPermitPool(MAX_ANDROID_ACTIVE_MEDIA_PLAYERS)
    private val nativeSlots = mutableMapOf<MediaKey, NativeSlot>()
    private val stateHolders = mutableMapOf<MediaKey, androidx.compose.runtime.MutableState<MediaClipState>>()
    private val mutedOverrides = mutableMapOf<MediaKey, Boolean>()
    private val savedDurations = mutableMapOf<MediaKey, Long>()
    private val manuallyPaused = mutableSetOf<MediaKey>()
    private val visibleClips = mutableMapOf<MediaKey, MediaClipRequest>()
    private val activeSurfaces = mutableMapOf<MediaKey, Surface>()
    private val mainHandler: Handler? = if (useMainLooperHandler) Handler(Looper.getMainLooper()) else null
    private val scope = CoroutineScope(SupervisorJob() + mainDispatcher)
    private val releaseIoScope = CoroutineScope(SupervisorJob() + ioDispatcher)

    internal val activePermitCountForTest: Int
        get() = playerPermits.activeCount

    internal val nativeSlotCountForTest: Int
        get() = nativeSlots.size
    private var nextValidationGen: Long = 1L
    private var progressTickScheduled: Boolean = false
    private var isForeground: Boolean = true
    private var isOverviewOpen: Boolean = false
    private var visiblePanelIds: Set<Long> = emptySet()

    private val mediaAudioAttributes: AudioAttributes by lazy {
        AudioAttributes.Builder()
            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .build()
    }
    private var audioFocusRequest: AudioFocusRequest? = null

    private val progressRunnable = object : Runnable {
        override fun run() {
            progressTickScheduled = false
            var anyPlaying = false
            for ((key, slot) in nativeSlots) {
                val mp = slot.player ?: continue
                if (!slot.prepared) continue
                val playing = runCatching { mp.isPlaying }.getOrDefault(false)
                if (playing) {
                    anyPlaying = true
                    val pos = runCatching { mp.currentPosition.toLong().coerceAtLeast(0L) }.getOrDefault(0L)
                    val dur = runCatching { mp.duration.toLong() }.getOrDefault(-1L).takeIf { it > 0L }
                    if (dur != null) {
                        savedDurations[key] = dur
                    }
                    policy.updatePosition(key, pos)
                    updateUiState(key) {
                        it.copy(
                            status = MediaPlaybackStatus.Playing,
                            positionMs = pos,
                            durationMs = dur ?: it.durationMs,
                            hasPreparedPlayer = true,
                        )
                    }
                }
            }
            if (anyPlaying) {
                scheduleProgressTick()
            }
        }
    }

    fun isMuted(key: MediaKey, defaultMuted: Boolean): Boolean =
        nativeSlots[key]?.muted ?: mutedOverrides[key] ?: defaultMuted

    fun observe(key: MediaKey, defaultMuted: Boolean): State<MediaClipState> {
        return stateHolders.getOrPut(key) {
            mutableStateOf(
                MediaClipState(
                    status = MediaPlaybackStatus.Idle,
                    positionMs = policy.savedPositions[key] ?: 0L,
                    durationMs = savedDurations[key],
                    muted = mutedOverrides[key] ?: defaultMuted,
                    hasPreparedPlayer = false,
                ),
            )
        }
    }

    fun attachSurface(key: MediaKey, surface: Surface) {
        activeSurfaces[key] = surface
        val slot = nativeSlots[key]
        if (slot != null) {
            slot.surface = surface
            runCatching { slot.player?.setSurface(surface) }
        }
    }

    fun detachSurface(key: MediaKey, surface: Surface) {
        if (activeSurfaces[key] === surface) {
            activeSurfaces.remove(key)
        }
        val slot = nativeSlots[key]
        if (slot != null && slot.surface === surface) {
            slot.surface = null
            runCatching { slot.player?.setSurface(null) }
        }
    }

    fun setForeground(foreground: Boolean) {
        if (isForeground == foreground) return
        isForeground = foreground
        if (!foreground) {
            pauseAll()
        } else if (!isOverviewOpen) {
            resumeVisibleAutoplay()
        }
    }

    /**
     * Tracks actual Compose viewport intersection (>=50% visible) for every rendered media block:
     * - Entering >=50% visibility starts/resumes `autoplay && muted` clips unless manually paused.
     * - Leaving <50% visibility immediately releases `<video>` decoders (preserving `resumeAtMs`,
     *   NOT marking manually paused so scrolling back into view auto-resumes silent loops).
     */
    fun setClipVisibility(req: MediaClipRequest, visible: Boolean, surface: Surface? = null) {
        val key = req.key
        if (visible) {
            visibleClips[key] = req
            if (isEligibleForSilentAutoplay(req.autoplay, isMuted(key, req.muted)) &&
                isForeground &&
                !isOverviewOpen &&
                key !in manuallyPaused &&
                key !in nativeSlots &&
                stateHolders[key]?.value?.status != MediaPlaybackStatus.Failed &&
                policy.canAdmit(key, interactive = false)
            ) {
                startClip(req, interactive = false, surface = surface ?: activeSurfaces[key])
            }
        } else {
            visibleClips.remove(key)
            if (req.isVideo && key in nativeSlots) {
                val pos = releaseNativeSlot(key, keepResumePosition = true)
                updateUiState(key) {
                    it.copy(
                        status = MediaPlaybackStatus.Paused,
                        positionMs = pos ?: it.positionMs,
                        hasPreparedPlayer = false,
                    )
                }
                abandonAudioFocusIfUnused()
            }
        }
    }

    fun togglePlay(req: MediaClipRequest, interactive: Boolean, surface: Surface? = null) {
        val key = req.key
        val curState = stateHolders[key]?.value ?: MediaClipState()
        val existing = nativeSlots[key]

        if (existing != null &&
            (curState.status == MediaPlaybackStatus.Playing || curState.status == MediaPlaybackStatus.Loading)
        ) {
            // Immediate decoder release on EVERY user pause (preserving resumeAtMs + durationMs)!
            manuallyPaused += key
            val pos = releaseNativeSlot(key, keepResumePosition = true)
            updateUiState(key) {
                it.copy(
                    status = MediaPlaybackStatus.Paused,
                    positionMs = pos ?: it.positionMs,
                    hasPreparedPlayer = false,
                )
            }
            abandonAudioFocusIfUnused()
            return
        }

        manuallyPaused -= key
        if (curState.status == MediaPlaybackStatus.Ended) {
            policy.savedPositions[key] = 0L
        }
        if (existing != null) {
            releaseNativeSlot(key, keepResumePosition = curState.status != MediaPlaybackStatus.Ended)
        }
        startClip(req, interactive = interactive, surface = surface ?: activeSurfaces[key])
    }

    private fun startClip(req: MediaClipRequest, interactive: Boolean, surface: Surface?) {
        val key = req.key
        if (!isForeground || isOverviewOpen) return

        val resumeAtMs = policy.savedPositions[key] ?: 0L
        val outcome = policy.touch(key, MediaPlaybackStatus.Loading, interactive, resumeAtMs)
        if (!outcome.admitted) {
            // Non-interactive silent autoplay skipped because all 3 slots are busy/interactive.
            return
        }
        for (victim in outcome.evicted) {
            val vPos = releaseNativeSlot(victim, keepResumePosition = true)
            updateUiState(victim) {
                it.copy(
                    status = MediaPlaybackStatus.Idle,
                    positionMs = vPos ?: it.positionMs,
                    hasPreparedPlayer = false,
                )
            }
        }
        if (interactive) {
            pauseOtherInteractiveSlots(key)
        }

        val gen = nextValidationGen++
        val effectiveMuted = mutedOverrides[key] ?: req.muted
        val slot = NativeSlot(
            req = req,
            interactive = interactive,
            muted = effectiveMuted,
            wantPlay = true,
            surface = surface,
            validationGen = gen,
        )
        nativeSlots[key] = slot
        updateUiState(key) {
            it.copy(
                status = MediaPlaybackStatus.Loading,
                positionMs = resumeAtMs,
                durationMs = savedDurations[key] ?: it.durationMs,
                muted = effectiveMuted,
                hasPreparedPlayer = false,
                error = null,
            )
        }

        scope.launch {
            val proxyResp = withContext(ioDispatcher) { prepareProxyUrl(req.srcUrl) }
            val liveSlot = nativeSlots[key]
            if (liveSlot == null ||
                liveSlot !== slot ||
                liveSlot.validationGen != gen ||
                !liveSlot.wantPlay ||
                !isForeground ||
                isOverviewOpen
            ) {
                if (proxyResp.startsWith("ok:")) {
                    val staleUrl = proxyResp.removePrefix("ok:")
                    releaseIoScope.launch { revokeProxyUrl(staleUrl) }
                }
                if (liveSlot === slot) {
                    releaseNativeSlot(key, keepResumePosition = true)
                    updateUiState(key) {
                        it.copy(
                            status = if (it.positionMs > 0L) MediaPlaybackStatus.Paused else MediaPlaybackStatus.Idle,
                            hasPreparedPlayer = false,
                        )
                    }
                }
                return@launch
            }
            if (!proxyResp.startsWith("ok:")) {
                val errMsg = proxyResp.removePrefix("err:").ifBlank { "Blocked media URL" }
                releaseNativeSlot(key, keepResumePosition = true)
                updateUiState(key) {
                    it.copy(
                        status = MediaPlaybackStatus.Failed,
                        hasPreparedPlayer = false,
                        error = errMsg,
                    )
                }
                abandonAudioFocusIfUnused()
                return@launch
            }
            val guardedProxyUrl = proxyResp.removePrefix("ok:")
            // Wait until an actual native MediaPlayer permit is free (holding permits until
            // off-main-thread `mp.release()` completes!) so real codec count NEVER exceeds 3!
            val permit = playerPermits.acquire()
            val liveAfterPermit = nativeSlots[key]
            if (liveAfterPermit == null ||
                liveAfterPermit !== slot ||
                liveAfterPermit.validationGen != gen ||
                !liveAfterPermit.wantPlay ||
                !isForeground ||
                isOverviewOpen
            ) {
                permit.release()
                releaseIoScope.launch { revokeProxyUrl(guardedProxyUrl) }
                if (liveAfterPermit === slot) {
                    releaseNativeSlot(key, keepResumePosition = true)
                    updateUiState(key) {
                        it.copy(
                            status = if (it.positionMs > 0L) MediaPlaybackStatus.Paused else MediaPlaybackStatus.Idle,
                            hasPreparedPlayer = false,
                        )
                    }
                }
                return@launch
            }
            liveAfterPermit.permit = permit
            liveAfterPermit.proxyUrl = guardedProxyUrl
            startMediaPlayer(liveAfterPermit, guardedProxyUrl, resumeAtMs)
        }
    }

    private fun startMediaPlayer(slot: NativeSlot, guardedProxyUrl: String, resumeAtMs: Long) {
        val key = slot.req.key
        if (!slot.wantPlay || !isForeground || isOverviewOpen) {
            releaseNativeSlot(key, keepResumePosition = true)
            updateUiState(key) { it.copy(status = MediaPlaybackStatus.Paused, hasPreparedPlayer = false) }
            return
        }
        try {
            val mp = mediaPlayerFactory()
            slot.player = mp
            mp.setAudioAttributes(mediaAudioAttributes)
            mp.isLooping = slot.req.looping
            val vol = if (slot.muted) 0f else 1f
            mp.setVolume(vol, vol)
            val surf = slot.surface ?: activeSurfaces[key]
            if (slot.req.isVideo && surf != null) {
                slot.surface = surf
                mp.setSurface(surf)
            }
            mp.setOnPreparedListener { readyPlayer ->
                if (!shouldStartPreparedMedia(
                        slotMatches = nativeSlots[key] === slot,
                        wantPlay = slot.wantPlay,
                        isForeground = isForeground,
                        isOverviewOpen = isOverviewOpen,
                    )
                ) {
                    val strayPermit = if (nativeSlots[key] === slot) {
                        slot.player = null
                        val p = slot.permit
                        slot.permit = null
                        p
                    } else {
                        null
                    }
                    releasePlayerOffMainThread(readyPlayer, strayPermit)
                    if (nativeSlots[key] === slot) {
                        releaseNativeSlot(key, keepResumePosition = true)
                        updateUiState(key) {
                            it.copy(
                                status = if (it.positionMs > 0L) MediaPlaybackStatus.Paused else MediaPlaybackStatus.Idle,
                                hasPreparedPlayer = false,
                            )
                        }
                    }
                    return@setOnPreparedListener
                }
                slot.prepared = true
                if (!slot.muted) {
                    requestAudioFocusIfNeeded()
                }
                val dur = runCatching { readyPlayer.duration.toLong() }.getOrDefault(-1L).takeIf { it > 0L }
                if (dur != null) {
                    savedDurations[key] = dur
                }
                if (resumeAtMs > 0L && (dur == null || resumeAtMs < dur - 200L)) {
                    runCatching { readyPlayer.seekTo(resumeAtMs.toInt()) }
                }
                runCatching { readyPlayer.start() }
                policy.touch(key, MediaPlaybackStatus.Playing, slot.interactive, resumeAtMs)
                updateUiState(key) {
                    it.copy(
                        status = MediaPlaybackStatus.Playing,
                        durationMs = dur ?: it.durationMs,
                        positionMs = resumeAtMs,
                        hasPreparedPlayer = true,
                        error = null,
                    )
                }
                scheduleProgressTick()
            }
            mp.setOnCompletionListener {
                if (nativeSlots[key] !== slot) return@setOnCompletionListener
                if (!slot.req.looping) {
                    val dur = savedDurations[key]
                    releaseNativeSlot(key, keepResumePosition = false)
                    policy.savedPositions[key] = 0L
                    updateUiState(key) {
                        it.copy(
                            status = MediaPlaybackStatus.Ended,
                            positionMs = dur ?: it.durationMs ?: it.positionMs,
                            hasPreparedPlayer = false,
                        )
                    }
                    abandonAudioFocusIfUnused()
                }
            }
            mp.setOnErrorListener { _, what, extra ->
                if (nativeSlots[key] !== slot) return@setOnErrorListener true
                runCatching { Log.w(TAG, "MediaPlayer error for ${slot.req.srcUrl}: what=$what extra=$extra") }
                releaseNativeSlot(key, keepResumePosition = true)
                updateUiState(key) {
                    it.copy(
                        status = MediaPlaybackStatus.Failed,
                        hasPreparedPlayer = false,
                        error = "Unsupported media format ($what)",
                    )
                }
                abandonAudioFocusIfUnused()
                true
            }
            mp.setDataSource(guardedProxyUrl)
            mp.prepareAsync()
        } catch (err: Exception) {
            runCatching { Log.w(TAG, "MediaPlayer setup failed for ${slot.req.srcUrl}", err) }
            releaseNativeSlot(key, keepResumePosition = true)
            updateUiState(key) {
                it.copy(
                    status = MediaPlaybackStatus.Failed,
                    hasPreparedPlayer = false,
                    error = err.message ?: "Playback failed",
                )
            }
            abandonAudioFocusIfUnused()
        }
    }

    fun seekFraction(key: MediaKey, fraction: Float) {
        val clamped = fraction.coerceIn(0f, 1f)
        val slot = nativeSlots[key]
        val mp = slot?.player
        val dur = if (mp != null && slot.prepared) {
            runCatching { mp.duration.toLong() }.getOrDefault(-1L).takeIf { it > 0L }
        } else {
            savedDurations[key]
        } ?: return
        val targetMs = (dur * clamped).toLong().coerceIn(0L, dur)
        if (mp != null && slot.prepared) {
            runCatching { mp.seekTo(targetMs.toInt()) }
        }
        policy.updatePosition(key, targetMs)
        updateUiState(key) {
            val nextStatus = if (it.status == MediaPlaybackStatus.Ended) MediaPlaybackStatus.Paused else it.status
            it.copy(status = nextStatus, positionMs = targetMs)
        }
    }

    fun toggleMute(key: MediaKey, defaultMuted: Boolean) {
        val cur = isMuted(key, defaultMuted)
        val next = !cur
        mutedOverrides[key] = next
        nativeSlots[key]?.let { slot ->
            slot.muted = next
            val vol = if (next) 0f else 1f
            runCatching { slot.player?.setVolume(vol, vol) }
            if (!next) {
                slot.interactive = true
                policy.touch(key, stateHolders[key]?.value?.status ?: MediaPlaybackStatus.Playing, true)
                pauseOtherInteractiveSlots(key)
                requestAudioFocusIfNeeded()
            } else {
                abandonAudioFocusIfUnused()
            }
        }
        updateUiState(key) { it.copy(muted = next) }
    }

    fun toggleForPanel(panelId: Long, snapshot: AppSnapshot) {
        val panel = snapshot.panels[panelId.toString()] ?: return
        val blocks = panel.bricks
            .filterIsInstance<BrickDto.RichDocument>()
            .flatMap { it.doc.blocks }
        val mediaBlocks = mutableListOf<DocBlockDto.Media>()
        collectMediaBlocks(blocks, mediaBlocks)
        if (mediaBlocks.isEmpty()) return
        val preferred = policy.activeKeyForPanel(panelId)?.mediaId
        val target = mediaBlocks.firstOrNull { it.mediaId == preferred } ?: mediaBlocks.first()
        val key = MediaKey(panelId, target.mediaId)
        togglePlay(
            MediaClipRequest(
                key = key,
                isVideo = target.kind == "video",
                srcUrl = target.srcUrl,
                muted = target.muted,
                looping = target.looping,
                autoplay = target.autoplay,
            ),
            interactive = !isMuted(key, target.muted),
            surface = activeSurfaces[key],
        )
    }

    /**
     * Immediately stops & releases EVERY active, preparing, or validating slot (e.g. on
     * `Activity.onPause()`, Overview zoom, or audio focus loss), resetting `Loading`/`Playing`
     * UI states cleanly while preserving `resumeAtMs` and NOT setting `manuallyPaused`.
     */
    fun pauseAll() {
        mainHandler?.removeCallbacks(progressRunnable)
        progressTickScheduled = false
        for (key in nativeSlots.keys.toList()) {
            val pos = releaseNativeSlot(key, keepResumePosition = true)
            updateUiState(key) { prev ->
                val resolvedPos = pos ?: prev.positionMs
                val nextStatus = when (prev.status) {
                    MediaPlaybackStatus.Playing -> MediaPlaybackStatus.Paused
                    MediaPlaybackStatus.Loading ->
                        if (resolvedPos > 0L) MediaPlaybackStatus.Paused else MediaPlaybackStatus.Idle
                    else -> prev.status
                }
                prev.copy(
                    status = nextStatus,
                    positionMs = resolvedPos,
                    hasPreparedPlayer = false,
                )
            }
        }
        abandonAudioFocusIfUnused()
    }

    fun reconcileSnapshot(snapshot: AppSnapshot) {
        val prevOverview = isOverviewOpen
        isOverviewOpen = snapshot.overviewOpen
        val openPanels = snapshot.panels.keys.mapNotNull { it.toLongOrNull() }.toSet()
        val nextVisiblePanels: Set<Long> = if (snapshot.overviewOpen) {
            emptySet()
        } else {
            val locus = snapshot.loci.getOrNull(snapshot.activeLocus)
            buildSet<Long> {
                locus?.mainPanelIds?.forEach { add(it) }
                if (locus?.sidebarOpen == true) {
                    locus.sidebarInfo?.activePanel?.let { add(it) }
                }
            }
        }
        visiblePanelIds = nextVisiblePanels

        if (snapshot.overviewOpen) {
            pauseAll()
        }

        val toClose = (nativeSlots.keys + stateHolders.keys + visibleClips.keys)
            .filter { it.panelId !in openPanels }
            .toSet()
        for (k in toClose) {
            releaseNativeSlot(k, keepResumePosition = false)
            stateHolders.remove(k)
            mutedOverrides.remove(k)
            savedDurations.remove(k)
            manuallyPaused.remove(k)
            visibleClips.remove(k)
            activeSurfaces.remove(k)
        }
        val toReleaseOffscreen = nativeSlots.keys.filter { it.panelId in openPanels && it.panelId !in nextVisiblePanels }
        for (k in toReleaseOffscreen) {
            val pos = releaseNativeSlot(k, keepResumePosition = true)
            updateUiState(k) {
                it.copy(
                    status = MediaPlaybackStatus.Paused,
                    positionMs = pos ?: it.positionMs,
                    hasPreparedPlayer = false,
                )
            }
        }
        abandonAudioFocusIfUnused()

        if ((prevOverview && !snapshot.overviewOpen) || (!snapshot.overviewOpen && isForeground)) {
            resumeVisibleAutoplay()
        }
    }

    fun releaseAll() {
        mainHandler?.removeCallbacks(progressRunnable)
        progressTickScheduled = false
        for (k in nativeSlots.keys.toList()) {
            releaseNativeSlot(k, keepResumePosition = false)
        }
        abandonAudioFocusIfUnused()
        stateHolders.clear()
        visibleClips.clear()
        activeSurfaces.clear()
        scope.cancel()
    }

    private fun resumeVisibleAutoplay() {
        if (!isForeground || isOverviewOpen) return
        for ((key, req) in visibleClips.toMap()) {
            if (visiblePanelIds.isNotEmpty() && key.panelId !in visiblePanelIds) continue
            if (isEligibleForSilentAutoplay(req.autoplay, isMuted(key, req.muted)) &&
                key !in manuallyPaused &&
                key !in nativeSlots &&
                stateHolders[key]?.value?.status != MediaPlaybackStatus.Failed &&
                policy.canAdmit(key, interactive = false)
            ) {
                startClip(req, interactive = false, surface = activeSurfaces[key])
            }
        }
    }

    private fun pauseOtherInteractiveSlots(keep: MediaKey) {
        val toPause = policy.pauseOthers(keep)
        for (k in toPause) {
            val pos = releaseNativeSlot(k, keepResumePosition = true)
            updateUiState(k) {
                it.copy(
                    status = MediaPlaybackStatus.Paused,
                    positionMs = pos ?: it.positionMs,
                    hasPreparedPlayer = false,
                )
            }
        }
    }

    private fun releaseNativeSlot(key: MediaKey, keepResumePosition: Boolean): Long? {
        val slot = nativeSlots.remove(key)
        var capturedPos: Long? = null
        if (slot != null) {
            slot.wantPlay = false
            slot.validationGen = 0L
            val pu = slot.proxyUrl
            slot.proxyUrl = null
            if (pu != null) {
                releaseIoScope.launch { revokeProxyUrl(pu) }
            }
            val permit = slot.permit
            slot.permit = null
            val mp = slot.player
            if (mp != null) {
                if (keepResumePosition && slot.prepared) {
                    capturedPos = runCatching { mp.currentPosition.toLong().coerceAtLeast(0L) }.getOrNull()
                    if (capturedPos != null) {
                        policy.updatePosition(key, capturedPos)
                    }
                }
                releasePlayerOffMainThread(mp, permit)
            } else {
                permit?.release()
            }
            slot.player = null
            slot.surface = null
            slot.prepared = false
        }
        policy.removeSlot(key, keepResumePosition)
        return capturedPos ?: policy.savedPositions[key]
    }

    private fun releasePlayerOffMainThread(
        mp: MediaPlayer,
        permit: NativePlayerPermitPool.Permit?,
    ) {
        runCatching { mp.setOnPreparedListener(null) }
        runCatching { mp.setOnCompletionListener(null) }
        runCatching { mp.setOnErrorListener(null) }
        runCatching { mp.setSurface(null) }
        releaseIoScope.launch {
            try {
                runCatching { mp.stop() }
                runCatching { mp.release() }
            } finally {
                permit?.release()
            }
        }
    }

    private fun requestAudioFocusIfNeeded() {
        val ctx = appContext ?: return
        val handler = mainHandler ?: return
        val am = ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        if (audioFocusRequest == null) {
            val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(mediaAudioAttributes)
                .setOnAudioFocusChangeListener(
                    { change ->
                        if (change == AudioManager.AUDIOFOCUS_LOSS ||
                            change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT
                        ) {
                            pauseAll()
                        }
                    },
                    handler,
                )
                .build()
            audioFocusRequest = req
            runCatching { am.requestAudioFocus(req) }
        }
    }

    private fun abandonAudioFocusIfUnused() {
        val anyUnmutedActive = nativeSlots.values.any { !it.muted && it.wantPlay }
        if (anyUnmutedActive) return
        val req = audioFocusRequest ?: return
        audioFocusRequest = null
        val ctx = appContext ?: return
        val am = ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        runCatching { am.abandonAudioFocusRequest(req) }
    }

    private fun updateUiState(key: MediaKey, transform: (MediaClipState) -> MediaClipState) {
        val holder = stateHolders[key] ?: return
        holder.value = transform(holder.value)
    }

    private fun scheduleProgressTick() {
        val handler = mainHandler ?: return
        if (!progressTickScheduled) {
            progressTickScheduled = true
            handler.postDelayed(progressRunnable, PROGRESS_TICK_MS)
        }
    }
}

private fun collectMediaBlocks(blocks: List<DocBlockDto>, out: MutableList<DocBlockDto.Media>) {
    for (b in blocks) {
        when (b) {
            is DocBlockDto.Media -> out += b
            is DocBlockDto.Quote -> collectMediaBlocks(b.blocks, out)
            is DocBlockDto.Card -> collectMediaBlocks(b.blocks, out)
            is DocBlockDto.ListBlock -> b.items.forEach { collectMediaBlocks(it, out) }
            is DocBlockDto.Columns -> b.cols.forEach { collectMediaBlocks(it, out) }
            else -> {}
        }
    }
}
