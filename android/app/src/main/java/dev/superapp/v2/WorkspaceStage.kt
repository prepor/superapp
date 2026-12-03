package dev.superapp.v2

import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/**
 * Unified Live Workspace Stage for a single Locus on Galaxy Fold 8.
 * Reused at 1:1 on the active canvas AND GPU-scaled continuously inside Overview & MRU Quick-Switcher!
 *
 * - Cover screen (1 × 4u): smooth HorizontalPager across Main linear hierarchy + full-width right-to-left Sidebar sheet.
 * - Inner screen (2 × 4u): two equal 4u slots straddling the fold hinge with TRUE native horizontal touch scrolling
 *   (1:1 finger tracking, fling inertia, zero focus-stealing on drag, zero snap-back!), plus smooth right-to-left
 *   4u Sidebar push (`4u Main | 4u Sidebar`).
 */
@Composable
fun LocusLiveStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    fold: FoldGeometry,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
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
            modifier = modifier,
        )
    }
}

// =============================================================================
// Cover Screen Stage (1 × 4u Slot + Right-Edge Slide-In Full-Width Sidebar)
// =============================================================================

@Composable
private fun CoverLocusStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val pad = SuperappDimens.OuterPadding
    val panelIds = locus.mainPanelIds
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    val sidebarProgress by animateFloatAsState(
        targetValue = if (locus.sidebarOpen && locus.sidebarInfo != null) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 520f,
        ),
        label = "coverSidebarSpring",
    )

    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas),
    ) {
        val fullWidthPx = constraints.maxWidth.toFloat().coerceAtLeast(1f)

        // 1. Main 1×4u Stage
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = pad, vertical = pad),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (panelIds.isEmpty()) {
                Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                    EmptyMainStageCard(
                        hasSidebar = locus.sidebarCount > 0,
                        interactive = interactive,
                        store = store,
                    )
                }
            } else if (interactive) {
                key(locus.id) {
                    val targetPage = locus.mainFocusedIndex.coerceIn(0, panelIds.lastIndex)
                    val pagerState = rememberPagerState(
                        initialPage = targetPage,
                        pageCount = { panelIds.size },
                    )
                    val latestFocusedIdx by rememberUpdatedState(locus.mainFocusedIndex)
                    val latestCount by rememberUpdatedState(panelIds.size)

                    LaunchedEffect(targetPage, panelIds.size) {
                        if (pagerState.currentPage != targetPage && targetPage < panelIds.size) {
                            pagerState.animateScrollToPage(targetPage)
                        }
                    }
                    LaunchedEffect(pagerState) {
                        snapshotFlow { pagerState.settledPage }
                            .distinctUntilChanged()
                            .drop(1)
                            .collect { settled ->
                                if (settled != latestFocusedIdx && settled < latestCount) {
                                    focusManager?.clearFocus()
                                    keyboardController?.hide()
                                    store.focusMainIndex(settled)
                                }
                            }
                    }

                    Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                        HorizontalPager(
                            state = pagerState,
                            pageSpacing = 10.dp,
                            modifier = Modifier.fillMaxSize(),
                        ) { pageIdx ->
                            val pid = panelIds[pageIdx]
                            val pv = snapshot.panel(pid)
                            if (pv != null) {
                                PanelCard(
                                    panel = pv,
                                    isFocused = !locus.focusInSidebar && pageIdx == locus.mainFocusedIndex,
                                    isPreview = false,
                                    isCoverMode = true,
                                    inSidebar = false,
                                    interactive = true,
                                    store = store,
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }
                        }
                    }

                    if (panelIds.size > 1) {
                        val livePagerPos = (pagerState.currentPage + pagerState.currentPageOffsetFraction)
                            .coerceIn(0f, (panelIds.size - 1).coerceAtLeast(0).toFloat())
                        MainChainDots(
                            count = panelIds.size,
                            focusedIndex = locus.mainFocusedIndex,
                            scrollPosition = livePagerPos,
                            visibleSpan = 1f,
                            isCover = true,
                            interactive = true,
                            onSelect = { idx ->
                                focusManager?.clearFocus()
                                keyboardController?.hide()
                                store.focusMainIndex(idx)
                            },
                        )
                    }
                }
            } else {
                // Non-interactive live preview (Overview / MRU Switcher) -> render focused panel cleanly
                Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                    val pid = panelIds.getOrNull(locus.mainFocusedIndex) ?: panelIds.first()
                    val pv = snapshot.panel(pid)
                    if (pv != null) {
                        PanelCard(
                            panel = pv,
                            isFocused = !locus.focusInSidebar,
                            isPreview = false,
                            isCoverMode = true,
                            inSidebar = false,
                            interactive = false,
                            store = store,
                            modifier = Modifier.fillMaxSize(),
                        )
                    }
                }

                if (panelIds.size > 1) {
                    MainChainDots(
                        count = panelIds.size,
                        focusedIndex = locus.mainFocusedIndex,
                        scrollPosition = locus.mainFocusedIndex.coerceIn(0, panelIds.lastIndex).toFloat(),
                        visibleSpan = 1f,
                        isCover = true,
                        interactive = false,
                        onSelect = {},
                    )
                }
            }
        }

        // 2. Closed Sidebar quiet right-edge indicator & swipe-in handle
        if (locus.sidebarCount > 0 && !locus.sidebarOpen && sidebarProgress < 0.05f) {
            ClosedSidebarRightHandle(
                count = locus.sidebarCount,
                interactive = interactive,
                onOpen = {
                    focusManager?.clearFocus()
                    keyboardController?.hide()
                    store.setSidebarOpen(true)
                    store.focusSidebarRegion()
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(end = 2.dp),
            )
        }

        // 3. Full-width Right-to-Left Slide-In Sidebar Sheet on Cover screen
        val sbInfo = locus.sidebarInfo
        if (sbInfo != null && sidebarProgress > 0.005f) {
            val scrimAlpha = (0.28f * sidebarProgress).coerceIn(0f, 0.28f)
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(SuperappColors.Ink.copy(alpha = scrimAlpha))
                    .then(
                        if (interactive) {
                            Modifier.clickable {
                                focusManager?.clearFocus()
                                keyboardController?.hide()
                                store.setSidebarOpen(false)
                            }
                        } else {
                            Modifier
                        }
                    )
            )

            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer {
                        translationX = (1f - sidebarProgress) * fullWidthPx
                    }
                    .background(SuperappColors.Canvas)
                    .padding(horizontal = pad, vertical = pad),
            ) {
                LiveSidebarContent(
                    snapshot = snapshot,
                    sbInfo = sbInfo,
                    isCoverMode = true,
                    interactive = interactive,
                    store = store,
                    onCloseCoverSidebar = {
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                        store.setSidebarOpen(false)
                    },
                )

                // Left-edge swipe strip to dismiss Cover Sidebar cleanly without fighting inner scrollables
                if (interactive) {
                    var edgeDrag by remember { mutableFloatStateOf(0f) }
                    Box(
                        modifier = Modifier
                            .align(Alignment.CenterStart)
                            .width(20.dp)
                            .fillMaxHeight()
                            .pointerInput(locus.id) {
                                detectHorizontalDragGestures(
                                    onDragStart = { edgeDrag = 0f },
                                    onHorizontalDrag = { _, d -> edgeDrag += d },
                                    onDragEnd = {
                                        if (edgeDrag > 48f) {
                                            focusManager?.clearFocus()
                                            keyboardController?.hide()
                                            store.setSidebarOpen(false)
                                        }
                                        edgeDrag = 0f
                                    },
                                )
                            },
                    )
                }
            }
        }
    }
}

// =============================================================================
// Inner Screen Stage (2 × 4u Slots + True Native Horizontal Scroll + 4u Sidebar Push)
// =============================================================================

@Composable
private fun InnerLocusStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    hingeGap: Dp,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val pad = SuperappDimens.OuterPadding
    val panelIds = locus.mainPanelIds
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    val sidebarOpen = locus.sidebarOpen && locus.sidebarInfo != null
    val sidebarProgress by animateFloatAsState(
        targetValue = if (sidebarOpen) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 520f,
        ),
        label = "innerSidebarPush",
    )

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
            val maxScroll = (padPx * 2f + panelIds.size * slotWPx + (panelIds.size - 1).coerceAtLeast(0) * with(density) { hingeGap.toPx() } - mainViewportOpenPx)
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
                    val initialTarget = remember(locus.id) { computeFocusVisibleScrollPx(0f) }
                    val mainScrollState = rememberScrollState(initial = initialTarget)

                    // Only glide camera programmatically when focus, preview, sidebar state, or panel count changes!
                    LaunchedEffect(
                        locus.mainFocusedIndex,
                        locus.mainPreviewIndex,
                        sidebarOpen,
                        panelIds.size,
                    ) {
                        val nextPx = computeFocusVisibleScrollPx(mainScrollState.value.toFloat())
                        if (kotlin.math.abs(nextPx - mainScrollState.value) > 2) {
                            mainScrollState.animateScrollTo(
                                value = nextPx,
                                animationSpec = spring(
                                    dampingRatio = Spring.DampingRatioNoBouncy,
                                    stiffness = 520f,
                                ),
                            )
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

                    // Live scroll-synced & spring-animated chain dots when Main overflows its viewport!
                    if (showInnerDots) {
                        val liveScrollCols = if (stridePx > 1f) {
                            (mainScrollState.value.toFloat() / stridePx)
                                .coerceIn(0f, (panelIds.size - 1).coerceAtLeast(0).toFloat())
                        } else {
                            0f
                        }
                        val visibleSpanCols = (2f - sidebarProgress).coerceIn(1f, 2f)

                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .padding(bottom = 4.dp),
                        ) {
                            MainChainDots(
                                count = panelIds.size,
                                focusedIndex = locus.mainFocusedIndex,
                                scrollPosition = liveScrollCols,
                                visibleSpan = visibleSpanCols,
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

                if (showInnerDots) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .padding(bottom = 4.dp),
                    ) {
                        MainChainDots(
                            count = panelIds.size,
                            focusedIndex = locus.mainFocusedIndex,
                            scrollPosition = targetLeading.toFloat(),
                            visibleSpan = visibleCount.toFloat(),
                            isCover = false,
                            interactive = false,
                            onSelect = {},
                        )
                    }
                }
            }
        }

        // 2. Quiet right-edge closed-sidebar indicator
        if (locus.sidebarCount > 0 && !locus.sidebarOpen && sidebarProgress < 0.05f) {
            ClosedSidebarRightHandle(
                count = locus.sidebarCount,
                interactive = interactive,
                onOpen = {
                    focusManager?.clearFocus()
                    keyboardController?.hide()
                    store.setSidebarOpen(true)
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(end = 2.dp),
            )
        }

        // 3. Live Right 4u Sidebar — slides smoothly right-to-left with ZERO internal reflow!
        val sbInfo = locus.sidebarInfo
        if (sbInfo != null && sidebarProgress > 0.005f) {
            val openX = pad + slotW + hingeGap
            val slideOffsetDp = (totalW - openX) * (1f - sidebarProgress)

            Box(
                modifier = Modifier
                    .offset { IntOffset((openX + slideOffsetDp).roundToPx(), pad.roundToPx()) }
                    .width(slotW)
                    .height((totalH - pad * 2).coerceAtLeast(100.dp)),
            ) {
                LiveSidebarContent(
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

// =============================================================================
// Shared Live Sidebar Content (Vertical Right Dots + Slim Depth Bar + Card)
// =============================================================================

@Composable
private fun LiveSidebarContent(
    snapshot: AppSnapshot,
    sbInfo: SidebarViewInfoDto,
    isCoverMode: Boolean,
    interactive: Boolean,
    store: CoreStore,
    onCloseCoverSidebar: (() -> Unit)?,
) {
    val activePanel = snapshot.panel(sbInfo.activePanel)
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    Row(
        modifier = Modifier.fillMaxSize(),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight(),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            // Slim monochrome top bar ONLY when depth > 1 OR on Cover sheet (for easy 1-tap close)
            if (sbInfo.depthLen > 1 || isCoverMode) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 2.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (sbInfo.leftParentTitle != null) {
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.Surface)
                                .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                                .then(
                                    if (interactive) {
                                        Modifier.clickable {
                                            focusManager?.clearFocus()
                                            keyboardController?.hide()
                                            store.sidebarBack()
                                        }
                                    } else {
                                        Modifier
                                    }
                                )
                                .padding(horizontal = 10.dp, vertical = 5.dp),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "‹ ${sbInfo.leftParentTitle}",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    } else if (isCoverMode && onCloseCoverSidebar != null) {
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.Surface)
                                .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                                .then(if (interactive) Modifier.clickable { onCloseCoverSidebar() } else Modifier)
                                .padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "‹ Main",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                            )
                        }
                    } else {
                        Spacer(modifier = Modifier.width(1.dp))
                    }

                    // Depth dots
                    if (sbInfo.depthLen > 1) {
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            for (d in 0 until sbInfo.depthLen) {
                                Box(
                                    modifier = Modifier
                                        .size(if (d == sbInfo.depthIndex) 7.dp else 5.dp)
                                        .clip(CircleShape)
                                        .background(
                                            if (d == sbInfo.depthIndex) SuperappColors.Ink else SuperappColors.BorderPreview
                                        )
                                )
                            }
                        }
                    }

                    if (sbInfo.rightChildTitle != null) {
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.Surface)
                                .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                                .then(
                                    if (interactive) {
                                        Modifier.clickable {
                                            focusManager?.clearFocus()
                                            keyboardController?.hide()
                                            store.sidebarForward()
                                        }
                                    } else {
                                        Modifier
                                    }
                                )
                                .padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "${sbInfo.rightChildTitle} ›",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    } else {
                        val activeTab = sbInfo.tabs.firstOrNull { it.isActive }
                        if (activeTab != null && sbInfo.tabs.size > 1) {
                            Text(
                                text = "${activeTab.index + 1}/${sbInfo.tabs.size} · ${activeTab.label}",
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.5.sp,
                                color = SuperappColors.InkMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        } else {
                            Spacer(modifier = Modifier.width(1.dp))
                        }
                    }
                }
            }

            if (activePanel != null) {
                PanelCard(
                    panel = activePanel,
                    isFocused = sbInfo.isFocused,
                    isPreview = false,
                    isCoverMode = isCoverMode,
                    inSidebar = true,
                    interactive = interactive,
                    store = store,
                    onActivatePanel = { store.focusSidebarRegion() },
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                )
            }
        }

        // Vertical monochrome dots on the right side for switching multiple sidebar hierarchies!
        if (sbInfo.tabs.size > 1) {
            Column(
                modifier = Modifier
                    .fillMaxHeight()
                    .width(20.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                for (tab in sbInfo.tabs) {
                    Box(
                        modifier = Modifier
                            .size(20.dp)
                            .clip(CircleShape)
                            .then(
                                if (interactive) {
                                    Modifier.clickable {
                                        focusManager?.clearFocus()
                                        keyboardController?.hide()
                                        store.selectSidebarHierarchy(tab.index)
                                    }
                                } else {
                                    Modifier
                                }
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            modifier = Modifier
                                .width(if (tab.isActive) 6.dp else 5.dp)
                                .height(if (tab.isActive) 18.dp else 6.dp)
                                .clip(RoundedCornerShape(3.dp))
                                .background(
                                    if (tab.isActive) SuperappColors.Ink else SuperappColors.BorderPreview
                                )
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ClosedSidebarRightHandle(
    count: Int,
    interactive: Boolean,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val shape = RoundedCornerShape(topStart = 10.dp, bottomStart = 10.dp)
    var dragAccum by remember { mutableFloatStateOf(0f) }

    Column(
        modifier = modifier
            .clip(shape)
            .background(SuperappColors.Surface)
            .border(1.dp, SuperappColors.Border, shape)
            .then(
                if (interactive) {
                    Modifier
                        .clickable(onClick = onOpen)
                        .pointerInput(Unit) {
                            detectHorizontalDragGestures(
                                onDragStart = { dragAccum = 0f },
                                onHorizontalDrag = { _, d -> dragAccum += d },
                                onDragEnd = {
                                    if (dragAccum < -24f) onOpen()
                                    dragAccum = 0f
                                },
                            )
                        }
                } else {
                    Modifier
                }
            )
            .padding(horizontal = 6.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(5.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            text = "‹",
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = SuperappColors.InkSecondary,
        )
        repeat(count.coerceAtMost(4)) {
            Box(
                modifier = Modifier
                    .size(4.5.dp)
                    .clip(CircleShape)
                    .background(SuperappColors.InkMuted)
            )
        }
    }
}

@Composable
private fun MainChainDots(
    count: Int,
    focusedIndex: Int,
    scrollPosition: Float,
    visibleSpan: Float,
    isCover: Boolean,
    interactive: Boolean,
    onSelect: (Int) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        for (idx in 0 until count) {
            val vis = (minOf(idx + 1f, scrollPosition + visibleSpan) - maxOf(idx.toFloat(), scrollPosition))
                .coerceIn(0f, 1f)
            val focusedAnim by animateFloatAsState(
                targetValue = if (idx == focusedIndex) 1f else 0f,
                animationSpec = spring(
                    dampingRatio = Spring.DampingRatioNoBouncy,
                    stiffness = 520f,
                ),
                label = "chainDotFocus_$idx",
            )

            val dotWidth: Dp
            val dotColor: Color
            if (isCover) {
                // Cover (1×4u): active pill morphs 1:1 with finger drag & animated pager scroll
                dotWidth = 6.dp + 12.dp * vis
                dotColor = lerp(SuperappColors.BorderPreview, SuperappColors.Ink, vis)
            } else {
                // Inner (2×4u / 1×4u w/ Sidebar): visible columns morph 1:1 with horizontal scroll,
                // focused column spring-animates to full Ink emphasis (and stays subtly tinted if scrolled off)
                dotWidth = 6.dp + 8.dp * vis + 3.dp * (vis * focusedAnim) + 1.dp * ((1f - vis) * focusedAnim)
                val scrollTint = lerp(SuperappColors.BorderPreview, SuperappColors.InkMuted, vis)
                val focusTint = lerp(SuperappColors.InkSecondary, SuperappColors.Ink, vis)
                dotColor = lerp(scrollTint, focusTint, focusedAnim)
            }

            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(6.dp))
                    .then(if (interactive) Modifier.clickable { onSelect(idx) } else Modifier)
                    .padding(horizontal = 4.dp, vertical = 4.dp),
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    modifier = Modifier
                        .width(dotWidth)
                        .height(5.dp)
                        .clip(RoundedCornerShape(3.dp))
                        .background(dotColor),
                )
            }
        }
    }
}

@Composable
private fun EmptyMainStageCard(
    hasSidebar: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val shape = RoundedCornerShape(SuperappDimens.CardCorner)
    Box(
        modifier = Modifier
            .fillMaxSize()
            .clip(shape)
            .background(SuperappColors.SurfacePreview)
            .border(1.dp, SuperappColors.Border, shape),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
            modifier = Modifier.padding(24.dp),
        ) {
            Text(
                text = "EMPTY MAIN STAGE",
                fontFamily = SuperappColors.Mono,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = 1.sp,
                color = SuperappColors.InkMuted,
            )
            Text(
                text = "Panels live in this Locus's sidebar.",
                fontSize = 13.5.sp,
                color = SuperappColors.InkSecondary,
            )
            if (interactive) {
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    MonochromePillButton(
                        label = "Launch",
                        strong = true,
                        onClick = { store.setOverlay("Launcher") },
                    )
                    if (hasSidebar) {
                        MonochromePillButton(
                            label = "Move Sidebar Here",
                            strong = false,
                            onClick = { store.moveSidebarToMain() },
                        )
                    }
                }
            }
        }
    }
}

@Composable
fun MonochromePillButton(
    label: String,
    strong: Boolean,
    alert: Boolean = false,
    enabled: Boolean = true,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val shape = RoundedCornerShape(SuperappDimens.PillCorner)
    val bg = when {
        !enabled -> Color.Transparent
        alert -> SuperappColors.AlertSoft
        strong -> SuperappColors.Ink
        else -> SuperappColors.InsetBg
    }
    val border = when {
        !enabled -> SuperappColors.BorderSubtle
        alert -> SuperappColors.Alert.copy(alpha = 0.4f)
        strong -> SuperappColors.Ink
        else -> SuperappColors.Border
    }
    val fg = when {
        !enabled -> SuperappColors.InkMuted.copy(alpha = 0.45f)
        alert -> SuperappColors.Alert
        strong -> SuperappColors.InkInverse
        else -> SuperappColors.Ink
    }

    Box(
        modifier = modifier
            .clip(shape)
            .background(bg)
            .border(1.dp, border, shape)
            .then(if (enabled) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = fg,
            fontSize = 12.5.sp,
            fontWeight = if (strong || alert) FontWeight.SemiBold else FontWeight.Medium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
