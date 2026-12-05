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
    val maxKeyChars = entries.maxOfOrNull { it.key.length } ?: 0
    val keyWidth = (maxKeyChars * 6.4f + 10f).coerceIn(72f, 152f).dp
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
                verticalAlignment = Alignment.Top,
            ) {
                Text(
                    text = entry.key.uppercase(),
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkMuted,
                    modifier = Modifier
                        .width(keyWidth)
                        .padding(top = 3.dp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (interactive && link == null) {
                    SelectionContainer(modifier = Modifier.weight(1f)) {
                        Text(
                            text = entry.value,
                            color = SuperappColors.Ink,
                            fontSize = 13.sp,
                            lineHeight = 18.sp,
                            fontWeight = FontWeight.Normal,
                        )
                    }
                } else {
                    Text(
                        text = if (link != null) "${entry.value} ↗" else entry.value,
                        color = SuperappColors.Ink,
                        fontSize = 13.sp,
                        lineHeight = 18.sp,
                        fontWeight = if (link != null) FontWeight.Medium else FontWeight.Normal,
                        textDecoration = if (link != null) TextDecoration.Underline else null,
                        modifier = Modifier.weight(1f),
                    )
                }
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
// 5. Feed Brick (Chronological attributed messages, collapsible RichDoc & attachments)
// =============================================================================

@Composable
internal fun FeedBrick(
    panelId: Long,
    entries: List<FeedEntryDto>,
    isCompactWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val visibleEntries = if (interactive) entries else entries.takeLast(3)
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        for (entry in visibleEntries) {
            key(entry.id) {
                val shape = RoundedCornerShape(SuperappDimens.InnerCardCorner)
                val canToggle = interactive && (entry.collapsed || entries.size > 1)
                if (entry.isDraft) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(shape)
                            .background(SuperappColors.AlertSoft)
                            .border(1.dp, SuperappColors.Alert.copy(alpha = 0.38f), shape)
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        val target = entry.draftTarget
                        val discardActionId = target?.arg
                            ?.takeIf { it.startsWith("draft:") }
                            ?.removePrefix("draft:")
                            ?.let { "thread.discard_draft:$it" }
                            ?: "thread.discard_draft"
                        val draftStatusHeader: @Composable (Modifier) -> Unit = { rowMod ->
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = rowMod.then(
                                    if (canToggle) {
                                        Modifier.clickable { store.toggleFeedEntry(panelId, entry.id) }
                                    } else {
                                        Modifier
                                    },
                                ),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(4.dp))
                                        .background(SuperappColors.Alert)
                                        .padding(horizontal = 6.dp, vertical = 2.dp),
                                ) {
                                    Text(
                                        text = "DRAFT",
                                        color = SuperappColors.InkInverse,
                                        fontSize = 9.5.sp,
                                        fontWeight = FontWeight.Bold,
                                        maxLines = 1,
                                    )
                                }
                                Text(
                                    text = entry.draftStatus ?: "Unsent draft",
                                    color = SuperappColors.Alert,
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false),
                                )
                            }
                        }
                        val draftActions: @Composable () -> Unit = {
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                if (target != null) {
                                    Box(
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(6.dp))
                                            .background(SuperappColors.Ink)
                                            .then(
                                                if (interactive) {
                                                    Modifier.clickable {
                                                        store.openNavTarget(
                                                            panelId = panelId,
                                                            target = target,
                                                            asPreview = false,
                                                        )
                                                    }
                                                } else {
                                                    Modifier
                                                },
                                            )
                                            .padding(horizontal = 10.dp, vertical = 5.dp),
                                    ) {
                                        Text(
                                            text = "Edit Draft",
                                            color = SuperappColors.InkInverse,
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            maxLines = 1,
                                        )
                                    }
                                }
                                Box(
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(6.dp))
                                        .background(SuperappColors.Surface)
                                        .border(
                                            1.dp,
                                            SuperappColors.Alert.copy(alpha = 0.45f),
                                            RoundedCornerShape(6.dp),
                                        )
                                        .then(
                                            if (interactive) {
                                                Modifier.clickable {
                                                    store.runPanelAction(panelId, discardActionId)
                                                }
                                            } else {
                                                Modifier
                                            },
                                        )
                                        .padding(horizontal = 9.dp, vertical = 5.dp),
                                ) {
                                    Text(
                                        text = "Discard",
                                        color = SuperappColors.Alert,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                    )
                                }
                            }
                        }
                        if (isCompactWidth) {
                            Column(
                                modifier = Modifier.fillMaxWidth(),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                draftStatusHeader(Modifier.fillMaxWidth())
                                draftActions()
                            }
                        } else {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                draftStatusHeader(Modifier.weight(1f))
                                draftActions()
                            }
                        }

                        if (entry.collapsed) {
                            val snip = entry.previewSnippet.ifBlank {
                                entry.body.lineSequence().firstOrNull().orEmpty().ifBlank { "Empty draft" }
                            }
                            Text(
                                text = snip,
                                color = SuperappColors.InkSecondary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .then(
                                        if (interactive) {
                                            Modifier.clickable { store.toggleFeedEntry(panelId, entry.id) }
                                        } else {
                                            Modifier
                                        }
                                    ),
                            )
                        } else {
                            val fromSummary = buildString {
                                if (entry.author.isNotBlank()) {
                                    append("from ")
                                    append(entry.author)
                                    if (!entry.role.isNullOrBlank() && entry.role != entry.author) {
                                        append(" <")
                                        append(entry.role)
                                        append(">")
                                    }
                                }
                                if (!entry.recipientsSummary.isNullOrBlank()) {
                                    if (isNotEmpty()) append(" · ")
                                    append(entry.recipientsSummary)
                                }
                            }
                            if (fromSummary.isNotBlank()) {
                                Text(
                                    text = fromSummary,
                                    color = SuperappColors.InkSecondary,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (entry.body.isBlank()) {
                                Text(
                                    text = "Empty draft — tap Edit Draft to continue writing",
                                    color = SuperappColors.InkMuted,
                                    fontSize = 12.5.sp,
                                )
                            } else {
                                val plainBody: @Composable () -> Unit = {
                                    Text(
                                        text = entry.body,
                                        color = SuperappColors.Ink,
                                        fontSize = 13.5.sp,
                                        lineHeight = 20.sp,
                                    )
                                }
                                if (interactive) {
                                    SelectionContainer { plainBody() }
                                } else {
                                    plainBody()
                                }
                            }
                            if (entry.attachments.isNotEmpty()) {
                                AttachmentsStrip(
                                    panelId = panelId,
                                    messageId = entry.id,
                                    attachments = entry.attachments,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                } else {
                val hasRich = entry.richBody != null
                val cardBg = when {
                    entry.collapsed -> SuperappColors.InsetBg
                    hasRich -> SuperappColors.Surface
                    entry.emphasized -> SuperappColors.InsetBg
                    else -> SuperappColors.Surface
                }
                val surfaceBgHex = if (cardBg == SuperappColors.Surface) 0xFFFFFFL else 0xF5F5F5L
                val horizontalPad = if (hasRich && !entry.collapsed && isCompactWidth) 10.dp else 13.dp
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(shape)
                        .background(cardBg)
                        .border(
                            1.dp,
                            if (entry.emphasized && !entry.collapsed) SuperappColors.Border else SuperappColors.BorderSubtle,
                            shape,
                        )
                        .padding(horizontal = horizontalPad, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    val headerLineMod = Modifier
                        .fillMaxWidth()
                        .then(
                            if (canToggle) {
                                Modifier.clickable { store.toggleFeedEntry(panelId, entry.id) }
                            } else {
                                Modifier
                            },
                        )
                    Column(
                        modifier = headerLineMod,
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = entry.author,
                                color = SuperappColors.Ink,
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Text(
                                text = entry.timestamp,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.5.sp,
                                color = SuperappColors.InkMuted,
                                maxLines = 1,
                            )
                        }
                        if (!entry.collapsed) {
                            val metaLine = buildString {
                                val role = entry.role?.trim().orEmpty()
                                if (role.isNotEmpty() && !role.equals(entry.author.trim(), ignoreCase = true)) {
                                    append(role)
                                }
                                val recips = entry.recipientsSummary?.trim().orEmpty()
                                if (recips.isNotEmpty()) {
                                    if (isNotEmpty()) append(" · ")
                                    append(recips)
                                }
                            }
                            if (metaLine.isNotEmpty()) {
                                Text(
                                    text = metaLine,
                                    color = SuperappColors.InkMuted,
                                    fontSize = 11.sp,
                                    lineHeight = 15.sp,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }

                    if (entry.collapsed) {
                        val snip = entry.previewSnippet.ifBlank {
                            entry.body.lineSequence().firstOrNull().orEmpty()
                        }
                        Text(
                            text = snip,
                            color = SuperappColors.InkMuted,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier
                                .fillMaxWidth()
                                .then(
                                    if (interactive) {
                                        Modifier.clickable { store.toggleFeedEntry(panelId, entry.id) }
                                    } else {
                                        Modifier
                                    },
                                ),
                        )
                    } else {
                        if (entry.richBody != null) {
                            RichDocumentBrick(
                                panelId = panelId,
                                doc = entry.richBody,
                                isCompactWidth = isCompactWidth,
                                interactive = interactive,
                                store = store,
                                surfaceBgHex = surfaceBgHex,
                                idPrefix = "feed-${entry.id}",
                            )
                        } else {
                            val plainBody: @Composable () -> Unit = {
                                Text(
                                    text = entry.body,
                                    color = SuperappColors.Ink,
                                    fontSize = 13.5.sp,
                                    lineHeight = 20.sp,
                                )
                            }
                            if (interactive) {
                                SelectionContainer { plainBody() }
                            } else {
                                plainBody()
                            }
                        }
                        if (entry.attachments.isNotEmpty()) {
                            AttachmentsStrip(
                                panelId = panelId,
                                messageId = entry.id,
                                attachments = entry.attachments,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
                }
            }
        }
    }
}
