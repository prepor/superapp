/**
 * Live per-Locus spatial stage router for Galaxy Fold 8, reused both at 1:1 and
 * GPU-scaled inside Overview & MRU Quick-Switcher.
 *
 * Routes between Cover (`1 × 4u`) and Inner (`2 × 4u` hinge-straddling) stages, and
 * syncs Sidebar focus cleanly when folding from Inner to Cover with the Sidebar open.
 */
package dev.superapp.v2

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier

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
    // On Inner (2×4u) the user can keep focus in Main while Sidebar sits open beside it;
    // when folding to Cover (1×4u) the Sidebar becomes a full-width foreground sheet,
    // so sync focus to Sidebar to keep bottom-bar actions aligned with what is on screen.
    LaunchedEffect(interactive, fold.isCover, locus.id, locus.sidebarOpen) {
        if (interactive && fold.isCover && locus.sidebarOpen && !locus.focusInSidebar) {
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
