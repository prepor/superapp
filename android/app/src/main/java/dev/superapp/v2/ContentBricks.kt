/**
 * Read-only content brick renderers for `Meta`, `Text` (prose, subheadings, quotes,
 * code blocks, callouts with native selection), and `Feed` (chronological messages).
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

// =============================================================================
// 3. Meta Brick (Key/Value card with touch-friendly navigable links)
// =============================================================================

@Composable
internal fun MetaBrick(
    panelId: Long,
    entries: List<MetaEntryDto>,
    isCoverMode: Boolean,
    inSidebar: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .background(SuperappColors.InsetBg)
            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        for (entry in entries) {
            val link = entry.link
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = if (link != null) 40.dp else 28.dp)
                    .then(
                        if (interactive && link != null) {
                            Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .clickable {
                                    store.openNavTarget(
                                        panelId = panelId,
                                        target = link,
                                        asPreview = !isCoverMode && !inSidebar,
                                    )
                                }
                        } else {
                            Modifier
                        }
                    )
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = entry.key.uppercase(),
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkMuted,
                    modifier = Modifier.width(76.dp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = if (link != null) "${entry.value} ↗" else entry.value,
                    color = SuperappColors.Ink,
                    fontSize = 13.sp,
                    fontWeight = if (link != null) FontWeight.Medium else FontWeight.Normal,
                    textDecoration = if (link != null) TextDecoration.Underline else null,
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

// =============================================================================
// 4. Text Brick (Unified selectable prose, subheadings, quotes, code, callouts)
// =============================================================================

@Composable
internal fun TextBrick(blocks: List<TextBlockDto>, interactive: Boolean) {
    val content: @Composable () -> Unit = {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            for (blk in blocks) {
                when (blk.kind) {
                    "subheading" -> {
                        Text(
                            text = blk.content,
                            color = SuperappColors.Ink,
                            fontSize = 15.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            modifier = Modifier.padding(top = 4.dp),
                        )
                    }
                    "quote" -> {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .drawBehind {
                                    val barW = 3.dp.toPx()
                                    val radius = 2.dp.toPx()
                                    drawRoundRect(
                                        color = SuperappColors.Ink,
                                        topLeft = Offset(0f, 2.dp.toPx()),
                                        size = Size(barW, (size.height - 4.dp.toPx()).coerceAtLeast(0f)),
                                        cornerRadius = CornerRadius(radius, radius),
                                    )
                                }
                                .padding(start = 13.dp, top = 2.dp, bottom = 2.dp),
                        ) {
                            Text(
                                text = blk.content,
                                color = SuperappColors.InkSecondary,
                                fontSize = 13.5.sp,
                                lineHeight = 20.sp,
                            )
                        }
                    }
                    "code" -> {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
                                .background(SuperappColors.InsetBg)
                                .border(
                                    1.dp,
                                    SuperappColors.BorderSubtle,
                                    RoundedCornerShape(SuperappDimens.InnerCardCorner),
                                ),
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 7.dp),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = (blk.caption ?: blk.language ?: "CODE").uppercase(),
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = SuperappColors.InkMuted,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f),
                                )
                                if (blk.language != null && blk.caption != null) {
                                    Text(
                                        text = blk.language.uppercase(),
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 10.sp,
                                        color = SuperappColors.InkMuted,
                                        maxLines = 1,
                                    )
                                }
                            }
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(1.dp)
                                    .background(SuperappColors.BorderSubtle),
                            )
                            Text(
                                text = blk.content,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 12.sp,
                                lineHeight = 18.sp,
                                color = SuperappColors.Ink,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(12.dp),
                            )
                        }
                    }
                    "callout" -> {
                        val isAlert = blk.tone == "alert"
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
                                .background(if (isAlert) SuperappColors.AlertSoft else SuperappColors.InsetBg)
                                .border(
                                    1.dp,
                                    if (isAlert) SuperappColors.Alert.copy(alpha = 0.35f) else SuperappColors.Border,
                                    RoundedCornerShape(SuperappDimens.InnerCardCorner),
                                )
                                .padding(12.dp),
                        ) {
                            Text(
                                text = blk.content,
                                color = if (isAlert) SuperappColors.Alert else SuperappColors.Ink,
                                fontSize = 13.sp,
                                lineHeight = 19.sp,
                            )
                        }
                    }
                    else -> {
                        Text(
                            text = blk.content,
                            color = SuperappColors.Ink,
                            fontSize = 14.sp,
                            lineHeight = 21.sp,
                        )
                    }
                }
            }
        }
    }

    if (interactive) {
        SelectionContainer { content() }
    } else {
        content()
    }
}

// =============================================================================
// 5. Feed Brick (Chronological attributed messages & transcripts)
// =============================================================================

@Composable
internal fun FeedBrick(entries: List<FeedEntryDto>, interactive: Boolean) {
    val visibleEntries = if (interactive) entries else entries.take(3)
    val content: @Composable () -> Unit = {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            for (entry in visibleEntries) {
                key(entry.id) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
                            .background(if (entry.emphasized) SuperappColors.InsetBg else SuperappColors.Surface)
                            .border(
                                1.dp,
                                if (entry.emphasized) SuperappColors.Border else SuperappColors.BorderSubtle,
                                RoundedCornerShape(SuperappDimens.InnerCardCorner),
                            )
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = Modifier.weight(1f),
                            ) {
                                Text(
                                    text = entry.author,
                                    color = SuperappColors.Ink,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false),
                                )
                                if (!entry.role.isNullOrBlank()) {
                                    Text(
                                        text = entry.role,
                                        color = SuperappColors.InkMuted,
                                        fontSize = 11.5.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            Text(
                                text = entry.timestamp,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.5.sp,
                                color = SuperappColors.InkMuted,
                                maxLines = 1,
                            )
                        }
                        Text(
                            text = entry.body,
                            color = SuperappColors.Ink,
                            fontSize = 13.5.sp,
                            lineHeight = 20.sp,
                        )
                    }
                }
            }
        }
    }

    if (interactive) {
        SelectionContainer { content() }
    } else {
        content()
    }
}
