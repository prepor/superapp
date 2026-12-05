/**
 * Monochrome `PanelCard` (with an isolated scroll-aware top-right `×` close button
 * aligned with the header corner, zero header bar) and `HeaderBrick` renderer.
 */
package dev.superapp.v2

import android.app.Activity
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.draganddrop.dragAndDropTarget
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableIntState
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draganddrop.DragAndDropEvent
import androidx.compose.ui.draganddrop.DragAndDropTarget
import androidx.compose.ui.draganddrop.toAndroidDragEvent
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.roundToInt

internal val LocalOpenPanelMenu = compositionLocalOf<((Long) -> Unit)?> { null }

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
    val listViewCount = panel.bricks.count { it is BrickDto.ListView }
    val hasListView = interactive && listViewCount > 0
    val hasCompositeList = interactive &&
        (listViewCount > 1 || (listViewCount == 1 && panel.bricks.any { it is BrickDto.Custom || it is BrickDto.PanelApprovals }))
    val pinnedComposer = panel.bricks.lastOrNull() as? BrickDto.Composer
    val bodyBricks = if (pinnedComposer != null) panel.bricks.dropLast(1) else panel.bricks
    val hasPdfViewer = interactive && bodyBricks.any {
        (it as? BrickDto.FileViewer)?.model?.content is FileViewerContentDto.Pdf
    }
    val convBrick = bodyBricks.firstOrNull { it is BrickDto.Conversation } as? BrickDto.Conversation
    val scrollStore = LocalPanelScrollStore.current
    val restoredScroll = if (interactive) {
        store.snapshot.value.restoredScrolls[panel.id.toString()]
    } else {
        null
    }
    val density = LocalDensity.current
    val scrollState: ScrollState? =
        if (interactive && ((!hasListView && !hasPdfViewer) || hasCompositeList)) {
            scrollStore.bodyScrollFor(panel.id)
        } else {
            null
        }
    val bodyReadyGen = remember(panel.id) { mutableIntStateOf(0) }
    val bodyLaidOutGen = remember(panel.id) { mutableIntStateOf(0) }
    val readyRestoredKey = if (interactive && restoredScroll?.contentReady == true) restoredScroll else null
    remember(panel.id, readyRestoredKey) {
        if (readyRestoredKey != null) {
            bodyReadyGen.intValue += 1
        }
        0
    }

    // Deferred body scroll restoration for non-chat scrollable panels (MailThread, NotesEditor,
    // RssArticle, CalendarGrid, FilesCard, etc.) strictly AFTER hydrated content has been measured
    // and laid out (never clamping/consuming against a stale pre-hydration loading frame!).
    if (interactive && scrollState != null && convBrick == null && restoredScroll != null) {
        val latestRestored by rememberUpdatedState(restoredScroll)
        LaunchedEffect(panel.id, scrollState) {
            snapshotFlow {
                val r = latestRestored
                Triple(
                    evaluateRestoredBodyGate(
                        contentReady = r.contentReady,
                        readyComposeGen = bodyReadyGen.intValue,
                        laidOutGen = bodyLaidOutGen.intValue,
                        maxValue = scrollState.maxValue,
                        isScrollInProgress = scrollState.isScrollInProgress,
                    ),
                    scrollState.maxValue,
                    r.bodyYDp,
                )
            }.first { (action, maxV, pendingBodyYDp) ->
                when (action) {
                    RestoredScrollAction.Wait -> false
                    RestoredScrollAction.CancelUserScrolled -> {
                        store.consumeRestoredScroll(panelId = panel.id, body = true, listId = null)
                        true
                    }
                    RestoredScrollAction.Apply -> {
                        if (pendingBodyYDp > 0.5f && scrollState.value == 0 && !scrollState.isScrollInProgress && maxV > 0) {
                            val targetPx = (pendingBodyYDp * density.density).roundToInt().coerceIn(0, maxV)
                            if (targetPx > 0) {
                                scrollState.scrollTo(targetPx)
                            }
                        }
                        store.consumeRestoredScroll(panelId = panel.id, body = true, listId = null)
                        true
                    }
                }
            }
        }
    }

    if (interactive && scrollState != null && convBrick != null) {
        val scrollKeys = remember(convBrick.conversation, pinnedComposer?.composer) {
            computeAgentScrollKeys(convBrick.conversation, pinnedComposer?.composer)
        }
        AgentChatAutoScrollEffect(
            panelId = panel.id,
            scrollState = scrollState,
            contentKey = scrollKeys.contentKey,
            disclosureKey = scrollKeys.disclosureKey,
            isInitiallyEmpty = scrollKeys.isEmpty,
            restoredScroll = restoredScroll,
            bodyReadyGen = bodyReadyGen,
            bodyLaidOutGen = bodyLaidOutGen,
            store = store,
        )
    }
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
    val acceptsFileDrop = interactive && (
        panel.kind == "mail.draft" ||
            (panel.kind == "files.dir" && !panel.arg.startsWith("pick:"))
        )
    var isDropTargetActive by remember(panel.id) { mutableStateOf(false) }
    val dropContext = LocalContext.current
    val dropScope = rememberCoroutineScope()
    val dropTargetModifier = if (acceptsFileDrop) {
        val dndTarget = remember(panel.id, dropContext, store) {
            object : DragAndDropTarget {
                override fun onEntered(event: DragAndDropEvent) {
                    isDropTargetActive = true
                }

                override fun onExited(event: DragAndDropEvent) {
                    isDropTargetActive = false
                }

                override fun onEnded(event: DragAndDropEvent) {
                    isDropTargetActive = false
                }

                override fun onDrop(event: DragAndDropEvent): Boolean {
                    isDropTargetActive = false
                    val androidEv = event.toAndroidDragEvent()
                    val clip = androidEv.clipData ?: return false
                    if (clip.itemCount == 0) return false
                    val perms = (dropContext as? Activity)?.requestDragAndDropPermissions(androidEv)
                    dropScope.launch {
                        val paths = withContext(Dispatchers.IO) {
                            try {
                                FilesPlatformBridge.resolveDroppedClipData(
                                    dropContext.applicationContext,
                                    clip,
                                )
                            } finally {
                                perms?.release()
                            }
                        }
                        if (paths.isNotEmpty()) {
                            store.filesDropPaths(panel.id, paths)
                        }
                    }
                    return true
                }
            }
        }
        Modifier.dragAndDropTarget(
            shouldStartDragAndDrop = { ev ->
                val desc = ev.toAndroidDragEvent().clipDescription
                desc != null && desc.mimeTypeCount > 0
            },
            target = dndTarget,
        )
    } else {
        Modifier
    }

    Box(
        modifier = modifier
            .clip(shape)
            .background(if (isDropTargetActive) SuperappColors.CursorBg else bg)
            .border(
                if (isDropTargetActive) 2.dp else borderWidth,
                if (isDropTargetActive) SuperappColors.Ink else borderColor,
                shape,
            )
            .then(dropTargetModifier)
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
                    .then(
                        if (scrollState != null) {
                            Modifier
                                .layout { measurable, constraints ->
                                    val g = bodyReadyGen.intValue
                                    val placeable = measurable.measure(constraints)
                                    layout(placeable.width, placeable.height) {
                                        placeable.place(0, 0)
                                        if (bodyLaidOutGen.intValue != g) {
                                            bodyLaidOutGen.intValue = g
                                        }
                                    }
                                }
                                .verticalScroll(scrollState)
                        } else {
                            Modifier
                        }
                    )
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                bodyBricks.forEachIndexed { brickIdx, brick ->
                    when (brick) {
                        is BrickDto.Header -> HeaderBrick(brick, interactive = interactive)
                        is BrickDto.ListView -> key(brick.model.id) {
                            val listModifier = when {
                                hasCompositeList && brick.model.rows.isNotEmpty() -> {
                                    val estHeight = (brick.model.rows.size.coerceAtMost(8) * 64 + 68)
                                        .coerceIn(220, 440)
                                    Modifier.height(estHeight.dp)
                                }
                                hasCompositeList -> Modifier
                                hasListView -> Modifier.weight(1f)
                                else -> Modifier
                            }
                            ListViewBrick(
                                panelId = panel.id,
                                generation = panel.customPanelGeneration,
                                model = brick.model,
                                isPanelFocused = isFocused,
                                isCoverMode = isCoverMode,
                                inSidebar = inSidebar,
                                isFullscreen = isFullscreen,
                                interactive = interactive,
                                panelScrollState = if (hasCompositeList) null else scrollState,
                                lazyListState = listStates[brick.model.id],
                                restoredListScroll = restoredScroll?.lists?.get(brick.model.id),
                                restoredContentReady = restoredScroll?.contentReady ?: true,
                                store = store,
                                modifier = listModifier,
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
                            idPrefix = "doc-$brickIdx",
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
                        is BrickDto.Terminal -> TerminalDesktopOnlyNotice(
                            title = brick.title,
                            status = brick.status,
                        )
                        is BrickDto.TimeGrid -> TimeGridBrick(
                            panelId = panel.id,
                            model = brick.model,
                            isCoverMode = isCoverMode || inSidebar,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.MonthGrid -> MonthGridBrick(
                            panelId = panel.id,
                            model = brick.model,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.TimeTracks -> TimeTracksBrick(
                            panelId = panel.id,
                            model = brick.model,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.PathBar -> PathBarBrick(
                            panelId = panel.id,
                            model = brick.model,
                            interactive = interactive,
                            store = store,
                        )
                        is BrickDto.FileViewer -> FileViewerBrick(
                            panelId = panel.id,
                            model = brick.model,
                            interactive = interactive,
                            store = store,
                            modifier = if (hasPdfViewer) Modifier.fillMaxWidth().weight(1f) else Modifier.fillMaxWidth(),
                        )
                        is BrickDto.PanelApprovals -> PanelApprovalsBrick(
                            panelId = panel.id,
                            cards = brick.cards,
                            interactive = interactive,
                            store = store,
                        )
                    }
                }
                if ((!hasListView && !hasPdfViewer) || hasCompositeList) {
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

        // Whisper-quiet 1-tap panel corner controls (`⋯` menu + `×` close) isolated in their
        // own recomposition scope so scrolling at 120Hz never recomposes PanelCard or its bricks.
        if (interactive) {
            val openPanelMenu = LocalOpenPanelMenu.current
            PanelCornerControls(
                scrollState = scrollState,
                listStates = listStates.values.toList(),
                cardBg = bg,
                onOpenMenu = openPanelMenu?.let { open ->
                    {
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                        haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        open(panel.id)
                    }
                },
                onClose = {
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
private fun PanelCornerControls(
    scrollState: ScrollState?,
    listStates: List<LazyListState>,
    cardBg: Color,
    onOpenMenu: (() -> Unit)?,
    onClose: () -> Unit,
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
    val pillShape = RoundedCornerShape(22.dp)

    Row(
        modifier = modifier
            .clip(pillShape)
            .background(if (scrolled) cardBg.copy(alpha = 0.94f) else Color.Transparent)
            .then(
                if (scrolled) {
                    Modifier.border(1.dp, SuperappColors.BorderSubtle, pillShape)
                } else {
                    Modifier
                },
            ),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        if (onOpenMenu != null) {
            Box(
                modifier = Modifier
                    .size(width = 40.dp, height = SuperappDimens.TouchMin)
                    .clip(CircleShape)
                    .semantics { contentDescription = "Panel actions" }
                    .clickable(onClick = onOpenMenu),
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    repeat(3) {
                        Box(
                            modifier = Modifier
                                .size(2.75.dp)
                                .clip(CircleShape)
                                .background(SuperappColors.InkSecondary),
                        )
                    }
                }
            }
            Box(
                modifier = Modifier
                    .width(1.dp)
                    .height(14.dp)
                    .background(
                        if (scrolled) {
                            SuperappColors.Border
                        } else {
                            SuperappColors.BorderSubtle.copy(alpha = 0.75f)
                        },
                    ),
            )
        }
        Box(
            modifier = Modifier
                .size(width = 40.dp, height = SuperappDimens.TouchMin)
                .clip(CircleShape)
                .semantics { contentDescription = "Close panel" }
                .clickable(onClick = onClose),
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

private data class HeaderTitleStyle(
    val fontSizeSp: Float,
    val lineHeightSp: Float,
    val fontWeight: FontWeight,
    val letterSpacingSp: Float,
)

// =============================================================================
// 1. Header Brick (Windows Phone light display typography + stats; no category eyebrow)
// =============================================================================

@Composable
internal fun HeaderBrick(header: BrickDto.Header, interactive: Boolean) {
    val titleLen = header.title.length
    val style = when {
        titleLen <= 28 -> HeaderTitleStyle(30f, 34f, FontWeight.Light, -0.6f)
        titleLen <= 56 -> HeaderTitleStyle(24f, 29f, FontWeight.Light, -0.4f)
        else -> HeaderTitleStyle(20f, 25f, FontWeight.Normal, -0.2f)
    }
    val hasPanelMenu = LocalOpenPanelMenu.current != null
    val cornerEndPad = if (!interactive) 0.dp else if (hasPanelMenu) 86.dp else 44.dp
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = header.title,
            color = SuperappColors.Ink,
            fontSize = style.fontSizeSp.sp,
            lineHeight = style.lineHeightSp.sp,
            fontWeight = style.fontWeight,
            letterSpacing = style.letterSpacingSp.sp,
            modifier = if (cornerEndPad > 0.dp) Modifier.padding(end = cornerEndPad) else Modifier,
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

internal data class AgentScrollKeys(
    val contentKey: Int,
    val disclosureKey: Int,
    val isEmpty: Boolean,
)

internal fun computeAgentScrollKeys(
    conv: ConversationViewDto,
    composer: ComposerViewDto?,
): AgentScrollKeys {
    var contentHash = 17
    var disclosureHash = 17
    fun mixContent(v: Int) {
        contentHash = contentHash * 31 + v
    }
    fun mixDisclosure(v: Int) {
        disclosureHash = disclosureHash * 31 + v
    }

    mixContent(conv.chatId.hashCode())
    mixContent(conv.apiKeyMissing.hashCode())
    mixContent(conv.errorBanner.hashCode())
    mixContent(conv.turns.size)
    for (turn in conv.turns) {
        mixContent(turn.id.hashCode())
        mixContent(turn.isUser.hashCode())
        mixContent(turn.text.hashCode())
        mixContent(turn.contexts.size)
        mixContent(turn.thinking?.length ?: -1)
        mixContent(turn.serverSearches.hashCode())
        mixContent(turn.calls.size)
        mixDisclosure(turn.id.hashCode())
        mixDisclosure(turn.thinkingExpanded.hashCode())
        for (call in turn.calls) {
            mixContent(call.callId.hashCode())
            mixContent(call.status.hashCode())
            mixContent(call.summaryLabel.hashCode())
            mixContent(call.inputJson.length)
            mixContent(call.outputPreview?.length ?: -1)
            mixDisclosure(call.callId.hashCode())
            mixDisclosure(call.expanded.hashCode())
        }
        mixContent(turn.usageLabel.hashCode())
        mixContent(turn.stopReasonLabel.hashCode())
    }
    val tail = conv.streamTail
    if (tail != null) {
        mixContent(1)
        mixContent(tail.runId.hashCode())
        mixContent(tail.text.hashCode())
        mixContent(tail.thinking.hashCode())
        mixContent(tail.serverSearches.hashCode())
    } else {
        mixContent(0)
    }
    if (composer != null) {
        mixContent(composer.text.length)
        mixContent(composer.text.count { it == '\n' })
        mixContent(composer.pills.size)
        mixContent(composer.pickerOpen.hashCode())
        mixContent(composer.pickerOptions.size)
    }
    return AgentScrollKeys(
        contentKey = contentHash,
        disclosureKey = disclosureHash,
        isEmpty = conv.turns.isEmpty() && conv.streamTail == null,
    )
}

internal class AgentAutoScrollTracker(
    initialContentKey: Int,
    initialDisclosureKey: Int,
    isInitiallyEmpty: Boolean,
    private val bottomTolerancePx: Int,
    private val exactBottomPx: Int,
) {
    private var lastMeasuredMax: Int = -1
    private var lastScrollValue: Int = 0
    private var lastContentKey: Int = initialContentKey
    private var lastDisclosureKey: Int = initialDisclosureKey
    private var atBottom: Boolean = isInitiallyEmpty
    private var pendingAutoscroll: Boolean = false
    private var suppressDisclosureGrowth: Boolean = false

    val isAtBottom: Boolean
        get() = atBottom

    /**
     * Overrides the tracker state immediately after applying a persisted scrolled-up offset so
     * subsequent layout frames stay anchored at [value] instead of jumping to bottom.
     */
    fun applyRestoredPosition(value: Int, maxValue: Int, contentKey: Int, disclosureKey: Int, pinnedAtBottom: Boolean) {
        atBottom = pinnedAtBottom
        lastMeasuredMax = maxValue
        lastScrollValue = value
        lastContentKey = contentKey
        lastDisclosureKey = disclosureKey
        pendingAutoscroll = false
        suppressDisclosureGrowth = false
    }

    /**
     * Advances the bottom-anchor tracker for one scroll/layout sample and returns `true` when the
     * caller should scroll straight to `maxValue`.
     */
    fun onSample(
        value: Int,
        maxValue: Int,
        contentKey: Int,
        disclosureKey: Int,
        isScrollInProgress: Boolean,
    ): Boolean {
        if (maxValue == Int.MAX_VALUE) {
            if (contentKey != lastContentKey) {
                if (atBottom) pendingAutoscroll = true
                lastContentKey = contentKey
            }
            if (disclosureKey != lastDisclosureKey) {
                lastDisclosureKey = disclosureKey
            }
            return false
        }

        if (lastMeasuredMax < 0) {
            val contentChangedBeforeMeasure = contentKey != lastContentKey
            val shouldScroll = (pendingAutoscroll || (contentChangedBeforeMeasure && atBottom)) &&
                maxValue > 0 && !isScrollInProgress
            atBottom = if (shouldScroll) {
                true
            } else {
                maxValue <= 2 || (maxValue - value) <= exactBottomPx
            }
            lastMeasuredMax = maxValue
            lastScrollValue = if (shouldScroll) maxValue else value
            lastContentKey = contentKey
            lastDisclosureKey = disclosureKey
            pendingAutoscroll = false
            suppressDisclosureGrowth = false
            return shouldScroll
        }

        val dist = (maxValue - value).coerceAtLeast(0)
        val maxGrew = maxValue > lastMeasuredMax
        val contentChanged = contentKey != lastContentKey
        val disclosureChanged = disclosureKey != lastDisclosureKey
        val movedUp = value < lastScrollValue - 2 && dist > 2
        val movedDown = value > lastScrollValue + 2
        var shouldScroll = false

        if (atBottom) {
            if (movedUp) {
                atBottom = false
                pendingAutoscroll = false
                suppressDisclosureGrowth = false
            } else if (disclosureChanged) {
                pendingAutoscroll = false
                suppressDisclosureGrowth = true
                if (!maxGrew && dist > bottomTolerancePx) {
                    atBottom = false
                }
            } else if (contentChanged) {
                suppressDisclosureGrowth = false
                if (maxGrew && !isScrollInProgress) {
                    shouldScroll = true
                    pendingAutoscroll = false
                } else {
                    pendingAutoscroll = true
                }
            } else if (maxGrew) {
                if (suppressDisclosureGrowth) {
                    suppressDisclosureGrowth = false
                    if (dist > bottomTolerancePx) {
                        atBottom = false
                    }
                } else if (!isScrollInProgress) {
                    shouldScroll = true
                    pendingAutoscroll = false
                }
            } else if (pendingAutoscroll && !isScrollInProgress) {
                if (dist > 0) {
                    shouldScroll = true
                }
                pendingAutoscroll = false
            } else if (dist > bottomTolerancePx) {
                atBottom = false
            }
        } else {
            pendingAutoscroll = false
            suppressDisclosureGrowth = false
            if (maxValue <= 2 || (!movedUp && (dist <= exactBottomPx || (movedDown && dist <= bottomTolerancePx)))) {
                atBottom = true
            }
        }

        lastMeasuredMax = maxValue
        lastScrollValue = if (shouldScroll) maxValue else value
        lastContentKey = contentKey
        lastDisclosureKey = disclosureKey
        return shouldScroll
    }
}

/**
 * Pure post-hydration layout gate shared across non-chat body, Agent chat,
 * and `ListViewBrick` deferred scroll restoration. Prevents consuming a pending scroll target on
 * a stale pre-layout loading frame (e.g. `maxValue == 0` before hydrated children are measured).
 */
internal enum class RestoredScrollAction {
    Wait,
    Apply,
    CancelUserScrolled,
}

internal fun evaluateRestoredBodyGate(
    contentReady: Boolean,
    readyComposeGen: Int,
    laidOutGen: Int,
    maxValue: Int,
    isScrollInProgress: Boolean,
): RestoredScrollAction {
    if (isScrollInProgress) return RestoredScrollAction.CancelUserScrolled
    if (!contentReady) return RestoredScrollAction.Wait
    if (readyComposeGen <= 0 || laidOutGen < readyComposeGen) return RestoredScrollAction.Wait
    if (maxValue == Int.MAX_VALUE) return RestoredScrollAction.Wait
    return RestoredScrollAction.Apply
}

internal fun evaluateRestoredListGate(
    contentReady: Boolean,
    expectedItemCount: Int,
    laidOutItemCount: Int,
    isScrollInProgress: Boolean,
): RestoredScrollAction {
    if (isScrollInProgress) return RestoredScrollAction.CancelUserScrolled
    if (!contentReady) return RestoredScrollAction.Wait
    if (expectedItemCount > 0 && laidOutItemCount < expectedItemCount) {
        return RestoredScrollAction.Wait
    }
    return RestoredScrollAction.Apply
}

private data class AgentScrollSample(
    val value: Int,
    val maxValue: Int,
    val contentKey: Int,
    val disclosureKey: Int,
    val isScrollInProgress: Boolean,
    val restoredReady: Boolean,
    val readyComposeGen: Int,
    val laidOutGen: Int,
)

@Composable
private fun AgentChatAutoScrollEffect(
    panelId: Long,
    scrollState: ScrollState,
    contentKey: Int,
    disclosureKey: Int,
    isInitiallyEmpty: Boolean,
    restoredScroll: RestoredPanelScrollDto? = null,
    bodyReadyGen: MutableIntState,
    bodyLaidOutGen: MutableIntState,
    store: CoreStore,
) {
    val latestContentKey by rememberUpdatedState(contentKey)
    val latestDisclosureKey by rememberUpdatedState(disclosureKey)
    val latestRestored by rememberUpdatedState(restoredScroll)
    val density = LocalDensity.current
    val bottomTolerancePx = with(density) { 4.dp.roundToPx().coerceAtLeast(4) }
    val exactBottomPx = with(density) { 2.dp.roundToPx().coerceAtLeast(2) }

    LaunchedEffect(panelId, scrollState) {
        val initialRestoredScrolledUp = latestRestored?.atBottom == false
        var restoredApplied = latestRestored == null
        val tracker = AgentAutoScrollTracker(
            initialContentKey = latestContentKey,
            initialDisclosureKey = latestDisclosureKey,
            isInitiallyEmpty = if (initialRestoredScrolledUp) false else isInitiallyEmpty,
            bottomTolerancePx = bottomTolerancePx,
            exactBottomPx = exactBottomPx,
        )
        snapshotFlow {
            AgentScrollSample(
                value = scrollState.value,
                maxValue = scrollState.maxValue,
                contentKey = latestContentKey,
                disclosureKey = latestDisclosureKey,
                isScrollInProgress = scrollState.isScrollInProgress,
                restoredReady = latestRestored?.contentReady == true,
                readyComposeGen = bodyReadyGen.intValue,
                laidOutGen = bodyLaidOutGen.intValue,
            )
        }.collect { sample ->
            val pending = latestRestored
            if (!restoredApplied) {
                if (pending == null) {
                    restoredApplied = true
                } else {
                    when (
                        evaluateRestoredBodyGate(
                            contentReady = sample.restoredReady,
                            readyComposeGen = sample.readyComposeGen,
                            laidOutGen = sample.laidOutGen,
                            maxValue = sample.maxValue,
                            isScrollInProgress = sample.isScrollInProgress,
                        )
                    ) {
                        RestoredScrollAction.Wait -> return@collect
                        RestoredScrollAction.CancelUserScrolled -> {
                            restoredApplied = true
                            store.consumeRestoredScroll(panelId = panelId, body = true, listId = null)
                        }
                        RestoredScrollAction.Apply -> {
                            restoredApplied = true
                            if (pending.atBottom == true) {
                                if (sample.maxValue > 0 && !sample.isScrollInProgress) {
                                    scrollState.scrollTo(sample.maxValue)
                                }
                                tracker.applyRestoredPosition(
                                    value = scrollState.value,
                                    maxValue = sample.maxValue,
                                    contentKey = sample.contentKey,
                                    disclosureKey = sample.disclosureKey,
                                    pinnedAtBottom = true,
                                )
                            } else {
                                val targetPx = (pending.bodyYDp * density.density)
                                    .roundToInt()
                                    .coerceIn(0, sample.maxValue.coerceAtLeast(0))
                                if (sample.value == 0 && !sample.isScrollInProgress && targetPx > 0) {
                                    scrollState.scrollTo(targetPx)
                                }
                                tracker.applyRestoredPosition(
                                    value = scrollState.value,
                                    maxValue = sample.maxValue,
                                    contentKey = sample.contentKey,
                                    disclosureKey = sample.disclosureKey,
                                    pinnedAtBottom = false,
                                )
                            }
                            store.consumeRestoredScroll(panelId = panelId, body = true, listId = null)
                            return@collect
                        }
                    }
                }
            }
            if (tracker.onSample(
                    value = sample.value,
                    maxValue = sample.maxValue,
                    contentKey = sample.contentKey,
                    disclosureKey = sample.disclosureKey,
                    isScrollInProgress = sample.isScrollInProgress,
                )
            ) {
                scrollState.scrollTo(sample.maxValue)
            }
        }
    }
}

@Composable
private fun TerminalDesktopOnlyNotice(
    title: String,
    status: String?,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp, vertical = 24.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        androidx.compose.foundation.text.BasicText(
            text = title.ifBlank { "Terminal" },
            style = androidx.compose.ui.text.TextStyle(
                color = SuperappColors.Ink,
                fontSize = 24.sp,
                fontWeight = FontWeight.Light,
            ),
        )
        androidx.compose.foundation.text.BasicText(
            text = status ?: "Terminal is available on macOS Desktop only.",
            style = androidx.compose.ui.text.TextStyle(
                color = SuperappColors.InkSecondary,
                fontSize = 14.sp,
            ),
        )
    }
}
