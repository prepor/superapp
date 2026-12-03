/**
 * JVM unit tests for pure Overview 2D grid metrics, touch-to-panel resolution,
 * and drop-target hit-testing (including bottom-center Close dock priority).
 */
package dev.superapp.v2

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class OverviewGeometryTest {
    private fun sampleLocus(
        id: Long,
        index: Int,
        mainPanelIds: List<Long>,
        mainFocusedIndex: Int = 0,
        mainPreviewIndex: Int? = null,
        sidebarOpen: Boolean = false,
        sidebarActivePanel: Long? = null,
    ): LocusDto {
        val sbInfo = sidebarActivePanel?.let { pid ->
            SidebarViewInfoDto(
                activePanel = pid,
                activeHierarchyId = id * 100,
                isFocused = false,
                depthIndex = 0,
                depthLen = 2,
                tabs = listOf(
                    SidebarTabDto(
                        id = id * 100,
                        index = 0,
                        label = "Notes",
                        depth = 2,
                        isActive = true,
                        activePanelId = pid,
                        depthIndex = 0,
                    ),
                ),
            )
        }
        return LocusDto(
            id = id,
            index = index,
            mainTitle = "Locus $index",
            mainPanelIds = mainPanelIds,
            mainFocusedIndex = mainFocusedIndex,
            mainPreviewIndex = mainPreviewIndex,
            sidebarOpen = sidebarOpen,
            sidebarCount = if (sbInfo != null) 1 else 0,
            focusInSidebar = false,
            sidebarInfo = sbInfo,
        )
    }

    @Test
    fun gridPreservesAspectRatioAndScrollsWhenManyLoci() {
        val cover = computeOverviewGridMetrics(locusCount = 3, stageW = 390f, stageH = 800f, isCover = true)
        assertEquals(2, cover.cols)
        assertTrue(abs((cover.tileW / cover.tileH) - (390f / 800f)) < 1e-4f)
        assertTrue(cover.targetScale in 0.24f..0.48f)

        val inner = computeOverviewGridMetrics(locusCount = 5, stageW = 760f, stageH = 740f, isCover = false)
        assertEquals(3, inner.cols)
        assertTrue(abs((inner.tileW / inner.tileH) - (760f / 740f)) < 1e-4f)

        val many = computeOverviewGridMetrics(locusCount = 12, stageW = 390f, stageH = 700f, isCover = true)
        assertTrue("Expected positive scroll range for 12 loci on Cover", many.maxScroll > 0f)
    }

    @Test
    fun resolvePanelAtTileTouchRespectsCoverInnerAndSidebarHalves() {
        val innerPreview = sampleLocus(
            id = 1L,
            index = 0,
            mainPanelIds = listOf(10L, 11L, 12L),
            mainFocusedIndex = 0,
            mainPreviewIndex = 1,
            sidebarOpen = false,
        )
        assertEquals(10L to 2, resolvePanelAtTileTouch(innerPreview, isCover = false, localX = 20f, tileWPx = 200f))
        assertEquals(11L to 1, resolvePanelAtTileTouch(innerPreview, isCover = false, localX = 150f, tileWPx = 200f))

        val innerWithSidebar = sampleLocus(
            id = 2L,
            index = 1,
            mainPanelIds = listOf(20L, 21L),
            mainFocusedIndex = 0,
            sidebarOpen = true,
            sidebarActivePanel = 99L,
        )
        assertEquals(20L to 1, resolvePanelAtTileTouch(innerWithSidebar, isCover = false, localX = 40f, tileWPx = 200f))
        assertEquals(99L to 1, resolvePanelAtTileTouch(innerWithSidebar, isCover = false, localX = 160f, tileWPx = 200f))
        // On Cover with Sidebar open, the Sidebar sheet occupies the full tile.
        assertEquals(99L to 1, resolvePanelAtTileTouch(innerWithSidebar, isCover = true, localX = 20f, tileWPx = 200f))

        // Live manually-scrolled active Inner tile (focused=0, but scrolled to panels [2, 3])
        val scrolledInner = sampleLocus(
            id = 3L,
            index = 0,
            mainPanelIds = listOf(100L, 101L, 102L, 103L),
            mainFocusedIndex = 0,
            mainPreviewIndex = 1,
            sidebarOpen = false,
        )
        assertEquals(
            102L to 1,
            resolvePanelAtTileTouch(scrolledInner, isCover = false, localX = 40f, tileWPx = 200f, liveMainScrollCols = 2.0f),
        )
        assertEquals(
            103L to 0,
            resolvePanelAtTileTouch(scrolledInner, isCover = false, localX = 160f, tileWPx = 200f, liveMainScrollCols = 2.0f),
        )
        // Live scrolled Inner tile with Sidebar open (left half shows panel index 1)
        val scrolledWithSb = sampleLocus(
            id = 4L,
            index = 0,
            mainPanelIds = listOf(200L, 201L, 202L),
            mainFocusedIndex = 0,
            sidebarOpen = true,
            sidebarActivePanel = 300L,
        )
        assertEquals(
            201L to 1,
            resolvePanelAtTileTouch(scrolledWithSb, isCover = false, localX = 40f, tileWPx = 200f, liveMainScrollCols = 1.0f),
        )
        assertEquals(
            300L to 1,
            resolvePanelAtTileTouch(scrolledWithSb, isCover = false, localX = 160f, tileWPx = 200f, liveMainScrollCols = 1.0f),
        )
    }

    @Test
    fun hitTestDropTargetResolvesMainSidebarNewLocusAndClosePriority() {
        val loci = listOf(
            sampleLocus(id = 101L, index = 0, mainPanelIds = listOf(1L)),
            sampleLocus(id = 102L, index = 1, mainPanelIds = listOf(2L)),
        )
        val stageW = 800f
        val stageH = 700f
        val cols = 2
        val originX = 40f
        val originY = 60f
        val tileW = 300f
        val tileH = 260f
        val gap = 20f

        // Left 68% of Locus 0 -> LocusMain
        assertEquals(
            OverviewDropTarget.LocusMain(101L),
            hitTestOverviewDropTarget(
                canvasX = originX + 50f,
                canvasY = originY + 50f,
                stageWPx = stageW,
                stageHPx = stageH,
                closeHalfWPx = 120f,
                closeBottomOffsetPx = 78f,
                loci = loci,
                cols = cols,
                originXPx = originX,
                originYPx = originY,
                tileWPx = tileW,
                tileHPx = tileH,
                gapPx = gap,
                scrollPx = 0f,
            ),
        )
        // Right 32% of Locus 0 -> LocusSidebar
        assertEquals(
            OverviewDropTarget.LocusSidebar(101L),
            hitTestOverviewDropTarget(
                canvasX = originX + tileW * 0.80f,
                canvasY = originY + 50f,
                stageWPx = stageW,
                stageHPx = stageH,
                closeHalfWPx = 120f,
                closeBottomOffsetPx = 78f,
                loci = loci,
                cols = cols,
                originXPx = originX,
                originYPx = originY,
                tileWPx = tileW,
                tileHPx = tileH,
                gapPx = gap,
                scrollPx = 0f,
            ),
        )
        // Slot 2 (row 1, col 0) -> NewLocus
        assertEquals(
            OverviewDropTarget.NewLocus,
            hitTestOverviewDropTarget(
                canvasX = originX + 50f,
                canvasY = originY + tileH + gap + 50f,
                stageWPx = stageW,
                stageHPx = stageH,
                closeHalfWPx = 120f,
                closeBottomOffsetPx = 78f,
                loci = loci,
                cols = cols,
                originXPx = originX,
                originYPx = originY,
                tileWPx = tileW,
                tileHPx = tileH,
                gapPx = gap,
                scrollPx = 0f,
            ),
        )
        // Bottom-center Close dock wins over any tile behind it
        assertEquals(
            OverviewDropTarget.ClosePanel,
            hitTestOverviewDropTarget(
                canvasX = stageW * 0.5f,
                canvasY = stageH - 20f,
                stageWPx = stageW,
                stageHPx = stageH,
                closeHalfWPx = 120f,
                closeBottomOffsetPx = 78f,
                loci = loci,
                cols = cols,
                originXPx = originX,
                originYPx = originY,
                tileWPx = tileW,
                tileHPx = tileH,
                gapPx = gap,
                scrollPx = 0f,
            ),
        )
        // Empty margin -> null
        assertNull(
            hitTestOverviewDropTarget(
                canvasX = 5f,
                canvasY = 5f,
                stageWPx = stageW,
                stageHPx = stageH,
                closeHalfWPx = 120f,
                closeBottomOffsetPx = 78f,
                loci = loci,
                cols = cols,
                originXPx = originX,
                originYPx = originY,
                tileWPx = tileW,
                tileHPx = tileH,
                gapPx = gap,
                scrollPx = 0f,
            ),
        )
    }
}
