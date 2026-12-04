/**
 * Monochrome `PanelCard` (with an isolated scroll-aware top-right `×` close button
 * aligned with the header corner, zero header bar) and `HeaderBrick` renderer.
 */
package dev.superapp.v2

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Renders any Superapp v2 panel inside its clean monochrome card using the 6 composable bricks:
 * Header, ListView, Meta, Text, Feed, Editor. Zero redundant per-panel titlebars!
 */
@Composable
fun PanelCard(
    panel: PanelViewDto,
    isFocused: Boolean,
    isPreview: Boolean,
    isCoverMode: Boolean,
    inSidebar: Boolean,
    interactive: Boolean,
    store: CoreStore,
    onActivatePanel: (() -> Unit)? = null,
    isFullscreen: Boolean = false,
    modifier: Modifier = Modifier,
) {
    val bg = if (isPreview) SuperappColors.SurfacePreview else SuperappColors.Surface
    val borderColor = when {
        isFullscreen -> SuperappColors.Ink
        isFocused -> SuperappColors.BorderFocused
        isPreview -> SuperappColors.BorderPreview
        else -> SuperappColors.Border
    }
    val borderWidth = when {
        isFullscreen -> 2.dp
        isFocused -> 1.5.dp
        else -> 1.dp
    }
    val shape = RoundedCornerShape(if (isFullscreen) 8.dp else SuperappDimens.CardCorner)
    val hasListView = interactive && panel.bricks.any { it is BrickDto.ListView }
    val pinnedComposer = panel.bricks.lastOrNull() as? BrickDto.Composer
    val bodyBricks = if (pinnedComposer != null) panel.bricks.dropLast(1) else panel.bricks
    val scrollStore = LocalPanelScrollStore.current
    val scrollState: ScrollState? = if (interactive && !hasListView) scrollStore.bodyScrollFor(panel.id) else null
    val listViewIds = remember(panel.bricks) {
        panel.bricks.mapNotNull { (it as? BrickDto.ListView)?.model?.id }.distinct()
    }
    val listStates: Map<String, LazyListState> = if (hasListView) {
        listViewIds.associateWith { lid -> scrollStore.listScrollFor(panel.id, lid) }
    } else {
        emptyMap()
    }
    val focusManager = if (interactive) LocalFocusManager.current else null
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    val haptics = if (interactive) LocalHapticFeedback.current else null

    Box(
        modifier = modifier
            .clip(shape)
            .background(bg)
            .border(borderWidth, borderColor, shape)
            .then(
                if (interactive && !isFocused && onActivatePanel != null) {
                    Modifier.clickable {
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                        onActivatePanel()
                    }
                } else {
                    Modifier
                }
            ),
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .then(if (scrollState != null) Modifier.verticalScroll(scrollState) else Modifier)
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                for (brick in bodyBricks) {
                    when (brick) {
                        is BrickDto.Header -> HeaderBrick(brick, interactive = interactive)
                        is BrickDto.ListView -> key(brick.model.id) {
                            ListViewBrick(
                                panelId = panel.id,
                                generation = panel.customPanelGeneration,
                                model = brick.model,
                                isPanelFocused = isFocused,
                                isCoverMode = isCoverMode,
                                inSidebar = inSidebar,
                                isFullscreen = isFullscreen,
                                interactive = interactive,
                                panelScrollState = scrollState,
                                lazyListState = listStates[brick.model.id],
                                store = store,
                                modifier = if (hasListView) Modifier.weight(1f) else Modifier,
                            )
                        }
                        is BrickDto.Meta -> MetaBrick(
                            panelId = panel.id,
                            entries = brick.entries,
                            isCoverMode = isCoverMode,
                            inSidebar = inSidebar,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.Text -> TextBrick(brick.blocks, interactive = interactive)
                        is BrickDto.Feed -> FeedBrick(
                            panelId = panel.id,
                            entries = brick.entries,
                            isCompactWidth = isCoverMode || inSidebar,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.Editor -> EditorBrick(
                            panelId = panel.id,
                            editor = brick,
                            isPanelFocused = isFocused,
                            inSidebar = inSidebar,
                            isFullscreen = isFullscreen,
                            isEditable = panel.isEditable,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.RichDocument -> RichDocumentBrick(
                            panelId = panel.id,
                            doc = brick.doc,
                            isCompactWidth = isCoverMode || inSidebar,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.Form -> FormBrick(
                            panelId = panel.id,
                            fields = brick.fields,
                            isPanelFocused = isFocused,
                            inSidebar = inSidebar,
                            isFullscreen = isFullscreen,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.Conversation -> ConversationBrick(
                            panelId = panel.id,
                            conv = brick.conversation,
                            isCompactWidth = isCoverMode || inSidebar,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.Composer -> ComposerBrick(
                            panelId = panel.id,
                            comp = brick.composer,
                            isPanelFocused = isFocused,
                            inSidebar = inSidebar,
                            isFullscreen = isFullscreen,
                            interactive = interactive,
                            autoFocus = interactive && isFocused && panel.kind == "agent.session" && panel.arg == "new",
                            store = store,
                        )
                        is BrickDto.Custom -> CustomPanelBrick(
                            panelId = panel.id,
                            generation = panel.customPanelGeneration,
                            node = brick.node,
                            interactive = interactive,
                            store = store,
                        )
                    }
                }
                if (!hasListView) {
                    Spacer(modifier = Modifier.height(8.dp))
                }
            }

            if (pinnedComposer != null) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 16.dp, end = 16.dp, bottom = 12.dp),
                ) {
                    ComposerBrick(
                        panelId = panel.id,
                        comp = pinnedComposer.composer,
                        isPanelFocused = isFocused,
                        inSidebar = inSidebar,
                        isFullscreen = isFullscreen,
                        interactive = interactive,
                        autoFocus = interactive && isFocused && panel.kind == "agent.session" && panel.arg == "new",
                        store = store,
                    )
                }
            }
        }

        // Whisper-quiet 1-tap panel close button isolated in its own recomposition scope so
        // scrolling the panel body at 120Hz never recomposes PanelCard or its bricks.
        if (interactive) {
            PanelCloseButton(
                scrollState = scrollState,
                listStates = listStates.values.toList(),
                cardBg = bg,
                onClick = {
                    focusManager?.clearFocus()
                    keyboardController?.hide()
                    haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    store.closePanel(panel.id)
                },
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = 2.dp, end = 2.dp),
            )
        }
    }
}

@Composable
private fun PanelCloseButton(
    scrollState: ScrollState?,
    listStates: List<LazyListState>,
    cardBg: Color,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scrolled by remember(scrollState, listStates) {
        derivedStateOf {
            (scrollState?.value ?: 0) > 6 ||
                listStates.any { ls ->
                    ls.firstVisibleItemIndex > 0 || ls.firstVisibleItemScrollOffset > 6
                }
        }
    }

    Box(
        modifier = modifier
            .size(SuperappDimens.TouchMin)
            .clip(CircleShape)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(32.dp)
                .clip(CircleShape)
                .background(if (scrolled) cardBg.copy(alpha = 0.92f) else Color.Transparent)
                .then(
                    if (scrolled) {
                        Modifier.border(1.dp, SuperappColors.BorderSubtle, CircleShape)
                    } else {
                        Modifier
                    }
                ),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = "×",
                fontSize = 18.sp,
                fontWeight = FontWeight.Light,
                color = SuperappColors.InkMuted,
            )
        }
    }
}

// =============================================================================
// 1. Header Brick (Windows Phone light display typography + stats; no category eyebrow)
// =============================================================================

@Composable
internal fun HeaderBrick(header: BrickDto.Header, interactive: Boolean) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = header.title,
            color = SuperappColors.Ink,
            fontSize = 30.sp,
            lineHeight = 34.sp,
            fontWeight = FontWeight.Light,
            letterSpacing = (-0.6).sp,
            modifier = if (interactive) Modifier.padding(end = 36.dp) else Modifier,
        )
        if (header.stats.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp)
                    .then(if (interactive) Modifier.horizontalScroll(rememberScrollState()) else Modifier),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (stat in header.stats) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (stat.tone == "signal" || stat.tone == "alert") {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(
                                        if (stat.tone == "alert") SuperappColors.Alert else SuperappColors.Signal
                                    ),
                            )
                        }
                        Text(
                            text = stat.value,
                            color = if (stat.tone == "alert") SuperappColors.Alert else SuperappColors.Ink,
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        if (stat.label.isNotEmpty()) {
                            Text(
                                text = stat.label,
                                color = SuperappColors.InkMuted,
                                fontSize = 12.sp,
                            )
                        }
                    }
                }
            }
        }
    }
}
