/**
 * Shared monochrome stage chrome primitives for Galaxy Fold 8:
 * `ClosedSidebarRightHandle`, isolated 120Hz `MainChainDots`, `EmptyMainStageCard`,
 * and the reusable `MonochromePillButton`.
 */
package dev.superapp.v2

import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@Composable
internal fun ClosedSidebarRightHandle(
    count: Int,
    interactive: Boolean,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val shape = RoundedCornerShape(topStart = 10.dp, bottomStart = 10.dp)
    var dragAccum by remember { mutableFloatStateOf(0f) }
    val latestOnOpen by rememberUpdatedState(onOpen)
    val openThresholdPx = with(density) { 20.dp.toPx() }
    val latestOpenThresholdPx by rememberUpdatedState(openThresholdPx)

    Column(
        modifier = modifier
            .clip(shape)
            .background(SuperappColors.Surface)
            .border(1.dp, SuperappColors.Border, shape)
            .then(
                if (interactive) {
                    Modifier
                        .clickable { latestOnOpen() }
                        .pointerInput(Unit) {
                            detectHorizontalDragGestures(
                                onDragStart = { dragAccum = 0f },
                                onHorizontalDrag = { _, d -> dragAccum += d },
                                onDragEnd = {
                                    if (dragAccum < -latestOpenThresholdPx) {
                                        latestOnOpen()
                                    }
                                    dragAccum = 0f
                                },
                                onDragCancel = { dragAccum = 0f },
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
                    .background(SuperappColors.InkMuted),
            )
        }
    }
}

/**
 * Live 120Hz scroll-tracked & spring-animated chain dots indicator.
 * Reads `scrollPositionProvider` / `visibleSpanProvider` inside its own recomposition
 * scope so scrolling Main columns never recomposes sibling `PanelCard`s.
 */
@Composable
internal fun MainChainDots(
    count: Int,
    focusedIndex: Int,
    scrollPositionProvider: () -> Float,
    visibleSpanProvider: () -> Float,
    isCover: Boolean,
    interactive: Boolean,
    onSelect: (Int) -> Unit,
) {
    val scrollPosition = scrollPositionProvider()
    val visibleSpan = visibleSpanProvider()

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
internal fun EmptyMainStageCard(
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
            .padding(horizontal = 11.dp, vertical = 7.dp),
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
