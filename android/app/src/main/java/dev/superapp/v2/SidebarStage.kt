/**
 * Live Sidebar hierarchy stack renderer for Galaxy Fold 8 (Cover full-width sheet
 * and Inner right `4u` slot).
 *
 * Uses a keyed `VerticalPager(userScrollEnabled = false)` driven 1:1 exclusively by
 * an isolated flush right-edge `28dp` vertical dots rail with cancel-safe snap jobs,
 * dp-scaled velocity thresholds, and weighted truncating parent/child pills.
 */
package dev.superapp.v2

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.DraggableState
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.VerticalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.roundToInt

@Composable
internal fun LiveSidebarContent(
    locusId: Long,
    snapshot: AppSnapshot,
    sbInfo: SidebarViewInfoDto,
    isCoverMode: Boolean,
    interactive: Boolean,
    store: CoreStore,
    onCloseCoverSidebar: (() -> Unit)?,
) {
    val activePanel = snapshot.panel(sbInfo.activePanel)
    val density = LocalDensity.current
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    val haptics = if (interactive) LocalHapticFeedback.current else null
    val activeTabIdx = sbInfo.tabs.indexOfFirst { it.isActive }.coerceIn(0, (sbInfo.tabs.size - 1).coerceAtLeast(0))

    if (interactive && sbInfo.tabs.size > 1) {
        key(locusId) {
            val sbPagerState = rememberPagerState(
                initialPage = activeTabIdx,
                pageCount = { sbInfo.tabs.size },
            )
            val scope = rememberCoroutineScope()
            var isRailDragging by remember { mutableStateOf(false) }
            var animJob by remember { mutableStateOf<Job?>(null) }
            var lastDetentPage by remember { mutableIntStateOf(activeTabIdx) }
            val latestActiveTabIdx by rememberUpdatedState(activeTabIdx)
            val latestTabCount by rememberUpdatedState(sbInfo.tabs.size)
            val flingVelocityPx = with(density) { 260.dp.toPx() }
            val latestFlingVelocityPx by rememberUpdatedState(flingVelocityPx)

            LaunchedEffect(activeTabIdx, sbInfo.tabs.size) {
                if (!isRailDragging && activeTabIdx < sbInfo.tabs.size) {
                    val off = abs(sbPagerState.currentPageOffsetFraction)
                    if (sbPagerState.currentPage != activeTabIdx || off > 0.005f) {
                        animJob?.cancel()
                        animJob = scope.launch {
                            sbPagerState.animateScrollToPage(
                                page = activeTabIdx,
                                animationSpec = spring(
                                    dampingRatio = Spring.DampingRatioNoBouncy,
                                    stiffness = 460f,
                                ),
                            )
                        }
                    }
                }
            }

            val railDraggableState = rememberDraggableState { delta ->
                sbPagerState.dispatchRawDelta(-delta)
                val approx = (sbPagerState.currentPage + sbPagerState.currentPageOffsetFraction)
                    .roundToInt()
                    .coerceIn(0, (latestTabCount - 1).coerceAtLeast(0))
                if (approx != lastDetentPage) {
                    lastDetentPage = approx
                    haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                }
            }

            Row(
                modifier = Modifier.fillMaxSize(),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                // Live VerticalPager across Sidebar hierarchies (scroll disabled on card so panel
                // content scrolls normally; driven 1:1 ONLY by the right-edge vertical dots rail!)
                VerticalPager(
                    state = sbPagerState,
                    key = { idx -> sbInfo.tabs.getOrNull(idx)?.id ?: -(idx.toLong() + 1L) },
                    userScrollEnabled = false,
                    pageSpacing = 10.dp,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight(),
                ) { pageIdx ->
                    val tab = sbInfo.tabs.getOrNull(pageIdx)
                    val pid = tab?.activePanelId?.takeIf { it != 0L }
                        ?: if (pageIdx == activeTabIdx) sbInfo.activePanel else 0L
                    val pagePanel = if (pid != 0L) snapshot.panel(pid) else null
                    val isCurrent = pageIdx == activeTabIdx

                    SidebarHierarchyPage(
                        panel = pagePanel,
                        isFocused = sbInfo.isFocused && isCurrent,
                        depthIndex = tab?.depthIndex ?: sbInfo.depthIndex,
                        depthLen = tab?.depth ?: sbInfo.depthLen,
                        leftParentTitle = tab?.leftParentTitle ?: if (isCurrent) sbInfo.leftParentTitle else null,
                        rightChildTitle = tab?.rightChildTitle ?: if (isCurrent) sbInfo.rightChildTitle else null,
                        tabIndex = pageIdx,
                        tabCount = sbInfo.tabs.size,
                        tabLabel = tab?.label ?: "",
                        isCoverMode = isCoverMode,
                        interactive = isCurrent,
                        store = store,
                        onCloseCoverSidebar = onCloseCoverSidebar,
                    )
                }

                // Isolated dots rail composable so 120Hz pager-offset updates never recompose VerticalPager!
                val maxTabF = (sbInfo.tabs.size - 1).coerceAtLeast(0).toFloat()
                SidebarVerticalDotsRail(
                    tabs = sbInfo.tabs,
                    isRailDragging = isRailDragging,
                    draggableState = railDraggableState,
                    liveVerticalPosProvider = {
                        (sbPagerState.currentPage + sbPagerState.currentPageOffsetFraction)
                            .coerceIn(0f, maxTabF)
                    },
                    onDragStarted = {
                        animJob?.cancel()
                        animJob = null
                        isRailDragging = true
                        lastDetentPage = latestActiveTabIdx
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                    },
                    onDragStopped = { velocity ->
                        val exactPos = sbPagerState.currentPage + sbPagerState.currentPageOffsetFraction
                        val velThresh = latestFlingVelocityPx
                        val targetPage = when {
                            velocity < -velThresh -> ceil(exactPos.toDouble()).toInt()
                            velocity > velThresh -> floor(exactPos.toDouble()).toInt()
                            else -> exactPos.roundToInt()
                        }.coerceIn(0, (latestTabCount - 1).coerceAtLeast(0))

                        if (targetPage != latestActiveTabIdx) {
                            isRailDragging = false
                            haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            store.selectSidebarHierarchy(targetPage)
                        } else {
                            animJob?.cancel()
                            animJob = scope.launch {
                                try {
                                    sbPagerState.animateScrollToPage(
                                        page = targetPage,
                                        animationSpec = spring(
                                            dampingRatio = Spring.DampingRatioNoBouncy,
                                            stiffness = 460f,
                                        ),
                                    )
                                } finally {
                                    isRailDragging = false
                                }
                            }
                        }
                    },
                    onSelectTab = { tabIdx ->
                        animJob?.cancel()
                        animJob = null
                        isRailDragging = false
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                        haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        store.selectSidebarHierarchy(tabIdx)
                    },
                )
            }
        }
    } else {
        // Single hierarchy OR non-interactive Overview/MRU miniature -> zero pager overhead
        Row(
            modifier = Modifier.fillMaxSize(),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val activeTab = sbInfo.tabs.getOrNull(activeTabIdx)
            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight(),
            ) {
                SidebarHierarchyPage(
                    panel = activePanel,
                    isFocused = sbInfo.isFocused,
                    depthIndex = sbInfo.depthIndex,
                    depthLen = sbInfo.depthLen,
                    leftParentTitle = sbInfo.leftParentTitle,
                    rightChildTitle = sbInfo.rightChildTitle,
                    tabIndex = activeTabIdx,
                    tabCount = sbInfo.tabs.size,
                    tabLabel = activeTab?.label ?: "",
                    isCoverMode = isCoverMode,
                    interactive = interactive,
                    store = store,
                    onCloseCoverSidebar = onCloseCoverSidebar,
                )
            }

            if (sbInfo.tabs.size > 1) {
                Column(
                    modifier = Modifier
                        .fillMaxHeight()
                        .width(24.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    for (tab in sbInfo.tabs) {
                        Box(
                            modifier = Modifier
                                .width(if (tab.isActive) 6.dp else 5.dp)
                                .height(if (tab.isActive) 18.dp else 6.dp)
                                .clip(RoundedCornerShape(3.dp))
                                .background(
                                    if (tab.isActive) SuperappColors.Ink else SuperappColors.BorderPreview
                                ),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SidebarVerticalDotsRail(
    tabs: List<SidebarTabDto>,
    isRailDragging: Boolean,
    draggableState: DraggableState,
    liveVerticalPosProvider: () -> Float,
    onDragStarted: () -> Unit,
    onDragStopped: (Float) -> Unit,
    onSelectTab: (Int) -> Unit,
) {
    val liveVerticalPos = liveVerticalPosProvider()
    Box(
        modifier = Modifier
            .fillMaxHeight()
            .width(28.dp)
            .clip(RoundedCornerShape(topStart = 10.dp, bottomStart = 10.dp))
            .background(
                if (isRailDragging) SuperappColors.Ink.copy(alpha = 0.06f) else Color.Transparent
            )
            .draggable(
                orientation = Orientation.Vertical,
                state = draggableState,
                onDragStarted = { onDragStarted() },
                onDragStopped = { velocity -> onDragStopped(velocity) },
            ),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            for (tab in tabs) {
                val vis = (1f - abs(tab.index - liveVerticalPos)).coerceIn(0f, 1f)
                val dotHeight = 6.dp + 14.dp * vis
                val dotWidth = 5.dp + 1.dp * vis
                val dotColor = lerp(SuperappColors.BorderPreview, SuperappColors.Ink, vis)

                Box(
                    modifier = Modifier
                        .size(24.dp)
                        .clip(CircleShape)
                        .clickable { onSelectTab(tab.index) },
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        modifier = Modifier
                            .width(dotWidth)
                            .height(dotHeight)
                            .clip(RoundedCornerShape(3.dp))
                            .background(dotColor),
                    )
                }
            }
        }
    }
}

@Composable
private fun SidebarHierarchyPage(
    panel: PanelViewDto?,
    isFocused: Boolean,
    depthIndex: Int,
    depthLen: Int,
    leftParentTitle: String?,
    rightChildTitle: String?,
    tabIndex: Int,
    tabCount: Int,
    tabLabel: String,
    isCoverMode: Boolean,
    interactive: Boolean,
    store: CoreStore,
    onCloseCoverSidebar: (() -> Unit)?,
) {
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null

    Column(
        modifier = Modifier.fillMaxSize(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        // Slim monochrome top bar ONLY when depth > 1 OR on Cover sheet (for easy 1-tap return to Main)
        if (depthLen > 1 || isCoverMode) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier.weight(1f),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    if (leftParentTitle != null) {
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
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "‹ $leftParentTitle",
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
                                maxLines = 1,
                            )
                        }
                    }
                }

                if (depthLen > 1) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        for (d in 0 until depthLen) {
                            val activeDot by animateFloatAsState(
                                targetValue = if (d == depthIndex) 1f else 0f,
                                animationSpec = spring(
                                    dampingRatio = Spring.DampingRatioNoBouncy,
                                    stiffness = 520f,
                                ),
                                label = "sbDepthDot_$d",
                            )
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(6.dp))
                                    .then(
                                        if (interactive) {
                                            Modifier.clickable {
                                                focusManager?.clearFocus()
                                                keyboardController?.hide()
                                                store.focusSidebarDepth(d)
                                            }
                                        } else {
                                            Modifier
                                        }
                                    )
                                    .padding(horizontal = 4.dp, vertical = 5.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Box(
                                    modifier = Modifier
                                        .width(5.dp + 8.dp * activeDot)
                                        .height(5.dp)
                                        .clip(RoundedCornerShape(3.dp))
                                        .background(lerp(SuperappColors.BorderPreview, SuperappColors.Ink, activeDot)),
                                )
                            }
                        }
                    }
                }

                Box(
                    modifier = Modifier.weight(1f),
                    contentAlignment = Alignment.CenterEnd,
                ) {
                    if (rightChildTitle != null) {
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
                                text = "$rightChildTitle ›",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    } else if (tabCount > 1 && tabLabel.isNotEmpty()) {
                        Text(
                            text = "${tabIndex + 1}/$tabCount · $tabLabel",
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

        if (panel != null) {
            if (interactive) {
                AnimatedContent(
                    targetState = Triple(depthIndex, panel.id, panel),
                    contentKey = { (dIdx, pid, _) -> Pair(dIdx, pid) },
                    transitionSpec = {
                        val forward = targetState.first >= initialState.first
                        val spec = spring<IntOffset>(
                            dampingRatio = Spring.DampingRatioNoBouncy,
                            stiffness = 520f,
                        )
                        if (forward) {
                            slideInHorizontally(spec) { w -> w } togetherWith
                                slideOutHorizontally(spec) { w -> -w }
                        } else {
                            slideInHorizontally(spec) { w -> -w } togetherWith
                                slideOutHorizontally(spec) { w -> w }
                        }
                    },
                    label = "sidebarHorizontalDepthSlide",
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                ) { (_, _, animatedPanel) ->
                    PanelCard(
                        panel = animatedPanel,
                        isFocused = isFocused,
                        isPreview = false,
                        isCoverMode = isCoverMode,
                        inSidebar = true,
                        interactive = true,
                        store = store,
                        onActivatePanel = { store.focusSidebarRegion() },
                        modifier = Modifier.fillMaxSize(),
                    )
                }
            } else {
                PanelCard(
                    panel = panel,
                    isFocused = isFocused,
                    isPreview = false,
                    isCoverMode = isCoverMode,
                    inSidebar = true,
                    interactive = false,
                    store = store,
                    onActivatePanel = { store.focusSidebarRegion() },
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                )
            }
        }
    }
}
