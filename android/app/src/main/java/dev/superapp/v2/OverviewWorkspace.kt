/**
 * Unified continuous GPU zoom-out/zoom-in Overview (`UnifiedContinuousWorkspace`).
 *
 * Renders each Locus in one animated hardware-clipped frame (`layout` + `placeWithLayer`
 * + matching `drawWithContent` border) with constant native child constraints so zoom
 * runs with zero recompositions/relayouts per frame. Supports 1-tap tile `×` close and
 * 120Hz hold-and-drag onto Main, right-edge Sidebar (`sb`), `+ New Locus`, or bottom `× Close`.
 */
package dev.superapp.v2

import android.os.SystemClock
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import kotlin.math.roundToInt

private data class OverviewDragSession(
    val panelId: Long,
    val title: String,
    val descendantCount: Int,
    val startX: Float,
    val startY: Float,
    val pointerX: Float,
    val pointerY: Float,
    val movedEnough: Boolean = false,
    val hoverTarget: OverviewDropTarget? = null,
)

/**
 * TRUE Continuous Live-Panel Spatial Workspace (1:1 Stage <-> Smooth GPU Zoom Overview):
 * - ZERO blur effects, ZERO crossfade, ZERO modal sheets for moving panels!
 * - Tapping a Locus tile zooms smoothly straight into that exact Locus.
 * - Holding directly on any panel inside a tile lifts it into direct 120Hz touch drag-and-drop
 *   onto any Locus's Main stage, right-edge Sidebar (`sb`) strip, `+ New Locus`, or `× Close`!
 */
@Composable
fun UnifiedContinuousWorkspace(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    stageWidth: Dp,
    stageHeight: Dp,
    overviewT: State<Float>,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current

    val grid = remember(snapshot.loci.size, stageWidth, stageHeight, fold.isCover) {
        computeOverviewGridMetrics(
            locusCount = snapshot.loci.size,
            stageW = stageWidth.value,
            stageH = stageHeight.value,
            isCover = fold.isCover,
        )
    }

    val isZoomed by remember { derivedStateOf { overviewT.value > 0.002f } }
    val overviewInteractive by remember { derivedStateOf { overviewT.value > 0.35f } }

    var overviewScrollPx by remember { mutableFloatStateOf(0f) }
    var activeDrag by remember { mutableStateOf<OverviewDragSession?>(null) }
    var lastDragEndMs by remember { mutableLongStateOf(0L) }
    // Plain non-state map updated from InnerLocusStage snapshotFlow (0 recompositions/frame).
    val liveInnerScrollCols = remember { mutableMapOf<Long, Float>() }

    val maxScrollPx = with(density) { grid.maxScroll.dp.toPx() }
    LaunchedEffect(snapshot.overviewOpen) {
        if (!snapshot.overviewOpen) {
            activeDrag = null
        }
    }
    LaunchedEffect(isZoomed, maxScrollPx) {
        if (!isZoomed) {
            overviewScrollPx = 0f
        } else {
            overviewScrollPx = overviewScrollPx.coerceIn(0f, maxScrollPx)
        }
    }

    val stageWPx = with(density) { stageWidth.toPx() }
    val stageHPx = with(density) { stageHeight.toPx() }
    val gapPx = with(density) { grid.gap.dp.toPx() }
    val originXPx = with(density) { grid.originX.dp.toPx() }
    val originYPx = with(density) { grid.originY.dp.toPx() }
    val tileWPx = with(density) { grid.tileW.dp.toPx() }
    val tileHPx = with(density) { grid.tileH.dp.toPx() }
    val closeHalfWPx = with(density) { 120.dp.toPx() }
    val closeBottomOffsetPx = with(density) { 78.dp.toPx() }
    val dragActivateSlopPx = with(density) { 12.dp.toPx() }

    val latestSnapshot by rememberUpdatedState(snapshot)
    val latestIsCover by rememberUpdatedState(fold.isCover)
    val latestGrid by rememberUpdatedState(grid)
    val latestScrollPx by rememberUpdatedState(overviewScrollPx)
    val latestStageWPx by rememberUpdatedState(stageWPx)
    val latestStageHPx by rememberUpdatedState(stageHPx)
    val latestOriginXPx by rememberUpdatedState(originXPx)
    val latestOriginYPx by rememberUpdatedState(originYPx)
    val latestTileWPx by rememberUpdatedState(tileWPx)
    val latestTileHPx by rememberUpdatedState(tileHPx)
    val latestGapPx by rememberUpdatedState(gapPx)
    val latestCloseHalfWPx by rememberUpdatedState(closeHalfWPx)
    val latestCloseBottomOffsetPx by rememberUpdatedState(closeBottomOffsetPx)

    val activeIdx = snapshot.activeLocus.coerceIn(0, (snapshot.loci.size - 1).coerceAtLeast(0))
    val activeCol = activeIdx % grid.cols
    val activeRow = activeIdx / grid.cols
    val activeTargetXPx = originXPx + activeCol * (tileWPx + gapPx)
    val activeTargetYPx = originYPx + activeRow * (tileHPx + gapPx)
    val latestActiveCol by rememberUpdatedState(activeCol)
    val latestActiveRow by rememberUpdatedState(activeRow)
    val latestActiveTargetXPx by rememberUpdatedState(activeTargetXPx)
    val latestActiveTargetYPx by rememberUpdatedState(activeTargetYPx)

    fun hitTestDropTarget(canvasX: Float, canvasY: Float): OverviewDropTarget? =
        hitTestOverviewDropTarget(
            canvasX = canvasX,
            canvasY = canvasY,
            stageWPx = latestStageWPx,
            stageHPx = latestStageHPx,
            closeHalfWPx = latestCloseHalfWPx,
            closeBottomOffsetPx = latestCloseBottomOffsetPx,
            loci = latestSnapshot.loci,
            cols = latestGrid.cols,
            originXPx = latestOriginXPx,
            originYPx = latestOriginYPx,
            tileWPx = latestTileWPx,
            tileHPx = latestTileHPx,
            gapPx = latestGapPx,
            scrollPx = latestScrollPx,
        )

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas)
            .clip(RoundedCornerShape(0.dp))
            .then(
                if (overviewInteractive && activeDrag == null && maxScrollPx > 1f) {
                    Modifier.pointerInput(maxScrollPx) {
                        detectVerticalDragGestures { _, dragAmount ->
                            overviewScrollPx = (overviewScrollPx - dragAmount).coerceIn(0f, maxScrollPx)
                        }
                    }
                } else {
                    Modifier
                }
            ),
    ) {
        // Subtle Overview header painted strictly above scrolled tiles (`zIndex(5f)`)
        if (isZoomed) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .zIndex(5f)
                    .graphicsLayer {
                        val headerAlpha = ((overviewT.value - 0.52f) / 0.48f).coerceIn(0f, 1f)
                        alpha = headerAlpha
                        translationY = -8.dp.toPx() * (1f - headerAlpha)
                    }
                    .background(SuperappColors.Canvas.copy(alpha = 0.92f))
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = if (activeDrag != null) {
                        "DROP ON MAIN · SIDEBAR · + NEW LOCUS · × CLOSE"
                    } else {
                        "OVERVIEW · ${snapshot.loci.size} LOCI"
                    },
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = 1.sp,
                    color = if (activeDrag != null) SuperappColors.Ink else SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (activeDrag == null) {
                    Text(
                        text = "Hold & drag panel",
                        fontSize = 11.sp,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                    )
                }
            }
        }

        val dragging = activeDrag
        val fullWInt = stageWPx.roundToInt().coerceAtLeast(1)
        val fullHInt = stageHPx.roundToInt().coerceAtLeast(1)
        val maxPillWidth = (grid.tileW.dp - 16.dp).coerceAtLeast(96.dp)

        // 1. Unified Pixel-Locked Continuous GPU-Scaled Locus Frames
        for (locus in snapshot.loci) {
            val isActive = locus.index == activeIdx
            if (!isActive && !isZoomed) continue

            val col = locus.index % grid.cols
            val row = locus.index / grid.cols
            val meta = if (locus.sidebarCount > 0) {
                "${locus.mainPanelIds.size}p·${locus.sidebarCount}sb"
            } else {
                "${locus.mainPanelIds.size}p"
            }
            val mainHovered = dragging?.hoverTarget == OverviewDropTarget.LocusMain(locus.id)
            val sbHovered = dragging?.hoverTarget == OverviewDropTarget.LocusSidebar(locus.id)
            val borderColor = if (mainHovered || sbHovered || isActive) {
                SuperappColors.BorderFocused
            } else {
                SuperappColors.Border
            }
            val borderWidthDp = if (mainHovered || sbHovered || isActive) 1.5.dp else 1.dp

            key(locus.id) {
                Box(
                    modifier = Modifier
                        .zIndex(if (isActive) 1f else 0f)
                        .layout { measurable, _ ->
                            val t = overviewT.value.coerceIn(0f, 1f)
                            val scale = 1f + (grid.targetScale - 1f) * t
                            val wPx = (stageWPx * scale).roundToInt().coerceAtLeast(1)
                            val hPx = (stageHPx * scale).roundToInt().coerceAtLeast(1)
                            val placeable = measurable.measure(Constraints.fixed(wPx, hPx))
                            layout(wPx, hPx) {
                                val gapNow = gapPx * t
                                val strideX = stageWPx * scale + gapNow
                                val strideY = stageHPx * scale + gapNow
                                val ax = activeTargetXPx * t
                                val ay = activeTargetYPx * t
                                val tx = ax + (col - activeCol) * strideX
                                val ty = ay + (row - activeRow) * strideY - overviewScrollPx * t
                                placeable.placeWithLayer(0, 0) {
                                    translationX = tx
                                    translationY = ty
                                    val rPx = 12.dp.toPx() * t
                                    clip = rPx > 0.5f
                                    shape = if (rPx > 0.5f) RoundedCornerShape(rPx) else RectangleShape
                                }
                            }
                        }
                        .drawWithContent {
                            drawContent()
                            val t = overviewT.value.coerceIn(0f, 1f)
                            val borderAlpha = ((t - 0.04f) / 0.30f).coerceIn(0f, 1f)
                            if (borderAlpha > 0.005f) {
                                val rPx = 12.dp.toPx() * t
                                val strokePx = borderWidthDp.toPx()
                                val half = strokePx / 2f
                                val r = (rPx - half).coerceAtLeast(0f)
                                drawRoundRect(
                                    color = borderColor.copy(alpha = borderAlpha),
                                    topLeft = Offset(half, half),
                                    size = Size(
                                        (size.width - strokePx).coerceAtLeast(0f),
                                        (size.height - strokePx).coerceAtLeast(0f),
                                    ),
                                    cornerRadius = CornerRadius(r, r),
                                    style = Stroke(width = strokePx),
                                )
                            }
                        },
                ) {
                    // Child A: Live Locus Stage — measured with CONSTANT native Constraints.fixed(fullW, fullH)
                    Box(
                        modifier = Modifier.layout { measurable, constraints ->
                            val placeable = measurable.measure(Constraints.fixed(fullWInt, fullHInt))
                            val targetW = constraints.maxWidth
                            val targetH = constraints.maxHeight
                            layout(targetW, targetH) {
                                placeable.placeWithLayer(0, 0) {
                                    scaleX = targetW.toFloat() / fullWInt.toFloat()
                                    scaleY = targetH.toFloat() / fullHInt.toFloat()
                                    transformOrigin = TransformOrigin(0f, 0f)
                                    if (!isActive) {
                                        compositingStrategy = CompositingStrategy.Offscreen
                                    }
                                }
                            }
                        },
                    ) {
                        LocusLiveStage(
                            snapshot = snapshot,
                            locus = locus,
                            fold = fold,
                            interactive = isActive,
                            store = store,
                            onInnerScrollColsChanged = if (isActive) {
                                { lid, cols -> liveInnerScrollCols[lid] = cols }
                            } else {
                                null
                            },
                            modifier = Modifier.fillMaxSize(),
                        )
                    }

                    // Child B: Overview tap-to-zoom-in & direct hold-and-drag touch layer
                    // Keyed solely on `locus.id` so scrolling or zoom animation never cancels an active drag!
                    if (overviewInteractive) {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .clickable {
                                    if (activeDrag == null && SystemClock.uptimeMillis() - lastDragEndMs > 180L) {
                                        store.switchLocusIndex(locus.index)
                                    }
                                }
                                .pointerInput(locus.id) {
                                    detectDragGesturesAfterLongPress(
                                        onDragStart = { localOffset ->
                                            val snap = latestSnapshot
                                            val currentLocus = snap.loci
                                                .firstOrNull { it.id == locus.id }
                                                ?: return@detectDragGesturesAfterLongPress
                                            val g = latestGrid
                                            val t = overviewT.value.coerceIn(0f, 1f)
                                            val scale = 1f + (g.targetScale - 1f) * t
                                            val liveTileW = latestStageWPx * scale
                                            val liveGap = latestGapPx * t
                                            val strideX = liveTileW + liveGap
                                            val strideY = latestStageHPx * scale + liveGap
                                            val lCol = currentLocus.index % g.cols
                                            val lRow = currentLocus.index / g.cols
                                            val liveLeft = latestActiveTargetXPx * t + (lCol - latestActiveCol) * strideX
                                            val liveTop = latestActiveTargetYPx * t + (lRow - latestActiveRow) * strideY - latestScrollPx * t

                                            val liveCols = if (currentLocus.index == snap.activeLocus) {
                                                liveInnerScrollCols[currentLocus.id]
                                            } else {
                                                null
                                            }
                                            val picked = resolvePanelAtTileTouch(
                                                locus = currentLocus,
                                                isCover = latestIsCover,
                                                localX = localOffset.x,
                                                tileWPx = liveTileW,
                                                liveMainScrollCols = liveCols,
                                            ) ?: return@detectDragGesturesAfterLongPress
                                            val (pid, descCount) = picked
                                            val pv = snap.panel(pid)
                                            val px = liveLeft + localOffset.x
                                            val py = liveTop + localOffset.y
                                            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                            activeDrag = OverviewDragSession(
                                                panelId = pid,
                                                title = pv?.title ?: "Panel",
                                                descendantCount = descCount,
                                                startX = px,
                                                startY = py,
                                                pointerX = px,
                                                pointerY = py,
                                                movedEnough = false,
                                                hoverTarget = null,
                                            )
                                        },
                                        onDrag = { change, dragAmount ->
                                            change.consume()
                                            val cur = activeDrag ?: return@detectDragGesturesAfterLongPress
                                            val nx = cur.pointerX + dragAmount.x
                                            val ny = cur.pointerY + dragAmount.y
                                            val dx = nx - cur.startX
                                            val dy = ny - cur.startY
                                            val moved = cur.movedEnough || (dx * dx + dy * dy >= dragActivateSlopPx * dragActivateSlopPx)
                                            val nextTarget = if (moved) hitTestDropTarget(nx, ny) else null
                                            if (nextTarget != cur.hoverTarget && nextTarget != null) {
                                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                            }
                                            activeDrag = cur.copy(
                                                pointerX = nx,
                                                pointerY = ny,
                                                movedEnough = moved,
                                                hoverTarget = nextTarget,
                                            )
                                        },
                                        onDragEnd = {
                                            val cur = activeDrag
                                            activeDrag = null
                                            lastDragEndMs = SystemClock.uptimeMillis()
                                            if (cur != null) {
                                                when (val target = cur.hoverTarget) {
                                                    is OverviewDropTarget.LocusMain ->
                                                        store.relocatePanel(cur.panelId, "LocusMain", target.locusId)
                                                    is OverviewDropTarget.LocusSidebar ->
                                                        store.relocatePanel(cur.panelId, "LocusSidebar", target.locusId)
                                                    OverviewDropTarget.NewLocus ->
                                                        store.relocatePanel(cur.panelId, "NewLocus", null)
                                                    OverviewDropTarget.ClosePanel ->
                                                        store.closePanel(cur.panelId)
                                                    null -> Unit
                                                }
                                            }
                                        },
                                        onDragCancel = {
                                            activeDrag = null
                                            lastDragEndMs = SystemClock.uptimeMillis()
                                        },
                                    )
                                },
                        )
                    }

                    // Child C: Live Main & Right-Edge Sidebar (`sb`) drop zones revealed during drag
                    if (dragging != null) {
                        Row(modifier = Modifier.fillMaxSize()) {
                            Box(
                                modifier = Modifier
                                    .weight(0.68f)
                                    .fillMaxHeight()
                                    .background(
                                        if (mainHovered) SuperappColors.Ink.copy(alpha = 0.14f) else Color.Transparent
                                    ),
                                contentAlignment = Alignment.Center,
                            ) {
                                if (mainHovered) {
                                    Box(
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(8.dp))
                                            .background(SuperappColors.Ink)
                                            .padding(horizontal = 10.dp, vertical = 5.dp),
                                    ) {
                                        Text(
                                            text = "→ Main",
                                            fontFamily = SuperappColors.Mono,
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            color = SuperappColors.InkInverse,
                                        )
                                    }
                                }
                            }
                            Box(
                                modifier = Modifier
                                    .weight(0.32f)
                                    .fillMaxHeight()
                                    .background(
                                        if (sbHovered) SuperappColors.Ink else SuperappColors.Ink.copy(alpha = 0.08f)
                                    )
                                    .border(
                                        width = 1.dp,
                                        color = if (sbHovered) SuperappColors.Ink else SuperappColors.Border,
                                    ),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = if (sbHovered) "→ sb" else "sb",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = if (sbHovered) SuperappColors.InkInverse else SuperappColors.InkSecondary,
                                )
                            }
                        }
                    }

                    // Child D: Crisp 1:1 Frosted Title Pill + quiet `×` close badge
                    if (isZoomed) {
                        OverviewLocusTitlePill(
                            index = locus.index,
                            title = locus.mainTitle,
                            meta = meta,
                            isActive = isActive,
                            maxPillWidth = maxPillWidth,
                            overviewT = overviewT,
                            modifier = Modifier
                                .align(Alignment.BottomStart)
                                .padding(8.dp),
                        )

                        if (dragging == null) {
                            val closeTargetId = if (locus.focusInSidebar && locus.sidebarInfo != null) {
                                locus.sidebarInfo.activePanel
                            } else {
                                locus.mainPanelIds.getOrNull(locus.mainFocusedIndex)
                                    ?: locus.mainPanelIds.lastOrNull()
                                    ?: locus.sidebarInfo?.activePanel
                            }
                            if (closeTargetId != null) {
                                Box(
                                    modifier = Modifier
                                        .align(Alignment.TopEnd)
                                        .padding(8.dp)
                                        .graphicsLayer {
                                            alpha = ((overviewT.value - 0.18f) / 0.42f).coerceIn(0f, 1f)
                                        }
                                        .size(28.dp)
                                        .shadow(3.dp, CircleShape)
                                        .clip(CircleShape)
                                        .background(SuperappColors.PillTranslucentLight)
                                        .border(1.dp, SuperappColors.Border, CircleShape)
                                        .then(
                                            if (overviewInteractive) {
                                                Modifier.clickable {
                                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                                    store.closePanel(closeTargetId)
                                                }
                                            } else {
                                                Modifier
                                            }
                                        ),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = "×",
                                        fontSize = 15.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = SuperappColors.InkSecondary,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. "+ New Locus" tile (animated with the exact same live frame size & corner radius!)
        if (isZoomed) {
            val newSlot = snapshot.loci.size
            val newCol = newSlot % grid.cols
            val newRow = newSlot / grid.cols
            val newHovered = dragging?.hoverTarget == OverviewDropTarget.NewLocus
            val newBorderColor = if (newHovered) SuperappColors.Ink else SuperappColors.Border
            val newBorderWidth = if (newHovered) 1.5.dp else 1.dp

            Box(
                modifier = Modifier
                    .layout { measurable, _ ->
                        val t = overviewT.value.coerceIn(0f, 1f)
                        val scale = 1f + (grid.targetScale - 1f) * t
                        val wPx = (stageWPx * scale).roundToInt().coerceAtLeast(1)
                        val hPx = (stageHPx * scale).roundToInt().coerceAtLeast(1)
                        val placeable = measurable.measure(Constraints.fixed(wPx, hPx))
                        layout(wPx, hPx) {
                            val gapNow = gapPx * t
                            val strideX = stageWPx * scale + gapNow
                            val strideY = stageHPx * scale + gapNow
                            val ax = activeTargetXPx * t
                            val ay = activeTargetYPx * t
                            val tx = ax + (newCol - activeCol) * strideX
                            val ty = ay + (newRow - activeRow) * strideY - overviewScrollPx * t
                            placeable.placeWithLayer(0, 0) {
                                translationX = tx
                                translationY = ty
                                alpha = ((t - 0.15f) / 0.55f).coerceIn(0f, 1f)
                                val rPx = 12.dp.toPx() * t
                                clip = rPx > 0.5f
                                shape = if (rPx > 0.5f) RoundedCornerShape(rPx) else RectangleShape
                            }
                        }
                    }
                    .background(if (newHovered) SuperappColors.Ink else SuperappColors.InsetBg)
                    .drawWithContent {
                        drawContent()
                        val t = overviewT.value.coerceIn(0f, 1f)
                        val rPx = 12.dp.toPx() * t
                        val strokePx = newBorderWidth.toPx()
                        val half = strokePx / 2f
                        val r = (rPx - half).coerceAtLeast(0f)
                        drawRoundRect(
                            color = newBorderColor,
                            topLeft = Offset(half, half),
                            size = Size(
                                (size.width - strokePx).coerceAtLeast(0f),
                                (size.height - strokePx).coerceAtLeast(0f),
                            ),
                            cornerRadius = CornerRadius(r, r),
                            style = Stroke(width = strokePx),
                        )
                    }
                    .then(
                        if (overviewInteractive && activeDrag == null) {
                            Modifier.clickable { store.setOverlay("Launcher") }
                        } else {
                            Modifier
                        }
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = "+",
                        fontSize = 26.sp,
                        fontWeight = FontWeight.Light,
                        color = if (newHovered) SuperappColors.InkInverse else SuperappColors.InkSecondary,
                    )
                    Text(
                        text = if (newHovered) "Drop → New Locus" else "New Locus",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 11.sp,
                        fontWeight = if (newHovered) FontWeight.SemiBold else FontWeight.Normal,
                        color = if (newHovered) SuperappColors.InkInverse else SuperappColors.InkMuted,
                    )
                }
            }
        }

        // 3. Bottom-Center Drag-to-Close Drop Dock (appears smoothly whenever lifting a panel!)
        val drag = activeDrag
        if (drag != null) {
            val closeHovered = drag.hoverTarget == OverviewDropTarget.ClosePanel
            val closeShape = RoundedCornerShape(14.dp)
            val suffix = if (drag.descendantCount > 0) " (+${drag.descendantCount})" else ""
            Row(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 14.dp)
                    .zIndex(9f)
                    .height(46.dp)
                    .shadow(8.dp, closeShape)
                    .clip(closeShape)
                    .background(if (closeHovered) SuperappColors.Alert else SuperappColors.PillTranslucentLight)
                    .border(
                        width = if (closeHovered) 2.dp else 1.5.dp,
                        color = if (closeHovered) SuperappColors.Alert else SuperappColors.Alert.copy(alpha = 0.55f),
                        shape = closeShape,
                    )
                    .padding(horizontal = 20.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "×",
                    fontSize = 18.sp,
                    fontWeight = FontWeight.Medium,
                    color = if (closeHovered) SuperappColors.InkInverse else SuperappColors.Alert,
                )
                Text(
                    text = if (closeHovered) "Release to Close$suffix" else "Drop here to Close$suffix",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = if (closeHovered) SuperappColors.InkInverse else SuperappColors.Alert,
                )
            }

            // 4. Floating dragged panel card lifted directly above your finger (no eyebrow per DESIGN.md §4.3)
            val cardW = 196.dp
            val cardWPx = with(density) { cardW.toPx() }
            val liftYPx = with(density) { 64.dp.toPx() }
            val padPx = with(density) { 8.dp.toPx() }
            val cardHPx = with(density) { 60.dp.toPx() }
            val dragShape = RoundedCornerShape(12.dp)
            val subHint = if (drag.descendantCount > 0) {
                "+${drag.descendantCount} child · detach subtree"
            } else {
                "detach panel"
            }

            Column(
                modifier = Modifier
                    .zIndex(10f)
                    .offset {
                        val clampedX = (drag.pointerX - cardWPx / 2f)
                            .coerceIn(padPx, (stageWPx - cardWPx - padPx).coerceAtLeast(padPx))
                        val clampedY = (drag.pointerY - liftYPx)
                            .coerceIn(padPx, (stageHPx - cardHPx - padPx).coerceAtLeast(padPx))
                        IntOffset(clampedX.roundToInt(), clampedY.roundToInt())
                    }
                    .width(cardW)
                    .shadow(12.dp, dragShape)
                    .clip(dragShape)
                    .background(SuperappColors.Surface)
                    .border(2.dp, if (closeHovered) SuperappColors.Alert else SuperappColors.Ink, dragShape)
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = drag.title,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (drag.descendantCount > 0) {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(5.dp))
                                .background(SuperappColors.Ink)
                                .padding(horizontal = 5.dp, vertical = 1.dp),
                        ) {
                            Text(
                                text = "+${drag.descendantCount}",
                                fontFamily = SuperappColors.Mono,
                                fontSize = 9.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = SuperappColors.InkInverse,
                            )
                        }
                    }
                }
                Text(
                    text = if (closeHovered) "release to close" else subHint,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.sp,
                    color = if (closeHovered) SuperappColors.Alert else SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/**
 * Crisp 1:1 Desktop-grade monochrome frosted title pill anchored inside each live Locus frame.
 * Constant `maxPillWidth` guarantees zero text re-wrapping or ellipsis jitter during zoom.
 */
@Composable
private fun OverviewLocusTitlePill(
    index: Int,
    title: String,
    meta: String,
    isActive: Boolean,
    maxPillWidth: Dp,
    overviewT: State<Float>,
    modifier: Modifier = Modifier,
) {
    val pillShape = RoundedCornerShape(8.dp)
    Row(
        modifier = modifier
            .widthIn(max = maxPillWidth)
            .graphicsLayer {
                alpha = ((overviewT.value - 0.18f) / 0.42f).coerceIn(0f, 1f)
            }
            .shadow(3.dp, pillShape)
            .clip(pillShape)
            .background(SuperappColors.PillTranslucentLight)
            .border(
                width = 1.dp,
                color = if (isActive) SuperappColors.BorderFocused else SuperappColors.Border,
                shape = pillShape,
            )
            .padding(horizontal = 8.dp, vertical = 5.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(4.dp))
                .background(if (isActive) SuperappColors.Ink else SuperappColors.TagBg)
                .padding(horizontal = 5.dp, vertical = 1.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = "${index + 1}",
                fontFamily = SuperappColors.Mono,
                fontSize = 9.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (isActive) SuperappColors.InkInverse else SuperappColors.InkSecondary,
            )
        }
        Text(
            text = title,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = SuperappColors.Ink,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        Text(
            text = meta,
            fontFamily = SuperappColors.Mono,
            fontSize = 9.5.sp,
            color = SuperappColors.InkMuted,
        )
    }
}
