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
import androidx.compose.ui.unit.dp

/**
 * Hoisted per-panel and per-Locus scroll state registry so entering/exiting Fullscreen
 * (or moving panels across stages) preserves exact vertical, list, and horizontal pan positions.
 */
internal class PanelScrollStore {
    private val bodyScrolls = mutableMapOf<Long, ScrollState>()
    private val listScrolls = mutableMapOf<Long, LazyListState>()
    private val listLastCursorIndices = mutableMapOf<Long, Int>()
    private val listLastFilterFocused = mutableMapOf<Long, Boolean>()
    private val locusMainScrolls = mutableMapOf<Long, ScrollState>()
    private val locusLastCameraKeys = mutableMapOf<Long, Any>()

    fun bodyScrollFor(panelId: Long): ScrollState =
        bodyScrolls.getOrPut(panelId) { ScrollState(initial = 0) }

    fun listScrollFor(panelId: Long): LazyListState =
        listScrolls.getOrPut(panelId) { LazyListState() }

    fun locusMainScrollFor(locusId: Long, initialPx: Int): ScrollState =
        locusMainScrolls.getOrPut(locusId) { ScrollState(initial = initialPx) }

    /**
     * Returns `true` only when `cursorIndex` genuinely changed for `panelId`, preventing
     * fullscreen remounts from scrolling back to the cursor over a user's manual scroll offset.
     */
    fun consumeListCursorChange(panelId: Long, cursorIndex: Int): Boolean {
        val prev = listLastCursorIndices[panelId]
        if (prev == cursorIndex) return false
        listLastCursorIndices[panelId] = cursorIndex
        return true
    }

    /**
     * Returns `true` only when `filterActive` transitioned for `panelId`, preventing fullscreen
     * remounts while a filter is focused from snapping scroll back to row 0.
     */
    fun consumeListFilterFocusChange(panelId: Long, filterActive: Boolean): Boolean {
        val prev = listLastFilterFocused[panelId]
        if (prev == filterActive) return false
        listLastFilterFocused[panelId] = filterActive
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

    fun prune(livePanelIds: Set<Long>, liveLocusIds: Set<Long>) {
        bodyScrolls.keys.retainAll(livePanelIds)
        listScrolls.keys.retainAll(livePanelIds)
        listLastCursorIndices.keys.retainAll(livePanelIds)
        listLastFilterFocused.keys.retainAll(livePanelIds)
        locusMainScrolls.keys.retainAll(liveLocusIds)
        locusLastCameraKeys.keys.retainAll(liveLocusIds)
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
