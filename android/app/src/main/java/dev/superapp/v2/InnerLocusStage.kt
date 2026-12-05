/**
 * Galaxy Fold 8 Inner Screen stage (`2 × 4u` dual slots straddling the fold hinge).
 *
 * Uses native 1:1 `horizontalScroll` across Main columns (zero focus stealing or
 * snap-back), keyed `PanelCard` items, isolated `MainChainDots` (zero PanelCard
 * recompositions during 120Hz scroll), and smooth right-to-left 4u Sidebar push.
 */
package dev.superapp.v2

import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.roundToInt

@Composable
internal fun InnerLocusStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    hingeGap: Dp,
    interactive: Boolean,
    store: CoreStore,
    onInnerScrollColsChanged: ((Long, Float) -> Unit)? = null,
    modifier: Modifier = Modifier,
) {
    val pad = SuperappDimens.OuterPadding
    val panelIds = locus.mainPanelIds
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    val sidebarOpen = locus.sidebarOpen && locus.sidebarInfo != null
    val sidebarProgressState = animateFloatAsState(
        targetValue = if (sidebarOpen) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 520f,
        ),
        label = "innerSidebarPush",
    )
    val sidebarProgress = sidebarProgressState.value
    val showClosedHandle by remember(locus.sidebarCount, locus.sidebarOpen) {
        derivedStateOf { locus.sidebarCount > 0 && !locus.sidebarOpen && sidebarProgressState.value < 0.05f }
    }

    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas),
    ) {
        val totalW = maxWidth
        val totalH = maxHeight
        val slotW = ((totalW - pad * 2 - hingeGap) / 2f).coerceAtLeast(220.dp)
        val stride = slotW + hingeGap
        val stridePx = with(density) { stride.toPx() }
        val padPx = with(density) { pad.toPx() }
        val slotWPx = with(density) { slotW.toPx() }
        val hingeGapPx = with(density) { hingeGap.toPx() }

        // Main stage viewport width smoothly adapts as the 4u Sidebar slides right-to-left.
        val mainViewportW = (totalW - (slotW + hingeGap + pad) * sidebarProgress).coerceAtLeast(0.dp)
        val mainViewportOpenW = if (sidebarOpen) totalW - (slotW + hingeGap + pad) else totalW
        val mainViewportOpenPx = with(density) { mainViewportOpenW.toPx() }

        // Compute minimal camera scroll target ONLY to guarantee Focused (+ Preview when visible) fit on screen.
        fun computeFocusVisibleScrollPx(currentScrollPx: Float): Int {
            if (panelIds.isEmpty()) return 0
            val focusedIdx = locus.mainFocusedIndex.coerceIn(0, panelIds.lastIndex)
            var targetLeft = padPx + focusedIdx * stridePx
            var targetRight = targetLeft + slotWPx

            if (!sidebarOpen) {
                val prevIdx = locus.mainPreviewIndex
                if (prevIdx != null && prevIdx in panelIds.indices) {
                    val pLeft = padPx + prevIdx * stridePx
                    val pRight = pLeft + slotWPx
                    targetLeft = minOf(targetLeft, pLeft)
                    targetRight = maxOf(targetRight, pRight)
                }
            }

            val visibleLeft = currentScrollPx + padPx
            val visibleRight = currentScrollPx + mainViewportOpenPx - padPx
            var desired = currentScrollPx
            if (targetLeft < visibleLeft) {
                desired = targetLeft - padPx
            } else if (targetRight > visibleRight) {
                desired = targetRight - (mainViewportOpenPx - padPx)
            }
            val maxScroll = (padPx * 2f + panelIds.size * slotWPx + (panelIds.size - 1).coerceAtLeast(0) * hingeGapPx - mainViewportOpenPx)
                .coerceAtLeast(0f)
            return desired.coerceIn(0f, maxScroll).roundToInt()
        }

        // 1. Main Stage Strip
        Box(
            modifier = Modifier
                .width(mainViewportW)
                .fillMaxHeight()
                .clip(RoundedCornerShape(0.dp)),
        ) {
            if (panelIds.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(pad),
                ) {
                    EmptyMainStageCard(
                        hasSidebar = locus.sidebarCount > 0,
                        interactive = interactive,
                        store = store,
                    )
                }
            } else if (interactive) {
                // Native 1:1 touch horizontal scroll + fling momentum per Locus!
                // NEVER steals focus when user drags right-to-left across 3+ columns, and NEVER snaps back!
                key(locus.id) {
                    val scrollStore = LocalPanelScrollStore.current
                    val initialTarget = remember(locus.id) {
                        val savedCam = locus.cameraXDp
                        if (savedCam != null && savedCam >= 0f) {
                            (savedCam * density.density).roundToInt().coerceAtLeast(0)
                        } else {
                            computeFocusVisibleScrollPx(0f)
                        }
                    }
                    val mainScrollState = scrollStore.locusMainScrollFor(locus.id, initialTarget)
                    val latestScrollCallback by rememberUpdatedState(onInnerScrollColsChanged)

                    // Report live horizontal scroll offset (in column strides) without triggering
                    // recompositions so Overview touch hit-testing stays 100% aligned with scrolled tiles,
                    // AND pause/release any playing media panel scrolled completely outside the viewport!
                    LaunchedEffect(locus.id, mainScrollState, stridePx, mainViewportOpenPx, panelIds) {
                        snapshotFlow { mainScrollState.value }.collect { scrollPx ->
                            val cols = if (stridePx > 1f) scrollPx.toFloat() / stridePx else 0f
                            latestScrollCallback?.invoke(locus.id, cols)
                            val playingPid = store.filesMediaCoordinator.activePlayingPanelId()
                            if (playingPid != null) {
                                val idx = panelIds.indexOf(playingPid)
                                if (idx >= 0) {
                                    val left = padPx + idx * stridePx
                                    val right = left + slotWPx
                                    val visLeft = scrollPx.toFloat()
                                    val visRight = visLeft + mainViewportOpenPx
                                    if (right < visLeft - 2f || left > visRight + 2f) {
                                        store.filesPauseMediaOffscreen(playingPid)
                                    }
                                }
                            }
                        }
                    }

                    // Only glide camera programmatically when focus, preview, sidebar state,
                    // panel count, or viewport/slot geometry genuinely changes (preserving exact
                    // manual horizontal pan when returning from Fullscreen!).
                    val cameraKey = listOf(
                        locus.mainFocusedIndex,
                        locus.mainPreviewIndex,
                        sidebarOpen,
                        panelIds.size,
                        stridePx.roundToInt(),
                        mainViewportOpenPx.roundToInt(),
                    )
                    LaunchedEffect(locus.id, cameraKey) {
                        if (locus.cameraXDp != null) {
                            scrollStore.seedCameraKeyIfAbsent(locus.id, cameraKey)
                        }
                        if (scrollStore.consumeCameraKeyChange(locus.id, cameraKey)) {
                            val nextPx = computeFocusVisibleScrollPx(mainScrollState.value.toFloat())
                            if (abs(nextPx - mainScrollState.value) > 2) {
                                mainScrollState.animateScrollTo(
                                    value = nextPx,
                                    animationSpec = spring(
                                        dampingRatio = Spring.DampingRatioNoBouncy,
                                        stiffness = 520f,
                                    ),
                                )
                            }
                        }
                    }

                    val showInnerDots = panelIds.size > 2 || (sidebarOpen && panelIds.size > 1)
                    val effectivePanelW = if (panelIds.size == 1) {
                        val fullSolo = totalW - pad * 2
                        fullSolo + (slotW - fullSolo) * sidebarProgress
                    } else {
                        slotW
                    }
                    val panelH = (totalH - pad * 2 - if (showInnerDots) 18.dp else 0.dp).coerceAtLeast(100.dp)

                    Row(
                        modifier = Modifier
                            .fillMaxSize()
                            .horizontalScroll(mainScrollState)
                            .padding(horizontal = pad, vertical = pad),
                        horizontalArrangement = Arrangement.spacedBy(hingeGap),
                    ) {
                        for (idx in panelIds.indices) {
                            val pid = panelIds[idx]
                            val pv = snapshot.panel(pid) ?: continue
                            val isFocused = !locus.focusInSidebar && idx == locus.mainFocusedIndex
                            val isPreview = !locus.focusInSidebar && locus.mainPreviewIndex == idx

                            key(pid) {
                                PanelCard(
                                    panel = pv,
                                    isFocused = isFocused,
                                    isPreview = isPreview,
                                    isCoverMode = false,
                                    inSidebar = false,
                                    interactive = true,
                                    store = store,
                                    onActivatePanel = { store.focusPanel(pid) },
                                    modifier = Modifier
                                        .width(effectivePanelW)
                                        .height(panelH),
                                )
                            }
                        }
                    }

                    // Live scroll-synced & spring-animated chain dots isolated from PanelCards!
                    if (showInnerDots) {
                        val maxColsF = (panelIds.size - 1).coerceAtLeast(0).toFloat()
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .padding(bottom = 4.dp),
                        ) {
                            MainChainDots(
                                count = panelIds.size,
                                focusedIndex = locus.mainFocusedIndex,
                                scrollPositionProvider = {
                                    if (stridePx > 1f) {
                                        (mainScrollState.value.toFloat() / stridePx).coerceIn(0f, maxColsF)
                                    } else {
                                        0f
                                    }
                                },
                                visibleSpanProvider = {
                                    (2f - sidebarProgressState.value).coerceIn(1f, 2f)
                                },
                                isCover = false,
                                interactive = true,
                                onSelect = { idx ->
                                    focusManager?.clearFocus()
                                    keyboardController?.hide()
                                    if (idx != locus.mainFocusedIndex) {
                                        store.focusMainIndex(idx)
                                    } else {
                                        val targetPx = computeFocusVisibleScrollPx(mainScrollState.value.toFloat())
                                        scope.launch {
                                            mainScrollState.animateScrollTo(
                                                value = targetPx.coerceIn(0, mainScrollState.maxValue),
                                                animationSpec = spring(
                                                    dampingRatio = Spring.DampingRatioNoBouncy,
                                                    stiffness = 520f,
                                                ),
                                            )
                                        }
                                    }
                                },
                            )
                        }
                    }
                }
            } else {
                // Fast miniature non-interactive render for Overview / MRU Switcher (zero ScrollState!)
                val targetLeading = when {
                    sidebarOpen -> locus.mainFocusedIndex.coerceIn(0, panelIds.lastIndex)
                    locus.mainPreviewIndex != null && locus.mainPreviewIndex == locus.mainFocusedIndex + 1 ->
                        locus.mainFocusedIndex
                    panelIds.size >= 2 ->
                        (locus.mainFocusedIndex - 1).coerceIn(0, (panelIds.size - 2).coerceAtLeast(0))
                    else -> 0
                }
                val visibleCount = if (sidebarOpen) 1 else 2
                val showInnerDots = panelIds.size > 2 || (sidebarOpen && panelIds.size > 1)
                val effectivePanelW = if (panelIds.size == 1 && !sidebarOpen) {
                    totalW - pad * 2
                } else {
                    slotW
                }
                val panelH = (totalH - pad * 2 - if (showInnerDots) 18.dp else 0.dp).coerceAtLeast(100.dp)

                Row(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(horizontal = pad, vertical = pad),
                    horizontalArrangement = Arrangement.spacedBy(hingeGap),
                ) {
                    val endIdx = (targetLeading + visibleCount).coerceAtMost(panelIds.size)
                    for (idx in targetLeading until endIdx) {
                        val pid = panelIds[idx]
                        val pv = snapshot.panel(pid) ?: continue
                        val isFocused = !locus.focusInSidebar && idx == locus.mainFocusedIndex
                        val isPreview = !locus.focusInSidebar && locus.mainPreviewIndex == idx

                        key(pid) {
                            PanelCard(
                                panel = pv,
                                isFocused = isFocused,
                                isPreview = isPreview,
                                isCoverMode = false,
                                inSidebar = false,
                                interactive = false,
                                store = store,
                                modifier = Modifier
                                    .width(effectivePanelW)
                                    .height(panelH),
                            )
                        }
                    }
                }

                if (showInnerDots) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .padding(bottom = 4.dp),
                    ) {
                        MainChainDots(
                            count = panelIds.size,
                            focusedIndex = locus.mainFocusedIndex,
                            scrollPositionProvider = { targetLeading.toFloat() },
                            visibleSpanProvider = { visibleCount.toFloat() },
                            isCover = false,
                            interactive = false,
                            onSelect = {},
                        )
                    }
                }
            }
        }

        // 2. Quiet right-edge closed-sidebar indicator
        if (showClosedHandle) {
            ClosedSidebarRightHandle(
                count = locus.sidebarCount,
                interactive = interactive,
                onOpen = {
                    focusManager?.clearFocus()
                    keyboardController?.hide()
                    store.setSidebarOpen(open = true, focus = false)
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(end = 2.dp),
            )
        }

        // 3. Live Right 4u Sidebar — elevated floating plane sliding right-to-left over Main!
        val sbInfo = locus.sidebarInfo
        if (sbInfo != null && sidebarProgress > 0.005f) {
            val openX = pad + slotW + hingeGap
            val drawerPadLeft = hingeGap / 2
            val drawerOpenX = openX - drawerPadLeft
            val hasMultiSidebar = sbInfo.tabs.size > 1
            val drawerWidth = (totalW - drawerOpenX).coerceAtLeast(slotW)

            Box(
                modifier = Modifier
                    .offset {
                        val slideOffsetDp = (totalW - drawerOpenX) * (1f - sidebarProgressState.value)
                        IntOffset((drawerOpenX + slideOffsetDp).roundToPx(), 0)
                    }
                    .width(drawerWidth)
                    .fillMaxHeight()
                    .drawBehind {
                        val p = sidebarProgressState.value.coerceIn(0f, 1f)
                        if (p > 0.01f) {
                            val shadowW = 24.dp.toPx()
                            drawRect(
                                brush = Brush.horizontalGradient(
                                    colors = listOf(
                                        Color.Transparent,
                                        Color.Black.copy(alpha = 0.045f * p),
                                        Color.Black.copy(alpha = 0.14f * p),
                                    ),
                                    startX = -shadowW,
                                    endX = 0f,
                                ),
                                topLeft = Offset(-shadowW, 0f),
                                size = Size(shadowW, size.height),
                            )
                        }
                        drawRect(SuperappColors.SidebarBg)
                        drawRect(
                            color = SuperappColors.BorderPreview,
                            topLeft = Offset.Zero,
                            size = Size(1.dp.toPx(), size.height),
                        )
                    }
                    .padding(
                        start = drawerPadLeft,
                        top = pad,
                        bottom = pad,
                        end = if (hasMultiSidebar) 0.dp else pad,
                    ),
            ) {
                LiveSidebarContent(
                    locusId = locus.id,
                    snapshot = snapshot,
                    sbInfo = sbInfo,
                    isCoverMode = false,
                    interactive = interactive,
                    store = store,
                    onCloseCoverSidebar = null,
                )
            }
        }
    }
}
