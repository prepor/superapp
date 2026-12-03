/**
 * Pure Kotlin Overview 2D grid geometry, touch-to-panel resolution, and drag-and-drop
 * target hit-testing. Kept completely free of Compose UI runtime so JVM unit tests
 * verify aspect ratios, scrolling bounds, and drop zones directly.
 */
package dev.superapp.v2

data class OverviewGridMetrics(
    val cols: Int,
    val rows: Int,
    val tileW: Float,
    val tileH: Float,
    val targetScale: Float,
    val gap: Float,
    val originX: Float,
    val originY: Float,
    val maxScroll: Float,
)

sealed interface OverviewDropTarget {
    data class LocusMain(val locusId: Long) : OverviewDropTarget
    data class LocusSidebar(val locusId: Long) : OverviewDropTarget
    data object NewLocus : OverviewDropTarget
    data object ClosePanel : OverviewDropTarget
}

/**
 * Computes an aspect-preserving Overview grid in logical dp units for `locusCount` Loci
 * plus the trailing `+ New Locus` drop tile.
 */
fun computeOverviewGridMetrics(
    locusCount: Int,
    stageW: Float,
    stageH: Float,
    isCover: Boolean,
): OverviewGridMetrics {
    val safeLoci = locusCount.coerceAtLeast(1)
    val slotCount = safeLoci + 1 // Loci + "+ New Locus" tile
    val cols = when {
        isCover -> 2
        slotCount >= 5 -> 3
        else -> 2
    }
    val rows = (slotCount + cols - 1) / cols
    val padX = 14f
    val padTop = 42f
    val padBottom = 14f
    val gap = 12f

    val safeW = if (stageW.isFinite()) stageW.coerceAtLeast(1f) else 360f
    val safeH = if (stageH.isFinite()) stageH.coerceAtLeast(1f) else 640f
    val availW = (safeW - padX * 2f - gap * (cols - 1)).coerceAtLeast(160f)
    val availH = (safeH - padTop - padBottom - gap * (rows - 1)).coerceAtLeast(160f)

    val scaleByW = (availW / cols) / safeW
    val scaleByH = if (rows <= 3) (availH / rows) / safeH else Float.MAX_VALUE
    val targetScale = minOf(scaleByW, scaleByH).coerceIn(0.24f, 0.48f)

    val tileW = safeW * targetScale
    val tileH = safeH * targetScale
    val gridW = tileW * cols + gap * (cols - 1)
    val gridH = tileH * rows + gap * (rows - 1)

    val originX = ((safeW - gridW) / 2f).coerceAtLeast(padX)
    val visibleGridH = (safeH - padTop - padBottom).coerceAtLeast(120f)
    val originY = if (gridH <= visibleGridH) {
        padTop + (visibleGridH - gridH) / 2f
    } else {
        padTop
    }
    val maxScroll = (gridH - visibleGridH).coerceAtLeast(0f)

    return OverviewGridMetrics(
        cols = cols,
        rows = rows,
        tileW = tileW,
        tileH = tileH,
        targetScale = targetScale,
        gap = gap,
        originX = originX,
        originY = originY,
        maxScroll = maxScroll,
    )
}

/**
 * Resolves the exact panel visually sitting under `(localX, tileWPx)` inside an Overview Locus tile,
 * honoring `liveMainScrollCols` (the live Inner `horizontalScroll` offset in column strides) when
 * provided so manually scrolled active Inner tiles pick the exact panel under the finger.
 * Returns `(panelId, descendantCount)`.
 */
fun resolvePanelAtTileTouch(
    locus: LocusDto,
    isCover: Boolean,
    localX: Float,
    tileWPx: Float,
    liveMainScrollCols: Float? = null,
): Pair<Long, Int>? {
    val sbOpen = locus.sidebarOpen && locus.sidebarInfo != null
    val mainIds = locus.mainPanelIds
    val safeTileW = tileWPx.coerceAtLeast(1f)

    if (isCover) {
        if (sbOpen) {
            val sb = locus.sidebarInfo
            val desc = (sb.depthLen - 1 - sb.depthIndex).coerceAtLeast(0)
            return sb.activePanel to desc
        }
        val idx = locus.mainFocusedIndex.coerceIn(0, (mainIds.size - 1).coerceAtLeast(0))
        val pid = mainIds.getOrNull(idx) ?: return null
        return pid to (mainIds.size - 1 - idx).coerceAtLeast(0)
    }

    // Inner screen (2×4u): left half = slot 0, right half = slot 1 (Sidebar if open, else 2nd Main panel)
    val rightHalf = localX >= safeTileW * 0.5f
    if (sbOpen) {
        if (rightHalf) {
            val sb = locus.sidebarInfo
            val desc = (sb.depthLen - 1 - sb.depthIndex).coerceAtLeast(0)
            return sb.activePanel to desc
        }
        if (mainIds.isEmpty()) {
            val sb = locus.sidebarInfo
            return sb.activePanel to (sb.depthLen - 1 - sb.depthIndex).coerceAtLeast(0)
        }
        val idx = if (liveMainScrollCols != null && liveMainScrollCols.isFinite()) {
            val leftFrac = (localX / (safeTileW * 0.5f)).coerceIn(0f, 0.999f)
            kotlin.math.floor(liveMainScrollCols + leftFrac).toInt().coerceIn(0, mainIds.lastIndex)
        } else {
            locus.mainFocusedIndex.coerceIn(0, mainIds.lastIndex)
        }
        return mainIds[idx] to (mainIds.size - 1 - idx).coerceAtLeast(0)
    }

    if (mainIds.isEmpty()) {
        val sb = locus.sidebarInfo ?: return null
        return sb.activePanel to (sb.depthLen - 1 - sb.depthIndex).coerceAtLeast(0)
    }
    if (mainIds.size == 1) {
        return mainIds[0] to 0
    }

    val chosenIdx = if (liveMainScrollCols != null && liveMainScrollCols.isFinite()) {
        val u = (localX / safeTileW).coerceIn(0f, 0.999f)
        kotlin.math.floor(liveMainScrollCols + u * 2f).toInt().coerceIn(0, mainIds.lastIndex)
    } else {
        val leading = when {
            locus.mainPreviewIndex != null && locus.mainPreviewIndex == locus.mainFocusedIndex + 1 ->
                locus.mainFocusedIndex
            else -> (locus.mainFocusedIndex - 1).coerceIn(0, (mainIds.size - 2).coerceAtLeast(0))
        }
        if (rightHalf && leading + 1 < mainIds.size) leading + 1 else leading
    }
    return mainIds[chosenIdx] to (mainIds.size - 1 - chosenIdx).coerceAtLeast(0)
}

/**
 * Pure hit-test for Overview drag-and-drop targets (in canvas pixel coordinates).
 * Bottom-center `ClosePanel` dock wins over tiles underneath it.
 */
fun hitTestOverviewDropTarget(
    canvasX: Float,
    canvasY: Float,
    stageWPx: Float,
    stageHPx: Float,
    closeHalfWPx: Float,
    closeBottomOffsetPx: Float,
    loci: List<LocusDto>,
    cols: Int,
    originXPx: Float,
    originYPx: Float,
    tileWPx: Float,
    tileHPx: Float,
    gapPx: Float,
    scrollPx: Float,
): OverviewDropTarget? {
    val closeTop = stageHPx - closeBottomOffsetPx
    val centerX = stageWPx * 0.5f
    if (canvasY >= closeTop && canvasX in (centerX - closeHalfWPx)..(centerX + closeHalfWPx)) {
        return OverviewDropTarget.ClosePanel
    }

    val safeCols = cols.coerceAtLeast(1)
    for (loc in loci) {
        val col = loc.index % safeCols
        val row = loc.index / safeCols
        val left = originXPx + col * (tileWPx + gapPx)
        val top = originYPx + row * (tileHPx + gapPx) - scrollPx
        if (canvasX in left..(left + tileWPx) && canvasY in top..(top + tileHPx)) {
            return if (canvasX >= left + tileWPx * 0.68f) {
                OverviewDropTarget.LocusSidebar(loc.id)
            } else {
                OverviewDropTarget.LocusMain(loc.id)
            }
        }
    }

    val newSlot = loci.size
    val nCol = newSlot % safeCols
    val nRow = newSlot / safeCols
    val nLeft = originXPx + nCol * (tileWPx + gapPx)
    val nTop = originYPx + nRow * (tileHPx + gapPx) - scrollPx
    if (canvasX in nLeft..(nLeft + tileWPx) && canvasY in nTop..(nTop + tileHPx)) {
        return OverviewDropTarget.NewLocus
    }
    return null
}
