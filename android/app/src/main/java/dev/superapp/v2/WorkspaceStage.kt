/**
 * Live per-Locus spatial stage router for Galaxy Fold 8, reused both at 1:1 and
 * GPU-scaled inside Overview & MRU Quick-Switcher.
 *
 * Routes between Cover (`1 × 4u`) and Inner (`2 × 4u` hinge-straddling) stages, and
 * syncs Sidebar focus cleanly when folding from Inner to Cover with the Sidebar open.
 */
package dev.superapp.v2

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp

/**
 * Pure check for whether a losing-focus event on `panelId` in `(inSidebar, isFullscreen)` is
 * caused by Compose detaching the old slot during an in-place remount (e.g. Main -> Sidebar,
 * Fullscreen -> Sidebar, Main <-> Fullscreen) rather than a genuine blur/focus change.
 */
internal fun isPanelRemountingInPlace(
    focusedPanelId: Long?,
    fullscreenPanelId: Long?,
    focusInSidebar: Boolean,
    overlay: String,
    overviewOpen: Boolean,
    panelId: Long,
    inSidebar: Boolean,
    isFullscreen: Boolean,
): Boolean {
    if (overlay != "None" || overviewOpen || focusedPanelId != panelId) return false
    val nowFullscreen = fullscreenPanelId == panelId
    if (nowFullscreen != isFullscreen) return true
    return !nowFullscreen && focusInSidebar != inSidebar
}

/**
 * Hoisted per-panel and per-Locus scroll & text-input state registry so entering/exiting
 * Fullscreen or moving panels across Main <-> Sidebar preserves exact scroll offsets,
 * active text-input focus, and caret/selection ranges.
 */
internal class PanelScrollStore {
    private val bodyScrolls = mutableMapOf<Long, ScrollState>()
    private val listScrolls = mutableMapOf<Pair<Long, String>, LazyListState>()
    private val listLastCursorIndices = mutableMapOf<Pair<Long, String>, Int>()
    private val listLastFilterFocused = mutableMapOf<Pair<Long, String>, Boolean>()
    private val locusMainScrolls = mutableMapOf<Long, ScrollState>()
    private val locusLastCameraKeys = mutableMapOf<Long, Any>()
    private val inputValues = mutableMapOf<Pair<Long, String>, TextFieldValue>()
    private val editorRestoredEpochs = mutableMapOf<Long, Long>()
    var activeInput: Pair<Long, String>? = null
        private set

    fun bodyScrollFor(panelId: Long): ScrollState =
        bodyScrolls.getOrPut(panelId) { ScrollState(initial = 0) }

    fun listScrollFor(panelId: Long, listId: String = ""): LazyListState =
        listScrolls.getOrPut(panelId to listId) { LazyListState() }

    fun locusMainScrollFor(locusId: Long, initialPx: Int): ScrollState =
        locusMainScrolls.getOrPut(locusId) { ScrollState(initial = initialPx) }

    fun textFieldValueFor(panelId: Long, fieldKey: String, serverText: String): TextFieldValue {
        val key = panelId to fieldKey
        val cached = inputValues[key]
        if (cached != null) {
            if (cached.text == serverText) return cached
            val start = cached.selection.start.coerceIn(0, serverText.length)
            val end = cached.selection.end.coerceIn(0, serverText.length)
            val reconciled = TextFieldValue(serverText, TextRange(start, end))
            inputValues[key] = reconciled
            return reconciled
        }
        val initial = TextFieldValue(serverText, TextRange(serverText.length))
        inputValues[key] = initial
        return initial
    }

    fun updateTextFieldValue(panelId: Long, fieldKey: String, value: TextFieldValue) {
        inputValues[panelId to fieldKey] = value
    }

    fun setInputFocused(panelId: Long, fieldKey: String) {
        activeInput = panelId to fieldKey
    }

    fun clearInputFocusIfMatches(panelId: Long, fieldKey: String) {
        if (activeInput == (panelId to fieldKey)) {
            activeInput = null
        }
    }

    fun isInputFocused(panelId: Long, fieldKey: String): Boolean =
        activeInput == (panelId to fieldKey)

    fun syncFocusedPanel(focusedPanelId: Long?, overlay: String, overviewOpen: Boolean) {
        if (overlay != "None" || overviewOpen || activeInput?.first != focusedPanelId) {
            activeInput = null
        }
    }

    fun isPanelRemounting(
        snapshot: AppSnapshot,
        panelId: Long,
        inSidebar: Boolean,
        isFullscreen: Boolean,
    ): Boolean = isPanelRemountingInPlace(
        focusedPanelId = snapshot.focusedPanelId,
        fullscreenPanelId = snapshot.fullscreenPanelId,
        focusInSidebar = snapshot.currentLocus()?.focusInSidebar == true,
        overlay = snapshot.overlay,
        overviewOpen = snapshot.overviewOpen,
        panelId = panelId,
        inSidebar = inSidebar,
        isFullscreen = isFullscreen,
    )

    /**
     * Returns `true` only when `cursorIndex` genuinely changed for `(panelId, listId)`, preventing
     * fullscreen remounts from scrolling back to the cursor over a user's manual scroll offset.
     */
    fun consumeListCursorChange(panelId: Long, listId: String, cursorIndex: Int): Boolean {
        val key = panelId to listId
        val prev = listLastCursorIndices[key]
        if (prev == cursorIndex) return false
        listLastCursorIndices[key] = cursorIndex
        return true
    }

    /**
     * Returns `true` only when `filterActive` transitioned for `(panelId, listId)`, preventing fullscreen
     * remounts while a filter is focused from snapping scroll back to row 0.
     */
    fun consumeListFilterFocusChange(panelId: Long, listId: String, filterActive: Boolean): Boolean {
        val key = panelId to listId
        val prev = listLastFilterFocused[key]
        if (prev == filterActive) return false
        listLastFilterFocused[key] = filterActive
        return true
    }

    /**
     * Returns `true` only when the locus's structural camera key actually changed since the last
     * sync — skipping redundant focus-recentering on re-mount after exiting Fullscreen.
     */
    fun consumeCameraKeyChange(locusId: Long, key: Any): Boolean {
        val prev = locusLastCameraKeys[locusId]
        if (prev == key) return false
        locusLastCameraKeys[locusId] = key
        return true
    }

    fun seedCameraKeyIfAbsent(locusId: Long, key: Any) {
        locusLastCameraKeys.putIfAbsent(locusId, key)
    }

    fun seedListCursorIndex(panelId: Long, listId: String, cursorIndex: Int) {
        listLastCursorIndices[panelId to listId] = cursorIndex
    }

    /**
     * Returns `true` when [epoch] is a new non-zero restored selection epoch for [panelId]
     * (including initial workspace restore on first mount with `epoch >= 1`), and records it so
     * subsequent remounts (e.g. locus switching) do not re-apply an old cursor position.
     */
    fun consumeEditorRestoreEpoch(panelId: Long, epoch: Long): Boolean {
        if (epoch <= 0L) return false
        val prev = editorRestoredEpochs[panelId]
        if (prev == epoch) return false
        editorRestoredEpochs[panelId] = epoch
        return true
    }

    /**
     * Captures measured body scroll offsets, list scroll indices/offsets, Fold Inner locus
     * horizontal offsets (in dp), and UTF-8 editor cursor ranges for workspace persistence.
     */
    fun captureForPersistence(
        snapshot: AppSnapshot,
        density: Float,
    ): CoreCommand.SaveWorkspaceState {
        val safeDensity = density.coerceAtLeast(1f)
        val panelScrolls = mutableMapOf<String, HostPanelScrollInputDto>()
        val editorCursors = mutableMapOf<String, List<Int>>()

        val livePanelIds = snapshot.loci
            .flatMap { l ->
                l.mainPanelIds + (l.sidebarInfo?.tabs?.map { it.activePanelId } ?: emptyList())
            }
            .toSet() + snapshot.panels.keys.mapNotNull { it.toLongOrNull() }

        for (pid in livePanelIds) {
            val panelDto = snapshot.panel(pid)
            val bodyState = bodyScrolls[pid]
            val bodyMeasured = bodyState != null && bodyState.maxValue != Int.MAX_VALUE
            val bodyYDp = if (bodyMeasured) {
                (bodyState.value.toFloat() / safeDensity).coerceAtLeast(0f)
            } else {
                0f
            }
            val isChatPanel = panelDto?.kind == "agent.session"
            val atBottom: Boolean? = if (isChatPanel && bodyMeasured) {
                val maxV = bodyState.maxValue
                val tolPx = (4f * safeDensity).toInt().coerceAtLeast(4)
                maxV <= 2 || (maxV - bodyState.value) <= tolPx
            } else {
                null
            }

            val listsOut = mutableMapOf<String, HostListScrollInputDto>()
            for ((key, lazyState) in listScrolls) {
                if (key.first != pid) continue
                val info = lazyState.layoutInfo
                if (info.totalItemsCount > 0 || info.visibleItemsInfo.isNotEmpty()) {
                    val idx = lazyState.firstVisibleItemIndex.coerceAtLeast(0)
                    val offDp = (lazyState.firstVisibleItemScrollOffset.toFloat() / safeDensity)
                        .coerceAtLeast(0f)
                    listsOut[key.second] = HostListScrollInputDto(
                        offsetYDp = offDp,
                        firstItemIndex = idx,
                        firstItemOffsetDp = offDp,
                    )
                }
            }

            if (bodyMeasured || listsOut.isNotEmpty()) {
                panelScrolls[pid.toString()] = HostPanelScrollInputDto(
                    bodyYDp = bodyYDp,
                    bodyMeasured = bodyMeasured,
                    atBottom = atBottom,
                    lists = listsOut,
                )
            }

            val edVal = inputValues[pid to "editor"]
            if (edVal != null && panelDto?.kind == "notes.editor") {
                val text = edVal.text
                val startU16 = edVal.selection.start.coerceIn(0, text.length)
                val endU16 = edVal.selection.end.coerceIn(0, text.length)
                val startUtf8 = text.substring(0, startU16).toByteArray(Charsets.UTF_8).size
                val endUtf8 = text.substring(0, endU16).toByteArray(Charsets.UTF_8).size
                editorCursors[pid.toString()] = listOf(startUtf8, endUtf8)
            }
        }

        val locusCameraDp = mutableMapOf<String, Float>()
        for (locus in snapshot.loci) {
            val st = locusMainScrolls[locus.id]
            if (st != null && st.maxValue != Int.MAX_VALUE) {
                locusCameraDp[locus.id.toString()] =
                    (st.value.toFloat() / safeDensity).coerceAtLeast(0f)
            }
        }

        return CoreCommand.SaveWorkspaceState(
            panelScrolls = panelScrolls,
            locusCameraDp = locusCameraDp,
            editorCursors = editorCursors,
        )
    }

    fun prune(livePanelIds: Set<Long>, liveLocusIds: Set<Long>) {
        bodyScrolls.keys.retainAll(livePanelIds)
        listScrolls.keys.retainAll { it.first in livePanelIds }
        listLastCursorIndices.keys.retainAll { it.first in livePanelIds }
        listLastFilterFocused.keys.retainAll { it.first in livePanelIds }
        locusMainScrolls.keys.retainAll(liveLocusIds)
        locusLastCameraKeys.keys.retainAll(liveLocusIds)
        inputValues.keys.retainAll { it.first in livePanelIds }
        editorRestoredEpochs.keys.retainAll(livePanelIds)
        if (activeInput != null && activeInput?.first !in livePanelIds) {
            activeInput = null
        }
    }
}

internal val LocalPanelScrollStore = compositionLocalOf { PanelScrollStore() }

/**
 * Unified Live Workspace Stage for a single Locus on Galaxy Fold 8.
 * Reused at 1:1 on the active canvas AND GPU-scaled continuously inside Overview & MRU Quick-Switcher!
 */
@Composable
fun LocusLiveStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    fold: FoldGeometry,
    interactive: Boolean,
    store: CoreStore,
    onInnerScrollColsChanged: ((Long, Float) -> Unit)? = null,
    modifier: Modifier = Modifier,
) {
    // Folding from Inner (2×4u) shut to Cover (1×4u) exits Fullscreen immediately so core
    // switches `effective_panel_width_units` back to 4u (3 SQL Grid columns instead of 6).
    LaunchedEffect(interactive, fold.isCover, snapshot.fullscreenPanelId) {
        if (interactive && fold.isCover && snapshot.fullscreenPanelId != null) {
            store.exitFullscreen()
        }
    }

    // Non-destructive Fullscreen (Solo Maximize) mode on Fold Inner: render ONLY the fullscreen panel
    // across 100% of the stage (8u) with a crisp 2dp dark-ink border & 6dp inset.
    val fsId = if (interactive && !fold.isCover) snapshot.fullscreenPanelId else null
    val fsPanel = if (fsId != null) snapshot.panel(fsId) else null
    if (fsPanel != null) {
        Box(
            modifier = modifier
                .fillMaxSize()
                .background(SuperappColors.Canvas)
                .padding(6.dp),
        ) {
            PanelCard(
                panel = fsPanel,
                isFocused = true,
                isPreview = false,
                isCoverMode = false,
                inSidebar = false,
                interactive = true,
                store = store,
                isFullscreen = true,
                modifier = Modifier.fillMaxSize(),
            )
        }
        return
    }

    // On Inner (2×4u) the user can keep focus in Main while Sidebar sits open beside it;
    // when folding to Cover (1×4u) the Sidebar becomes a full-width foreground sheet,
    // so sync focus to Sidebar to keep bottom-bar actions aligned with what is on screen.
    LaunchedEffect(interactive, fold.isCover, locus.id, locus.sidebarOpen, snapshot.fullscreenPanelId) {
        if (interactive && fold.isCover && snapshot.fullscreenPanelId == null && locus.sidebarOpen && !locus.focusInSidebar) {
            store.focusSidebarRegion()
        }
    }

    if (fold.isCover) {
        CoverLocusStage(
            snapshot = snapshot,
            locus = locus,
            interactive = interactive,
            store = store,
            modifier = modifier,
        )
    } else {
        InnerLocusStage(
            snapshot = snapshot,
            locus = locus,
            hingeGap = fold.hingeGapDp,
            interactive = interactive,
            store = store,
            onInnerScrollColsChanged = onInnerScrollColsChanged,
            modifier = modifier,
        )
    }
}
