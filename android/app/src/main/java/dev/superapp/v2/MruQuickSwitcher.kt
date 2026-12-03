/**
 * Touch MRU Quick-Switcher Sheet (Long-Press `1/N` — touch twin of desktop `Ctrl+Tab` hold).
 *
 * Shows Loci in MRU order with a crisp live GPU-scaled miniature of the highlighted
 * Locus, safe scrim click-blocking, and height-clamped layout for both Fold 8 screens.
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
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
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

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
    val sheetMaxH = (stageHeight - 28.dp).coerceAtLeast(240.dp)
    val previewCapH = (stageHeight - 170.dp).coerceIn(140.dp, if (fold.isCover) 340.dp else 420.dp)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Scrim)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onDismiss,
            )
            .padding(14.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = sheetMaxH)
                .clip(RoundedCornerShape(16.dp))
                .background(SuperappColors.OverlayBg)
                .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(16.dp))
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = {},
                )
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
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

            if (highlighted != null) {
                BoxWithConstraints(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = previewCapH),
                    contentAlignment = Alignment.Center,
                ) {
                    val maxPw = maxWidth
                    val maxPh = maxHeight.coerceAtMost(previewCapH)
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

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "Tap pill to preview · tap again to switch",
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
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
