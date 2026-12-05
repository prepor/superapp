/**
 * Galaxy Fold 8 Cover Screen stage (`1 × 4u` slot).
 *
 * Uses a keyed `HorizontalPager` across the Main linear hierarchy, deferred
 * `State<Float>` sidebar slide (zero per-frame Main recompositions), and a flush
 * `14dp` outer-edge swipe strip to dismiss the full-width Sidebar sheet without
 * intersecting inner buttons or list rows.
 */
package dev.superapp.v2

import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop

@Composable
internal fun CoverLocusStage(
    snapshot: AppSnapshot,
    locus: LocusDto,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val pad = SuperappDimens.OuterPadding
    val density = LocalDensity.current
    val panelIds = locus.mainPanelIds
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    val sidebarProgressState = animateFloatAsState(
        targetValue = if (locus.sidebarOpen && locus.sidebarInfo != null) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 520f,
        ),
        label = "coverSidebarSpring",
    )
    val showClosedHandle by remember(locus.sidebarCount, locus.sidebarOpen) {
        derivedStateOf { locus.sidebarCount > 0 && !locus.sidebarOpen && sidebarProgressState.value < 0.05f }
    }
    val showSidebarSheet by remember {
        derivedStateOf { sidebarProgressState.value > 0.005f }
    }
    val edgeDismissThresholdPx = with(density) { 40.dp.toPx() }
    val latestEdgeThresholdPx by rememberUpdatedState(edgeDismissThresholdPx)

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
                    var programmaticTarget by remember { mutableStateOf<Int?>(null) }

                    LaunchedEffect(targetPage, panelIds.size) {
                        if (pagerState.currentPage != targetPage && targetPage < panelIds.size) {
                            programmaticTarget = targetPage
                            try {
                                pagerState.animateScrollToPage(targetPage)
                            } finally {
                                programmaticTarget = null
                            }
                        }
                    }
                    LaunchedEffect(pagerState) {
                        snapshotFlow { pagerState.settledPage }
                            .distinctUntilChanged()
                            .drop(1)
                            .collect { settled ->
                                val pending = programmaticTarget
                                if (pending != null && settled != pending) {
                                    return@collect
                                }
                                if (settled != latestFocusedIdx && settled < latestCount) {
                                    focusManager?.clearFocus()
                                    keyboardController?.hide()
                                    store.focusMainIndex(settled)
                                }
                                // Pause & release any playing media panel swiped offscreen in Cover mode!
                                val playingPid = store.filesMediaCoordinator.activePlayingPanelId()
                                if (playingPid != null) {
                                    val playingIdx = panelIds.indexOf(playingPid)
                                    if (playingIdx >= 0 && playingIdx != settled) {
                                        store.filesPauseMediaOffscreen(playingPid)
                                    }
                                }
                            }
                    }

                    Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                        HorizontalPager(
                            state = pagerState,
                            key = { idx -> panelIds.getOrNull(idx) ?: -(idx.toLong() + 1L) },
                            pageSpacing = 10.dp,
                            modifier = Modifier.fillMaxSize(),
                        ) { pageIdx ->
                            val pid = panelIds.getOrNull(pageIdx) ?: return@HorizontalPager
                            val pv = snapshot.panel(pid) ?: return@HorizontalPager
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

                    if (panelIds.size > 1) {
                        val maxPageF = (panelIds.size - 1).coerceAtLeast(0).toFloat()
                        MainChainDots(
                            count = panelIds.size,
                            focusedIndex = locus.mainFocusedIndex,
                            scrollPositionProvider = {
                                (pagerState.currentPage + pagerState.currentPageOffsetFraction)
                                    .coerceIn(0f, maxPageF)
                            },
                            visibleSpanProvider = { 1f },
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
                    val clampedPos = locus.mainFocusedIndex.coerceIn(0, panelIds.lastIndex).toFloat()
                    MainChainDots(
                        count = panelIds.size,
                        focusedIndex = locus.mainFocusedIndex,
                        scrollPositionProvider = { clampedPos },
                        visibleSpanProvider = { 1f },
                        isCover = true,
                        interactive = false,
                        onSelect = {},
                    )
                }
            }
        }

        // 2. Closed Sidebar quiet right-edge indicator & swipe-in handle
        if (showClosedHandle) {
            ClosedSidebarRightHandle(
                count = locus.sidebarCount,
                interactive = interactive,
                onOpen = {
                    focusManager?.clearFocus()
                    keyboardController?.hide()
                    store.setSidebarOpen(open = true, focus = true)
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(end = 2.dp),
            )
        }

        // 3. Full-width Right-to-Left Slide-In Sidebar Sheet on Cover screen
        val sbInfo = locus.sidebarInfo
        val canCloseCoverSidebar = panelIds.isNotEmpty()
        if (sbInfo != null && showSidebarSheet) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .drawBehind {
                        val scrimAlpha = (0.28f * sidebarProgressState.value).coerceIn(0f, 0.28f)
                        drawRect(SuperappColors.Ink.copy(alpha = scrimAlpha))
                    }
                    .then(
                        if (interactive && canCloseCoverSidebar) {
                            Modifier.clickable {
                                focusManager?.clearFocus()
                                keyboardController?.hide()
                                store.setSidebarOpen(open = false, focus = false)
                            }
                        } else {
                            Modifier
                        }
                    ),
            )

            val hasMultiSidebar = sbInfo.tabs.size > 1
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer {
                        translationX = (1f - sidebarProgressState.value) * fullWidthPx
                    }
                    .drawBehind {
                        val p = sidebarProgressState.value.coerceIn(0f, 1f)
                        if (p > 0.01f) {
                            val shadowW = 24.dp.toPx()
                            drawRect(
                                brush = Brush.horizontalGradient(
                                    colors = listOf(
                                        Color.Transparent,
                                        Color.Black.copy(alpha = 0.05f * p),
                                        Color.Black.copy(alpha = 0.16f * p),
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
                    },
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(
                            start = pad,
                            top = pad,
                            bottom = pad,
                            end = if (hasMultiSidebar) 0.dp else pad,
                        ),
                ) {
                    LiveSidebarContent(
                        locusId = locus.id,
                        snapshot = snapshot,
                        sbInfo = sbInfo,
                        isCoverMode = true,
                        interactive = interactive,
                        store = store,
                        onCloseCoverSidebar = if (canCloseCoverSidebar) {
                            {
                                focusManager?.clearFocus()
                                keyboardController?.hide()
                                store.setSidebarOpen(open = false, focus = false)
                            }
                        } else {
                            null
                        },
                    )
                }

                // Flush outer left-edge swipe strip (0..14dp) outside padded content so it
                // never blocks `‹ Main` or list rows inside the Sidebar.
                if (interactive && canCloseCoverSidebar) {
                    var edgeDrag by remember { mutableFloatStateOf(0f) }
                    Box(
                        modifier = Modifier
                            .align(Alignment.CenterStart)
                            .width(14.dp)
                            .fillMaxHeight()
                            .pointerInput(locus.id) {
                                detectHorizontalDragGestures(
                                    onDragStart = { edgeDrag = 0f },
                                    onHorizontalDrag = { _, d -> edgeDrag += d },
                                    onDragEnd = {
                                        if (edgeDrag > latestEdgeThresholdPx) {
                                            focusManager?.clearFocus()
                                            keyboardController?.hide()
                                            store.setSidebarOpen(open = false, focus = false)
                                        }
                                        edgeDrag = 0f
                                    },
                                    onDragCancel = { edgeDrag = 0f },
                                )
                            },
                    )
                }
            }
        }
    }
}
