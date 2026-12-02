package dev.superapp.v2

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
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
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Aspect-preserving multi-column Live-Panel Overview for Galaxy Fold 8.
 * Every Locus renders at its exact native Cover (1×4u) or Inner (2×4u) geometry and is
 * GPU-scaled cleanly via `graphicsLayer` (ZERO text reflow!), with frosted main-panel
 * title overlays and touch-friendly structural relocation!
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun OverviewGrid(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    stageWidth: Dp,
    stageHeight: Dp,
    store: CoreStore,
    onRequestRelocateLocus: (LocusDto) -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptics = LocalHapticFeedback.current
    val cols = when {
        fold.isCover -> 2
        snapshot.loci.size >= 5 -> 3
        else -> 2
    }
    val outerPad = 14.dp
    val gap = 12.dp

    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas),
    ) {
        val tileW = ((maxWidth - outerPad * 2 - gap * (cols - 1)) / cols).coerceAtLeast(130.dp)
        val scale = (tileW / stageWidth.coerceAtLeast(1.dp)).coerceIn(0.18f, 0.65f)
        val tileH = (stageHeight * scale).coerceAtLeast(120.dp)

        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(outerPad),
            verticalArrangement = Arrangement.spacedBy(gap),
        ) {
            // Subtle eyebrow bar inside Overview
            Row(
                modifier = Modifier.fillMaxWidth(),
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
                    text = "Tap to open · Hold to move panels",
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
            }

            // Build rows of `cols` tiles (+ trailing "+ New Locus" tile)
            val totalSlots = snapshot.loci.size + 1
            val rowCount = (totalSlots + cols - 1) / cols

            for (r in 0 until rowCount) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(gap),
                ) {
                    for (c in 0 until cols) {
                        val slot = r * cols + c
                        if (slot < snapshot.loci.size) {
                            val locus = snapshot.loci[slot]
                            val isActive = locus.index == snapshot.activeLocus
                            OverviewLocusTile(
                                snapshot = snapshot,
                                locus = locus,
                                isActive = isActive,
                                fold = fold,
                                stageWidth = stageWidth,
                                stageHeight = stageHeight,
                                tileW = tileW,
                                tileH = tileH,
                                scale = scale,
                                store = store,
                                onTap = { store.switchLocusIndex(locus.index) },
                                onRelocate = {
                                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                    onRequestRelocateLocus(locus)
                                },
                            )
                        } else if (slot == snapshot.loci.size) {
                            // "+ New Locus" card keeping the exact same aspect ratio!
                            val shape = RoundedCornerShape(14.dp)
                            Box(
                                modifier = Modifier
                                    .width(tileW)
                                    .height(tileH)
                                    .clip(shape)
                                    .background(SuperappColors.InsetBg)
                                    .border(1.dp, SuperappColors.Border, shape)
                                    .clickable { store.setOverlay("Launcher") },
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
                        } else {
                            Spacer(modifier = Modifier.width(tileW))
                        }
                    }
                }
            }
            Spacer(modifier = Modifier.height(12.dp))
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun OverviewLocusTile(
    snapshot: AppSnapshot,
    locus: LocusDto,
    isActive: Boolean,
    fold: FoldGeometry,
    stageWidth: Dp,
    stageHeight: Dp,
    tileW: Dp,
    tileH: Dp,
    scale: Float,
    store: CoreStore,
    onTap: () -> Unit,
    onRelocate: () -> Unit,
) {
    val shape = RoundedCornerShape(14.dp)
    val meta = if (locus.sidebarCount > 0) {
        "${locus.mainPanelIds.size}p·${locus.sidebarCount}sb"
    } else {
        "${locus.mainPanelIds.size}p"
    }

    Box(
        modifier = Modifier
            .width(tileW)
            .height(tileH)
            .clip(shape)
            .background(SuperappColors.Canvas)
            .border(
                width = if (isActive) 2.dp else 1.dp,
                color = if (isActive) SuperappColors.BorderFocused else SuperappColors.Border,
                shape = shape,
            )
            .combinedClickable(
                onClick = onTap,
                onLongClick = onRelocate,
            ),
    ) {
        // Live GPU-scaled Locus stage pinned strictly to top-left (zero reflow, cached offscreen layer!)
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
                locus = locus,
                fold = fold,
                interactive = false,
                store = store,
                modifier = Modifier.fillMaxSize(),
            )
        }

        // Top-right touch Move handle
        Box(
            modifier = Modifier
                .align(Alignment.TopEnd)
                .padding(8.dp)
                .clip(RoundedCornerShape(7.dp))
                .background(SuperappColors.PillTranslucentLight)
                .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                .clickable(onClick = onRelocate)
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

        // Frosted main-panel title overlay (matching desktop Overview!)
        Row(
            modifier = Modifier
                .align(Alignment.BottomStart)
                .padding(8.dp)
                .clip(RoundedCornerShape(9.dp))
                .background(if (isActive) SuperappColors.PillTranslucentDark else SuperappColors.PillTranslucentLight)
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
                color = if (isActive) SuperappColors.InkInverse.copy(alpha = 0.7f) else SuperappColors.InkMuted,
            )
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

            // 1. Pick which panel to move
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

            // 2. Destination buttons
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
