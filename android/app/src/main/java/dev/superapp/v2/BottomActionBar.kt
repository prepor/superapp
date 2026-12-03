/**
 * Single-row thumb-friendly Bottom Action Bar — the ONLY persistent bar on Fold 8.
 *
 * Left: scrollable panel action pills (omits desktop-only `list.open` and width resize).
 * Right thumb cluster: Global Alerts (actionable/errors only), Sidebar dots toggle,
 * `1/N` Locus/Overview pill (`0ms` tap without double-click delay, long-press MRU
 * preview, swipe-up instant MRU ping-pong, swipe left/right sibling Loci), and `+`
 * Launcher / long-press System sheet.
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs

/**
 * Single-Row Thumb-Friendly Bottom Action Bar (the ONLY persistent chrome in Superapp v2).
 *
 * - Left: horizontally scrollable panel actions (Focused only on Cover 1×4u; Focused › Preview on Inner 2×4u).
 *   Zero duplicated panel titles, zero desktop keycap clutter!
 * - Right thumb cluster:
 *   1. Global Alert badge (strictly ONLY when global errors/actionable alerts exist — never text toasts!)
 *   2. Sidebar toggle pill (with live hierarchy dot indicators)
 *   3. `1/3` Locus/Overview pill & right-dock gestures:
 *      - Tap = Overview live GPU zoom grid (`0ms`, no `onDoubleClick` delay)
 *      - Long-press = MRU Quick-Switcher with live preview
 *      - Swipe up on right dock = Instant MRU recent Locus ping-pong (touch twin of single Ctrl+Tab!)
 *      - Swipe left/right on right dock = Step adjacent Locus
 *   4. `+` Launcher / System button (Tap = Launcher, Long-press = System/Help)
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun BottomActionBar(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
    onOpenMruSwitcher: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptics = LocalHapticFeedback.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val locus = snapshot.currentLocus()
    val footer = snapshot.footer
    val focusedId = snapshot.focusedPanelId
    val previewId = snapshot.previewPanelId

    // Omit desktop-only actions on touch mobile:
    // - `list.open` ("Open" / "Query" / "Inspect") is redundant with tapping any list row.
    // - `width.narrow` / `width.widen` are superseded by the Galaxy Fold 8 4u / 2×4u grid.
    val focusedActions = remember(footer.focusedActions) {
        footer.focusedActions.filter {
            it.id != "list.open" && it.id != "width.narrow" && it.id != "width.widen"
        }
    }
    val previewActions = remember(footer.previewActions) {
        footer.previewActions.filter {
            it.id != "list.open" && it.id != "width.narrow" && it.id != "width.widen"
        }
    }
    val showPreviewActions = fold.isInner && footer.hasPreview && previewActions.isNotEmpty() && locus?.sidebarOpen != true

    fun dismissSoftInput() {
        focusManager.clearFocus()
        keyboardController?.hide()
    }

    Box(
        modifier = modifier
            .fillMaxWidth()
            .background(SuperappColors.FooterBg),
    ) {
        // Crisp 1dp top hairline
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(SuperappColors.Border)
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
                    .horizontalScroll(rememberScrollState()),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (snapshot.overviewOpen) {
                    ActionPillChip(
                        label = "Done",
                        tone = "strong",
                        enabled = true,
                        onClick = { store.setOverviewOpen(false) },
                    )
                    ActionPillChip(
                        label = "+ New Locus",
                        tone = "neutral",
                        enabled = true,
                        onClick = { store.setOverlay("Launcher") },
                    )
                } else {
                    for (act in focusedActions) {
                        ActionPillChip(
                            label = act.label,
                            tone = act.tone,
                            enabled = act.enabled,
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
                            ActionPillChip(
                                label = act.label,
                                tone = act.tone,
                                enabled = act.enabled,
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
                modifier = Modifier.pointerInput(snapshot.activeLocus, snapshot.loci.size) {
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
                            if (dockDragY < -36f && abs(dockDragY) > abs(dockDragX)) {
                                dismissSoftInput()
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                store.switchToRecentLocus()
                            } else if (dockDragX < -36f) {
                                dismissSoftInput()
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                store.stepActiveLocus(forward = true)
                            } else if (dockDragX > 36f) {
                                dismissSoftInput()
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                store.stepActiveLocus(forward = false)
                            }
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
                            .clickable { store.triggerGlobalAlert(alert.id) }
                            .padding(horizontal = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .clip(CircleShape)
                                .background(if (isErr) SuperappColors.Alert else SuperappColors.Ink),
                        )
                        Text(
                            text = if (footer.globalAlerts.size > 1) {
                                "${alert.actionLabel} (${footer.globalAlerts.size})"
                            } else {
                                alert.actionLabel
                            },
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isErr) SuperappColors.Alert else SuperappColors.Ink,
                            maxLines = 1,
                        )
                    }
                }

                // 2. Sidebar Toggle Pill (with live hierarchy dot indicators)
                val sbCount = locus?.sidebarCount ?: 0
                val sbOpen = locus?.sidebarOpen == true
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
                            .clickable {
                            dismissSoftInput()
                            if (sbOpen) {
                                store.setSidebarOpen(false)
                            } else {
                                store.setSidebarOpen(true)
                                if (fold.isCover) {
                                    store.focusSidebarRegion()
                                }
                            }
                        }
                            .padding(horizontal = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = if (sbOpen) "›" else "‹",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (sbOpen) SuperappColors.InkInverse else SuperappColors.Ink,
                        )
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
                val plusActive = snapshot.overlay != "None"
                val plusShape = RoundedCornerShape(8.dp)
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(plusShape)
                        .background(if (plusActive) SuperappColors.Ink else SuperappColors.InsetBg)
                        .border(
                            1.dp,
                            if (plusActive) SuperappColors.Ink else SuperappColors.Border,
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
                        color = if (plusActive) SuperappColors.InkInverse else SuperappColors.Ink,
                    )
                }
            }
        }
    }
}

@Composable
private fun ActionPillChip(
    label: String,
    tone: String,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    val isAlert = tone == "alert"
    val isStrong = tone == "strong"
    val shape = RoundedCornerShape(8.dp)
    val bg = when {
        !enabled -> Color.Transparent
        isAlert -> SuperappColors.AlertSoft
        isStrong -> SuperappColors.Ink
        else -> SuperappColors.InsetBg
    }
    val border = when {
        !enabled -> SuperappColors.BorderSubtle
        isAlert -> SuperappColors.Alert.copy(alpha = 0.35f)
        isStrong -> SuperappColors.Ink
        else -> SuperappColors.Border
    }
    val fg = when {
        !enabled -> SuperappColors.InkMuted.copy(alpha = 0.45f)
        isAlert -> SuperappColors.Alert
        isStrong -> SuperappColors.InkInverse
        else -> SuperappColors.Ink
    }

    Box(
        modifier = Modifier
            .height(36.dp)
            .clip(shape)
            .background(bg)
            .border(1.dp, border, shape)
            .then(if (enabled) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(horizontal = 11.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            fontSize = 12.5.sp,
            fontWeight = if (isStrong || isAlert) FontWeight.SemiBold else FontWeight.Medium,
            color = fg,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
