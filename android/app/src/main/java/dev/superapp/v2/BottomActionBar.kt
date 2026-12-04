/**
 * Single-row thumb-friendly Bottom Action Bar — the ONLY persistent bar on Fold 8.
 *
 * Left: scrollable panel action pills (omits desktop-only `list.open` and width resize;
 * disabled while a modal overlay is open).
 * Right thumb cluster: Global Alerts (actionable/errors with message & dismiss `×`),
 * Sidebar dots toggle, `1/N` Locus/Overview pill (`0ms` tap, long-press MRU preview,
 * swipe-up instant MRU ping-pong, horizontal swipe sibling Loci), and `+` Launcher /
 * long-press System sheet.
 */
package dev.superapp.v2

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs

@OptIn(ExperimentalFoundationApi::class)
@Composable
fun BottomActionBar(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
    onOpenMruSwitcher: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val locus = snapshot.currentLocus()
    val footer = snapshot.footer
    val focusedId = snapshot.focusedPanelId
    val previewId = snapshot.previewPanelId
    val isFullscreen = snapshot.fullscreenPanelId != null
    val modalOpen = snapshot.overlay != "None"

    // Omit desktop-only and undo/redo actions on touch mobile:
    // - `list.open` ("Open" / "Query" / "Inspect") is redundant with tapping any list row.
    // - `width.narrow` / `width.widen` are superseded by the Galaxy Fold 8 4u / 2×4u grid.
    // - `*.undo` / `*.redo` pills clutter touch editing surfaces.
    val focusedActions = remember(footer.focusedActions) {
        footer.focusedActions.filter {
            it.id != "list.open" &&
                it.id != "width.narrow" &&
                it.id != "width.widen" &&
                !it.id.endsWith(".undo") &&
                !it.id.endsWith(".redo")
        }
    }
    val previewActions = remember(footer.previewActions) {
        footer.previewActions.filter {
            it.id != "list.open" &&
                it.id != "width.narrow" &&
                it.id != "width.widen" &&
                !it.id.endsWith(".undo") &&
                !it.id.endsWith(".redo")
        }
    }
    val showPreviewActions = fold.isInner && !isFullscreen && footer.hasPreview && previewActions.isNotEmpty() && locus?.sidebarOpen != true

    val actionsScrollState = rememberScrollState()
    LaunchedEffect(focusedId, snapshot.overviewOpen) {
        actionsScrollState.scrollTo(0)
    }

    fun dismissSoftInput() {
        focusManager.clearFocus()
        keyboardController?.hide()
    }

    val latestDismissSoftInput by rememberUpdatedState(::dismissSoftInput)
    val latestModalOpen by rememberUpdatedState(modalOpen)
    val swipeThresholdPx = with(density) { 28.dp.toPx() }
    val latestSwipeThresholdPx by rememberUpdatedState(swipeThresholdPx)

    Box(
        modifier = modifier
            .fillMaxWidth()
            .background(SuperappColors.FooterBg),
    ) {
        // Crisp top hairline (thickens to 2dp solid Ink in Fullscreen to frame the solo stage)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(if (isFullscreen) 2.dp else 1.dp)
                .background(if (isFullscreen) SuperappColors.Ink else SuperappColors.Border)
                .align(Alignment.TopCenter),
        )

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(SuperappDimens.BottomBarHeight)
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Left: Horizontally scrollable panel actions
            Row(
                modifier = Modifier
                    .weight(1f)
                    .horizontalScroll(actionsScrollState),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (snapshot.overviewOpen) {
                    MonochromePillButton(
                        label = "Done",
                        strong = true,
                        enabled = !modalOpen,
                        onClick = { store.setOverviewOpen(false) },
                        modifier = Modifier.height(36.dp),
                    )
                    MonochromePillButton(
                        label = "+ New Locus",
                        strong = false,
                        enabled = !modalOpen,
                        onClick = { store.setOverlay("Launcher") },
                        modifier = Modifier.height(36.dp),
                    )
                } else {
                    for (act in focusedActions) {
                        MonochromePillButton(
                            label = act.label,
                            strong = act.tone == "strong",
                            alert = act.tone == "alert",
                            enabled = act.enabled && !modalOpen,
                            onClick = {
                                if (act.id == "list.filter") {
                                    keyboardController?.show()
                                } else {
                                    dismissSoftInput()
                                }
                                if (focusedId != null) {
                                    store.runPanelAction(focusedId, act.id)
                                }
                            },
                            modifier = Modifier.height(36.dp),
                        )
                    }
                    if (showPreviewActions) {
                        Box(
                            modifier = Modifier
                                .padding(horizontal = 4.dp)
                                .width(1.dp)
                                .height(20.dp)
                                .background(SuperappColors.Border),
                        )
                        Text(
                            text = "›",
                            fontSize = 13.sp,
                            color = SuperappColors.InkMuted,
                            modifier = Modifier.padding(end = 2.dp),
                        )
                        for (act in previewActions) {
                            MonochromePillButton(
                                label = act.label,
                                strong = act.tone == "strong",
                                alert = act.tone == "alert",
                                enabled = act.enabled && !modalOpen,
                                onClick = {
                                    if (act.id == "list.filter") {
                                        keyboardController?.show()
                                    } else {
                                        dismissSoftInput()
                                    }
                                    if (previewId != null) {
                                        store.runPanelAction(previewId, act.id)
                                    }
                                },
                                modifier = Modifier.height(36.dp),
                            )
                        }
                    }
                }
            }

            // Hairline separator before right thumb cluster
            Box(
                modifier = Modifier
                    .width(1.dp)
                    .height(22.dp)
                    .background(SuperappColors.Border),
            )

            // Right thumb cluster:
            // - Swipe left/right -> instant sibling Locus cycle (0ms!)
            // - Swipe up -> instant recent Locus MRU ping-pong (touch twin of single Ctrl+Tab, 0ms!)
            var dockDragX by remember { mutableFloatStateOf(0f) }
            var dockDragY by remember { mutableFloatStateOf(0f) }
            Row(
                modifier = Modifier.pointerInput(Unit) {
                    detectDragGestures(
                        onDragStart = {
                            dockDragX = 0f
                            dockDragY = 0f
                        },
                        onDrag = { _, dragAmount ->
                            dockDragX += dragAmount.x
                            dockDragY += dragAmount.y
                        },
                        onDragEnd = {
                            val thresh = latestSwipeThresholdPx
                            if (!latestModalOpen) {
                                val absX = abs(dockDragX)
                                val absY = abs(dockDragY)
                                if (dockDragY < -thresh && absY > absX) {
                                    latestDismissSoftInput()
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    store.switchToRecentLocus()
                                } else if (dockDragX < -thresh && absX > absY) {
                                    latestDismissSoftInput()
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    store.stepActiveLocus(forward = true)
                                } else if (dockDragX > thresh && absX > absY) {
                                    latestDismissSoftInput()
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    store.stepActiveLocus(forward = false)
                                }
                            }
                            dockDragX = 0f
                            dockDragY = 0f
                        },
                        onDragCancel = {
                            dockDragX = 0f
                            dockDragY = 0f
                        },
                    )
                },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                // 1. Global Errors / Actionable Alerts ONLY (never text toasts!)
                if (footer.globalAlerts.isNotEmpty()) {
                    val alert = footer.globalAlerts.last()
                    val isErr = alert.tone == "alert"
                    val alertShape = RoundedCornerShape(8.dp)
                    Row(
                        modifier = Modifier
                            .height(36.dp)
                            .clip(alertShape)
                            .background(if (isErr) SuperappColors.AlertSoft else SuperappColors.InsetBg)
                            .border(
                                1.dp,
                                if (isErr) SuperappColors.Alert.copy(alpha = 0.45f) else SuperappColors.Border,
                                alertShape,
                            )
                            .padding(start = 8.dp, end = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .clickable {
                                    dismissSoftInput()
                                    store.triggerGlobalAlert(alert.id)
                                }
                                .padding(vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(if (isErr) SuperappColors.Alert else SuperappColors.Ink),
                            )
                            if (fold.isInner) {
                                Text(
                                    text = alert.message,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = if (isErr) SuperappColors.Alert else SuperappColors.Ink,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.widthIn(max = 140.dp),
                                )
                            }
                            Text(
                                text = if (footer.globalAlerts.size > 1) {
                                    "${alert.actionLabel} (${footer.globalAlerts.size})"
                                } else {
                                    alert.actionLabel
                                },
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (isErr) SuperappColors.Alert else SuperappColors.Ink,
                                maxLines = 1,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .size(26.dp)
                                .clip(CircleShape)
                                .clickable { store.dismissGlobalAlert(alert.id) },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "×",
                                fontSize = 13.sp,
                                fontWeight = FontWeight.Medium,
                                color = if (isErr) SuperappColors.Alert else SuperappColors.InkMuted,
                            )
                        }
                    }
                }

                // 1.5. Fullscreen Indicator / Toggle Pill (inverted Ink pill while active;
                // compact ⤢ toggle on Fold Inner when not in Fullscreen or Overview)
                if (isFullscreen) {
                    val fsShape = RoundedCornerShape(8.dp)
                    Row(
                        modifier = Modifier
                            .height(36.dp)
                            .clip(fsShape)
                            .background(SuperappColors.Ink)
                            .border(1.dp, SuperappColors.Ink, fsShape)
                            .clickable {
                                dismissSoftInput()
                                store.exitFullscreen()
                            }
                            .padding(horizontal = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Text(
                            text = if (fold.isInner) "FULLSCREEN" else "FULL",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.InkInverse,
                            maxLines = 1,
                        )
                        Text(
                            text = "×",
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = SuperappColors.InkInverse.copy(alpha = 0.8f),
                            maxLines = 1,
                        )
                    }
                } else if (fold.isInner && !snapshot.overviewOpen) {
                    val fsShape = RoundedCornerShape(8.dp)
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(fsShape)
                            .background(SuperappColors.InsetBg)
                            .border(1.dp, SuperappColors.Border, fsShape)
                            .clickable {
                                dismissSoftInput()
                                store.toggleFullscreen()
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "⤢",
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                            color = SuperappColors.Ink,
                        )
                    }
                }

                // 2. Sidebar Toggle Pill (with live hierarchy dot indicators)
                val sbCount = locus?.sidebarCount ?: 0
                val sbOpen = locus?.sidebarOpen == true
                val canToggleSidebar = !sbOpen || locus.mainPanelIds.isNotEmpty()
                if (sbCount > 0 || sbOpen) {
                    val sbShape = RoundedCornerShape(8.dp)
                    Row(
                        modifier = Modifier
                            .height(36.dp)
                            .clip(sbShape)
                            .background(if (sbOpen) SuperappColors.Ink else SuperappColors.InsetBg)
                            .border(
                                1.dp,
                                if (sbOpen) SuperappColors.Ink else SuperappColors.Border,
                                sbShape,
                            )
                            .then(
                                if (canToggleSidebar) {
                                    Modifier.clickable {
                                        dismissSoftInput()
                                        if (sbOpen) {
                                            store.setSidebarOpen(open = false, focus = false)
                                        } else {
                                            store.setSidebarOpen(open = true, focus = fold.isCover)
                                        }
                                    }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(horizontal = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (canToggleSidebar) {
                            Text(
                                text = if (sbOpen) "›" else "‹",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (sbOpen) SuperappColors.InkInverse else SuperappColors.Ink,
                            )
                        }
                        repeat(sbCount.coerceIn(1, 3)) {
                            Box(
                                modifier = Modifier
                                    .size(4.5.dp)
                                    .clip(CircleShape)
                                    .background(
                                        if (sbOpen) SuperappColors.InkInverse else SuperappColors.InkSecondary
                                    ),
                            )
                        }
                    }
                }

                // 3. `1/3` Locus / Overview / MRU Switcher Pill
                // NO onDoubleClick — eliminates Android's 300ms double-tap wait so Overview opens at 0ms!
                val ovShape = RoundedCornerShape(8.dp)
                val locusBadge = "${snapshot.activeLocus + 1}/${snapshot.loci.size.coerceAtLeast(1)}"
                Box(
                    modifier = Modifier
                        .height(36.dp)
                        .clip(ovShape)
                        .background(if (snapshot.overviewOpen) SuperappColors.Ink else SuperappColors.InsetBg)
                        .border(
                            1.dp,
                            if (snapshot.overviewOpen) SuperappColors.Ink else SuperappColors.Border,
                            ovShape,
                        )
                        .combinedClickable(
                            onClick = {
                                dismissSoftInput()
                                store.toggleOverview()
                            },
                            onLongClick = {
                                dismissSoftInput()
                                haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                onOpenMruSwitcher()
                            },
                        )
                        .padding(horizontal = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = locusBadge,
                        fontFamily = SuperappColors.Mono,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (snapshot.overviewOpen) SuperappColors.InkInverse else SuperappColors.Ink,
                    )
                }

                // 4. `+` Launcher / `?` System Sheet Button
                val plusShape = RoundedCornerShape(8.dp)
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(plusShape)
                        .background(if (modalOpen) SuperappColors.Ink else SuperappColors.InsetBg)
                        .border(
                            1.dp,
                            if (modalOpen) SuperappColors.Ink else SuperappColors.Border,
                            plusShape,
                        )
                        .combinedClickable(
                            onClick = {
                                dismissSoftInput()
                                store.setOverlay(if (snapshot.overlay == "Launcher") "None" else "Launcher")
                            },
                            onLongClick = {
                                dismissSoftInput()
                                haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                store.setOverlay(if (snapshot.overlay == "Help") "None" else "Help")
                            },
                        ),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "+",
                        fontSize = 17.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (modalOpen) SuperappColors.InkInverse else SuperappColors.Ink,
                    )
                }
            }
        }
    }
}
