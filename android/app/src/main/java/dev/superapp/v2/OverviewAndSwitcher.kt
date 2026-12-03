package dev.superapp.v2

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt

private data class OverviewGridSpec(
    val cols: Int,
    val rows: Int,
    val tileW: Dp,
    val tileH: Dp,
    val targetScale: Float,
    val gap: Dp,
    val originX: Dp,
    val originY: Dp,
    val maxScrollDp: Dp,
)

private fun computeOverviewGridSpec(
    locusCount: Int,
    stageW: Dp,
    stageH: Dp,
    isCover: Boolean,
): OverviewGridSpec {
    val slotCount = locusCount + 1 // Loci + "+ New Locus" tile
    val cols = when {
        isCover -> 2
        slotCount >= 5 -> 3
        else -> 2
    }
    val rows = (slotCount + cols - 1) / cols
    val padX = 14.dp
    val padTop = 36.dp
    val padBottom = 14.dp
    val gap = 12.dp

    val availW = (stageW - padX * 2 - gap * (cols - 1)).coerceAtLeast(160.dp)
    val availH = (stageH - padTop - padBottom - gap * (rows - 1)).coerceAtLeast(160.dp)
    val safeW = stageW.coerceAtLeast(1.dp)
    val safeH = stageH.coerceAtLeast(1.dp)

    val scaleByW = (availW / cols) / safeW
    val scaleByH = if (rows <= 3) (availH / rows) / safeH else Float.MAX_VALUE
    val targetScale = minOf(scaleByW, scaleByH).coerceIn(0.24f, 0.48f)

    val tileW = safeW * targetScale
    val tileH = safeH * targetScale
    val gridW = tileW * cols + gap * (cols - 1)
    val gridH = tileH * rows + gap * (rows - 1)

    val originX = ((safeW - gridW) / 2f).coerceAtLeast(padX)
    val visibleGridH = (safeH - padTop - padBottom).coerceAtLeast(120.dp)
    val originY = if (gridH <= visibleGridH) {
        padTop + (visibleGridH - gridH) / 2f
    } else {
        padTop
    }
    val maxScrollDp = (gridH - visibleGridH).coerceAtLeast(0.dp)

    return OverviewGridSpec(
        cols = cols,
        rows = rows,
        tileW = tileW,
        tileH = tileH,
        targetScale = targetScale,
        gap = gap,
        originX = originX,
        originY = originY,
        maxScrollDp = maxScrollDp,
    )
}

/**
 * TRUE Continuous Live-Panel Spatial Workspace (1:1 Stage <-> Smooth GPU Zoom Overview):
 * Matches desktop's exact continuous 2D zoom-out / zoom-in geometry:
 * - ZERO blur effects, ZERO crossfade!
 * - The exact active Locus smoothly scales from 1:1 `(0, 0)` directly into its grid tile while
 *   sibling Loci glide smoothly in from offscreen.
 * - Tapping any Locus zooms smoothly straight into that exact Locus from its grid slot!
 * - All zoom transforms execute strictly inside GPU `graphicsLayer` (0 recompositions per frame -> 120 FPS!).
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun UnifiedContinuousWorkspace(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    stageWidth: Dp,
    stageHeight: Dp,
    overviewT: State<Float>,
    store: CoreStore,
    onRequestRelocateLocus: (LocusDto) -> Unit,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current

    val grid = remember(snapshot.loci.size, stageWidth, stageHeight, fold.isCover) {
        computeOverviewGridSpec(snapshot.loci.size, stageWidth, stageHeight, fold.isCover)
    }

    val isZoomed by remember { derivedStateOf { overviewT.value > 0.002f } }
    val overviewInteractive by remember { derivedStateOf { overviewT.value > 0.35f } }

    var overviewScrollPx by remember { mutableFloatStateOf(0f) }
    val maxScrollPx = with(density) { grid.maxScrollDp.toPx() }
    LaunchedEffect(snapshot.overviewOpen, maxScrollPx) {
        if (!snapshot.overviewOpen) {
            overviewScrollPx = 0f
        } else {
            overviewScrollPx = overviewScrollPx.coerceIn(0f, maxScrollPx)
        }
    }

    val stageWPx = with(density) { stageWidth.toPx() }
    val stageHPx = with(density) { stageHeight.toPx() }
    val gapPx = with(density) { grid.gap.toPx() }
    val originXPx = with(density) { grid.originX.toPx() }
    val originYPx = with(density) { grid.originY.toPx() }
    val tileWPx = with(density) { grid.tileW.toPx() }
    val tileHPx = with(density) { grid.tileH.toPx() }

    val activeIdx = snapshot.activeLocus.coerceIn(0, (snapshot.loci.size - 1).coerceAtLeast(0))
    val activeCol = activeIdx % grid.cols
    val activeRow = activeIdx / grid.cols
    val activeTargetXPx = originXPx + activeCol * (tileWPx + gapPx)
    val activeTargetYPx = originYPx + activeRow * (tileHPx + gapPx)

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas)
            .clip(RoundedCornerShape(0.dp))
            .then(
                if (overviewInteractive && maxScrollPx > 1f) {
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
        // Subtle Overview header (fades cleanly in/out on GPU alpha, zero layout shift)
        if (isZoomed) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 10.dp)
                    .graphicsLayer {
                        alpha = ((overviewT.value - 0.3f) / 0.7f).coerceIn(0f, 1f)
                    },
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "OVERVIEW · ${snapshot.loci.size} LOCI",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = 1.sp,
                    color = SuperappColors.InkMuted,
                )
                Text(
                    text = "Tap to zoom in · Hold to move panels",
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
            }
        }

        // 1. Live Continuous GPU-Scaled Loci (Active Locus ALWAYS stays mounted in place — zero flicker!)
        for (locus in snapshot.loci) {
            val isActive = locus.index == activeIdx
            if (!isActive && !isZoomed) continue

            val col = locus.index % grid.cols
            val row = locus.index / grid.cols
            val tileShape = RoundedCornerShape(14.dp)

            key(locus.id) {
                Box(
                    modifier = Modifier
                        .wrapContentSize(align = Alignment.TopStart, unbounded = true)
                        .size(stageWidth, stageHeight)
                        .graphicsLayer {
                            val t = overviewT.value
                            val scale = 1f + (grid.targetScale - 1f) * t
                            val gapNow = gapPx * t
                            val strideX = stageWPx * scale + gapNow
                            val strideY = stageHPx * scale + gapNow
                            val ax = activeTargetXPx * t
                            val ay = activeTargetYPx * t
                            translationX = ax + (col - activeCol) * strideX
                            translationY = ay + (row - activeRow) * strideY - overviewScrollPx * t
                            scaleX = scale
                            scaleY = scale
                            transformOrigin = TransformOrigin(0f, 0f)
                            clip = t > 0.01f
                            shape = tileShape
                            if (!isActive) {
                                compositingStrategy = CompositingStrategy.Offscreen
                            }
                        },
                ) {
                    LocusLiveStage(
                        snapshot = snapshot,
                        locus = locus,
                        fold = fold,
                        // Keep active Locus always mounted as interactive=true so zooming out/in
                        // causes ZERO teardown, ZERO scroll-position loss, and ZERO frame-1 hitch!
                        // (During Overview, the hit-target overlay above intercepts all taps.)
                        interactive = isActive,
                        store = store,
                        modifier = Modifier.fillMaxSize(),
                    )
                }
            }
        }

        // 2. "+ New Locus" tile gliding in cleanly at the trailing grid slot!
        if (isZoomed) {
            val newSlot = snapshot.loci.size
            val newCol = newSlot % grid.cols
            val newRow = newSlot / grid.cols
            val shape = RoundedCornerShape(14.dp)
            Box(
                modifier = Modifier
                    .wrapContentSize(align = Alignment.TopStart, unbounded = true)
                    .size(grid.tileW, grid.tileH)
                    .graphicsLayer {
                        val t = overviewT.value
                        val scale = 1f + (grid.targetScale - 1f) * t
                        val gapNow = gapPx * t
                        val strideX = stageWPx * scale + gapNow
                        val strideY = stageHPx * scale + gapNow
                        val ax = activeTargetXPx * t
                        val ay = activeTargetYPx * t
                        translationX = ax + (newCol - activeCol) * strideX
                        translationY = ay + (newRow - activeRow) * strideY - overviewScrollPx * t
                        alpha = ((t - 0.2f) / 0.8f).coerceIn(0f, 1f)
                    }
                    .clip(shape)
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, shape)
                    .then(
                        if (overviewInteractive) {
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
                        color = SuperappColors.InkSecondary,
                    )
                    Text(
                        text = "New Locus",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 11.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
        }

        // 3. Crisp 1:1 Overview Borders, Frosted Main-Panel Title Overlays, Move Pills & Touch Targets!
        if (isZoomed) {
            for (locus in snapshot.loci) {
                val isActive = locus.index == activeIdx
                val col = locus.index % grid.cols
                val row = locus.index / grid.cols
                val shape = RoundedCornerShape(14.dp)
                val meta = if (locus.sidebarCount > 0) {
                    "${locus.mainPanelIds.size}p·${locus.sidebarCount}sb"
                } else {
                    "${locus.mainPanelIds.size}p"
                }

                Box(
                    modifier = Modifier
                        .offset {
                            val t = overviewT.value
                            val scale = 1f + (grid.targetScale - 1f) * t
                            val gapNow = gapPx * t
                            val strideX = stageWPx * scale + gapNow
                            val strideY = stageHPx * scale + gapNow
                            val ax = activeTargetXPx * t
                            val ay = activeTargetYPx * t
                            IntOffset(
                                (ax + (col - activeCol) * strideX).roundToInt(),
                                (ay + (row - activeRow) * strideY - overviewScrollPx * t).roundToInt(),
                            )
                        }
                        .size(grid.tileW, grid.tileH)
                        .graphicsLayer {
                            alpha = ((overviewT.value - 0.72f) / 0.28f).coerceIn(0f, 1f)
                        }
                        .clip(shape)
                        .border(
                            width = if (isActive) 2.dp else 1.dp,
                            color = if (isActive) SuperappColors.BorderFocused else SuperappColors.Border,
                            shape = shape,
                        )
                        .then(
                            if (overviewInteractive) {
                                Modifier.combinedClickable(
                                    onClick = { store.switchLocusIndex(locus.index) },
                                    onLongClick = {
                                        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                        onRequestRelocateLocus(locus)
                                    },
                                )
                            } else {
                                Modifier
                            }
                        ),
                ) {
                    // Top-right Move handle
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(8.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .background(SuperappColors.PillTranslucentLight)
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                            .then(
                                if (overviewInteractive) {
                                    Modifier.clickable {
                                        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                        onRequestRelocateLocus(locus)
                                    }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        Text(
                            text = "Move",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.Medium,
                            color = SuperappColors.Ink,
                        )
                    }

                    // Frosted bottom-left main-panel title overlay
                    Row(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .padding(8.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .background(
                                if (isActive) SuperappColors.PillTranslucentDark else SuperappColors.PillTranslucentLight
                            )
                            .border(
                                1.dp,
                                if (isActive) SuperappColors.Ink else SuperappColors.Border,
                                RoundedCornerShape(9.dp),
                            )
                            .padding(horizontal = 9.dp, vertical = 5.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "${locus.index + 1}",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isActive) SuperappColors.InkInverse else SuperappColors.InkSecondary,
                        )
                        Text(
                            text = locus.mainTitle,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isActive) SuperappColors.InkInverse else SuperappColors.Ink,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        Text(
                            text = meta,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 9.5.sp,
                            color = if (isActive) {
                                SuperappColors.InkInverse.copy(alpha = 0.7f)
                            } else {
                                SuperappColors.InkMuted
                            },
                        )
                    }
                }
            }
        }
    }
}

// =============================================================================
// Mobile MRU Quick-Switcher Sheet (Long-Press `1/3` — Touch Twin of Ctrl+Tab Hold!)
// =============================================================================

@Composable
fun MruQuickSwitcherSheet(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    stageWidth: Dp,
    stageHeight: Dp,
    store: CoreStore,
    onDismiss: () -> Unit,
) {
    val mruLoci = remember(snapshot.locusMru, snapshot.loci) {
        snapshot.locusMru.mapNotNull { lid -> snapshot.loci.firstOrNull { it.id == lid } }
            .ifEmpty { snapshot.loci }
    }
    var selectedIdx by remember(mruLoci.size) {
        mutableIntStateOf(if (mruLoci.size > 1) 1 else 0)
    }
    val highlighted = mruLoci.getOrNull(selectedIdx)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Scrim)
            .clickable(onClick = onDismiss)
            .padding(16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .background(SuperappColors.OverlayBg)
                .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(16.dp))
                .clickable(enabled = false) {}
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // 1. Typographic MRU Locus Title Strip (zero wireframe box icons!)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                mruLoci.forEachIndexed { idx, locus ->
                    val isSel = idx == selectedIdx
                    val shape = RoundedCornerShape(9.dp)
                    Row(
                        modifier = Modifier
                            .clip(shape)
                            .background(if (isSel) SuperappColors.Ink else SuperappColors.InsetBg)
                            .border(
                                1.dp,
                                if (isSel) SuperappColors.Ink else SuperappColors.BorderSubtle,
                                shape,
                            )
                            .clickable {
                                if (isSel) {
                                    store.switchLocusById(locus.id)
                                    onDismiss()
                                } else {
                                    selectedIdx = idx
                                }
                            }
                            .padding(horizontal = 12.dp, vertical = 9.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "${locus.index + 1}",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isSel) SuperappColors.InkInverse.copy(alpha = 0.78f) else SuperappColors.InkMuted,
                        )
                        Text(
                            text = locus.mainTitle,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isSel) SuperappColors.InkInverse else SuperappColors.Ink,
                            maxLines = 1,
                        )
                    }
                }
            }

            // 2. Full-Ratio Live Preview of the Highlighted Locus right below!
            if (highlighted != null) {
                BoxWithConstraints(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = if (fold.isCover) 360.dp else 440.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    val maxPw = maxWidth
                    val maxPh = if (fold.isCover) 340.dp else 420.dp
                    val scale = minOf(
                        maxPw / stageWidth.coerceAtLeast(1.dp),
                        maxPh / stageHeight.coerceAtLeast(1.dp),
                    ).coerceIn(0.22f, 0.75f)
                    val pw = stageWidth * scale
                    val ph = stageHeight * scale

                    Box(
                        modifier = Modifier
                            .width(pw)
                            .height(ph)
                            .clip(RoundedCornerShape(12.dp))
                            .border(1.dp, SuperappColors.BorderPreview, RoundedCornerShape(12.dp))
                            .clickable {
                                store.switchLocusById(highlighted.id)
                                onDismiss()
                            },
                    ) {
                        Box(
                            modifier = Modifier
                                .wrapContentSize(align = Alignment.TopStart, unbounded = true)
                                .size(stageWidth, stageHeight)
                                .graphicsLayer {
                                    scaleX = scale
                                    scaleY = scale
                                    transformOrigin = TransformOrigin(0f, 0f)
                                    compositingStrategy = CompositingStrategy.Offscreen
                                },
                        ) {
                            LocusLiveStage(
                                snapshot = snapshot,
                                locus = highlighted,
                                fold = fold,
                                interactive = false,
                                store = store,
                                modifier = Modifier.fillMaxSize(),
                            )
                        }
                    }
                }
            }

            // 3. Action footer
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "Tap pill to preview · tap again to switch",
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    MonochromePillButton(label = "Cancel", strong = false, onClick = onDismiss)
                    if (highlighted != null) {
                        MonochromePillButton(
                            label = "Switch",
                            strong = true,
                            onClick = {
                                store.switchLocusById(highlighted.id)
                                onDismiss()
                            },
                        )
                    }
                }
            }
        }
    }
}

// =============================================================================
// Touch-Friendly Structural Relocate Sheet (Overview Panel Moves for Thumbs!)
// =============================================================================

@Composable
fun RelocatePanelSheet(
    snapshot: AppSnapshot,
    sourceLocus: LocusDto,
    store: CoreStore,
    onDismiss: () -> Unit,
) {
    val panelOptions = remember(sourceLocus, snapshot.panels) {
        buildList {
            for (pid in sourceLocus.mainPanelIds) {
                snapshot.panel(pid)?.let { add(Triple(pid, it.title, "Main")) }
            }
            sourceLocus.sidebarInfo?.activePanel?.let { spid ->
                snapshot.panel(spid)?.let { add(Triple(spid, it.title, "Sidebar")) }
            }
        }
    }
    var selectedPanelId by remember(sourceLocus.id) {
        mutableStateOf(panelOptions.firstOrNull()?.first)
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Scrim)
            .clickable(onClick = onDismiss)
            .padding(16.dp),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .background(SuperappColors.OverlayBg)
                .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(16.dp))
                .clickable(enabled = false) {}
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column {
                    Text(
                        text = "RELOCATE PANEL · LOCUS ${sourceLocus.index + 1}",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkMuted,
                    )
                    Text(
                        text = "Moves panel + children, detaching parent",
                        fontSize = 12.sp,
                        color = SuperappColors.InkSecondary,
                    )
                }
                MonochromePillButton(label = "Done", strong = false, onClick = onDismiss)
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for ((pid, title, zone) in panelOptions) {
                    val active = pid == selectedPanelId
                    MonochromePillButton(
                        label = "$title ($zone)",
                        strong = active,
                        onClick = { selectedPanelId = pid },
                    )
                }
            }

            val pid = selectedPanelId
            if (pid != null) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 260.dp)
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (targetLocus in snapshot.loci) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(10.dp))
                                .background(SuperappColors.InsetBg)
                                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                                .padding(horizontal = 12.dp, vertical = 9.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "Locus ${targetLocus.index + 1} · ${targetLocus.mainTitle}",
                                fontSize = 13.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                MonochromePillButton(
                                    label = "→ Main",
                                    strong = false,
                                    onClick = {
                                        store.relocatePanel(pid, "LocusMain", targetLocus.id)
                                        onDismiss()
                                    },
                                )
                                MonochromePillButton(
                                    label = "→ Sidebar",
                                    strong = false,
                                    onClick = {
                                        store.relocatePanel(pid, "LocusSidebar", targetLocus.id)
                                        onDismiss()
                                    },
                                )
                            }
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        MonochromePillButton(
                            label = "+ Extract to New Locus",
                            strong = true,
                            onClick = {
                                store.relocatePanel(pid, "NewLocus", null)
                                onDismiss()
                            },
                            modifier = Modifier.weight(1f),
                        )
                        MonochromePillButton(
                            label = "Close Panel",
                            strong = false,
                            alert = true,
                            onClick = {
                                store.closePanel(pid)
                                onDismiss()
                            },
                        )
                    }
                }
            }
        }
    }
}
