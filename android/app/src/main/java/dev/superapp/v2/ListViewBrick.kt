/**
 * Universal `ListViewBrick` renderer: live IME filter bar, `@tag` chips & autocomplete,
 * Vermilion filter diagnostics, Hidden Marks band, and zero-checkbox `3dp` monochrome
 * ink-rail multi-selection (painted via `drawBehind` to avoid `IntrinsicSize.Min`).
 */
package dev.superapp.v2

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.flow.first
import kotlin.math.roundToInt

private const val MAX_HIDDEN_MARKED_VISIBLE = 3
private const val MAX_QUICK_TAGS = 8

/**
 * Computes the minimal first-visible-item target index to bring [cursorIndex] fully into view
 * without jumping a downward cursor step all the way to the top of the viewport.
 * Returns `null` when [cursorIndex] is already fully visible or the viewport has no measured items.
 */
internal fun computeMinimalScrollTarget(
    cursorIndex: Int,
    firstVisibleIndex: Int,
    lastVisibleIndex: Int,
    fullyVisibleIndices: Set<Int>,
    viewportItemCount: Int,
): Int? {
    if (cursorIndex < 0 || viewportItemCount <= 0) return null
    if (cursorIndex in fullyVisibleIndices) return null
    val span = (viewportItemCount - 1).coerceAtLeast(0)
    return when {
        cursorIndex < firstVisibleIndex -> cursorIndex
        cursorIndex > lastVisibleIndex -> (cursorIndex - span).coerceAtLeast(0)
        cursorIndex == firstVisibleIndex -> cursorIndex
        else -> (cursorIndex - span).coerceAtLeast(0)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun ListViewBrick(
    panelId: Long,
    generation: Long = 0L,
    model: ListViewModelDto,
    isPanelFocused: Boolean,
    isCoverMode: Boolean,
    inSidebar: Boolean,
    isFullscreen: Boolean = false,
    interactive: Boolean,
    panelScrollState: ScrollState?,
    lazyListState: LazyListState? = null,
    restoredListScroll: RestoredListScrollDto? = null,
    restoredContentReady: Boolean = true,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val listId = model.id
    val eventGen = generation.takeIf { it > 0L }
    val filterShape = RoundedCornerShape(10.dp)
    val filterActive = interactive && isPanelFocused && model.filterFocused

    // Fast miniature path for Overview / MRU Switcher thumbnails (minimal Compose nodes -> instant open!)
    if (!interactive) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 42.dp)
                    .clip(filterShape)
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.BorderSubtle, filterShape)
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "/",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkMuted,
                )
                Text(
                    text = model.filterText.ifEmpty { model.placeholder },
                    color = if (model.filterText.isEmpty()) SuperappColors.InkMuted else SuperappColors.Ink,
                    fontSize = 13.sp,
                    fontFamily = if (model.filterText.isEmpty()) SuperappColors.Sans else SuperappColors.Mono,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (model.markedCount > 0) {
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .background(SuperappColors.Ink)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "${model.markedCount} marked",
                            color = SuperappColors.InkInverse,
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                        )
                    }
                }
                Text(
                    text = "${model.matchedCount}/${model.totalCount}",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                )
            }
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                for (row in model.rows.take(5)) {
                    key(row.key) {
                        ListRowItem(
                            row = row,
                            columns = model.columns,
                            columnWeights = model.columnWeights,
                            interactive = false,
                            onTap = {},
                            onLongPress = {},
                        )
                    }
                }
            }
        }
        return
    }

    val haptics = LocalHapticFeedback.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val scrollStore = LocalPanelScrollStore.current
    val filterFieldKey = "filter:$listId"
    val focusRequester = remember(panelId, listId) { FocusRequester() }
    var textFieldValue by remember(panelId, listId) {
        mutableStateOf(scrollStore.textFieldValueFor(panelId, filterFieldKey, model.filterText))
    }
    var hasLocalFocus by remember(panelId, listId) { mutableStateOf(false) }

    // Sync external Rust filter updates (e.g. tapping @tag chip, autocomplete, or Clear)
    // outside composition to preserve Compose snapshot purity and IME state.
    LaunchedEffect(panelId, listId, model.filterText) {
        if (textFieldValue.text != model.filterText) {
            val next = TextFieldValue(model.filterText, TextRange(model.filterText.length))
            textFieldValue = next
            scrollStore.updateTextFieldValue(panelId, filterFieldKey, next)
        }
    }

    val effectiveListState = lazyListState ?: rememberLazyListState()
    val cursorIndex = remember(model.rows) { model.rows.indexOfFirst { it.isCursor } }
    val density = LocalDensity.current

    // Deferred list scroll restoration strictly AFTER hydrated rows have been laid out by
    // LazyColumn (never consuming against a pre-layout 0-item loading frame).
    val latestRestoredList by rememberUpdatedState(restoredListScroll)
    val latestRestoredReady by rememberUpdatedState(restoredContentReady)
    val latestRowCount by rememberUpdatedState(model.rows.size)
    val latestCursorIndex by rememberUpdatedState(cursorIndex)
    if (interactive && restoredListScroll != null) {
        LaunchedEffect(panelId, listId, effectiveListState) {
            snapshotFlow {
                evaluateRestoredListGate(
                    contentReady = latestRestoredReady,
                    expectedItemCount = latestRowCount,
                    laidOutItemCount = effectiveListState.layoutInfo.totalItemsCount,
                    isScrollInProgress = effectiveListState.isScrollInProgress,
                )
            }.first { action ->
                when (action) {
                    RestoredScrollAction.Wait -> false
                    RestoredScrollAction.CancelUserScrolled -> {
                        store.consumeRestoredScroll(panelId = panelId, body = false, listId = listId)
                        true
                    }
                    RestoredScrollAction.Apply -> {
                        val pending = latestRestoredList
                        val untouched = effectiveListState.firstVisibleItemIndex == 0 &&
                            effectiveListState.firstVisibleItemScrollOffset == 0
                        if (pending != null && latestRowCount > 0 && untouched && !effectiveListState.isScrollInProgress) {
                            val targetIdx = pending.firstItemIndex.coerceIn(0, latestRowCount - 1)
                            val targetOffPx = (pending.firstItemOffsetDp * density.density)
                                .roundToInt()
                                .coerceAtLeast(0)
                            if (targetIdx > 0 || targetOffPx > 0) {
                                scrollStore.seedListCursorIndex(panelId, listId, latestCursorIndex)
                                effectiveListState.scrollToItem(targetIdx, targetOffPx)
                            }
                        }
                        store.consumeRestoredScroll(panelId = panelId, body = false, listId = listId)
                        true
                    }
                }
            }
        }
    }

    // Keep keyboard/cursor-selected row scrolled into view minimally ONLY when cursor actually
    // changes (preserving manual scroll position across Fullscreen enter/exit remounts!).
    LaunchedEffect(panelId, listId, cursorIndex) {
        if (restoredListScroll != null) return@LaunchedEffect
        if (scrollStore.consumeListCursorChange(panelId, listId, cursorIndex) && cursorIndex >= 0) {
            val layoutInfo = effectiveListState.layoutInfo
            val visible = layoutInfo.visibleItemsInfo
            if (visible.isNotEmpty()) {
                val vpStart = layoutInfo.viewportStartOffset
                val vpEnd = layoutInfo.viewportEndOffset
                val fullyVisible = visible
                    .filter { it.offset >= vpStart && (it.offset + it.size) <= vpEnd }
                    .map { it.index }
                    .toSet()
                val target = computeMinimalScrollTarget(
                    cursorIndex = cursorIndex,
                    firstVisibleIndex = visible.first().index,
                    lastVisibleIndex = visible.last().index,
                    fullyVisibleIndices = fullyVisible,
                    viewportItemCount = fullyVisible.size.coerceAtLeast(1),
                )
                if (target != null) {
                    effectiveListState.scrollToItem(target)
                }
            }
        }
    }

    // Bridge Rust `filterFocused` -> Compose FocusRequester + Android soft keyboard.
    LaunchedEffect(panelId, listId, filterActive) {
        val transitioned = scrollStore.consumeListFilterFocusChange(panelId, listId, filterActive)
        if (filterActive) {
            if (transitioned) {
                panelScrollState?.scrollTo(0)
                effectiveListState.scrollToItem(0)
            }
            runCatching { focusRequester.requestFocus() }
            keyboardController?.show()
        } else if (hasLocalFocus) {
            focusManager.clearFocus()
            keyboardController?.hide()
        }
    }

    val filterBorder = when {
        model.filterErrors.isNotEmpty() -> SuperappColors.Alert
        filterActive -> SuperappColors.BorderFocused
        else -> SuperappColors.BorderSubtle
    }

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Inline Filter bar (native Android IME BasicTextField)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 42.dp)
                .clip(filterShape)
                .background(SuperappColors.InsetBg)
                .border(1.dp, filterBorder, filterShape)
                .clickable {
                    store.focusListFilter(panelId, true, listId = listId, generation = eventGen)
                    runCatching { focusRequester.requestFocus() }
                    keyboardController?.show()
                }
                .padding(horizontal = 12.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = "/",
                fontFamily = SuperappColors.Mono,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (filterActive) SuperappColors.Ink else SuperappColors.InkMuted,
            )
            Box(modifier = Modifier.weight(1f)) {
                if (model.filterText.isEmpty()) {
                    Text(
                        text = model.placeholder,
                        color = SuperappColors.InkMuted,
                        fontSize = 13.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                BasicTextField(
                    value = textFieldValue,
                    onValueChange = { next ->
                        textFieldValue = next
                        scrollStore.updateTextFieldValue(panelId, filterFieldKey, next)
                        if (next.text != model.filterText) {
                            store.setListFilter(panelId, next.text, listId = listId, generation = eventGen)
                        }
                    },
                    singleLine = true,
                    textStyle = TextStyle(
                        color = SuperappColors.Ink,
                        fontSize = 13.sp,
                        fontFamily = SuperappColors.Mono,
                    ),
                    cursorBrush = SolidColor(SuperappColors.Ink),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions = KeyboardActions(
                        onSearch = {
                            focusManager.clearFocus()
                            keyboardController?.hide()
                            store.focusListFilter(panelId, false, listId = listId, generation = eventGen)
                        },
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .focusRequester(focusRequester)
                        .onFocusChanged { fs ->
                            val prev = hasLocalFocus
                            hasLocalFocus = fs.isFocused
                            if (fs.isFocused && !model.filterFocused) {
                                store.focusListFilter(panelId, true, listId = listId, generation = eventGen)
                            } else if (
                                !fs.isFocused &&
                                prev &&
                                model.filterFocused &&
                                !scrollStore.isPanelRemounting(
                                    store.snapshot.value,
                                    panelId,
                                    inSidebar,
                                    isFullscreen,
                                )
                            ) {
                                store.focusListFilter(panelId, false, listId = listId, generation = eventGen)
                            }
                        },
                )
            }
            if (model.filterText.isNotEmpty() || filterActive) {
                Box(
                    modifier = Modifier
                        .size(30.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(SuperappColors.CursorBg)
                        .clickable {
                            focusManager.clearFocus()
                            keyboardController?.hide()
                            store.clearListFilter(panelId, listId = listId, generation = eventGen)
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "×",
                        color = SuperappColors.Ink,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
            if (model.markedCount > 0) {
                Box(
                    modifier = Modifier
                        .heightIn(min = 26.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(SuperappColors.Ink)
                        .clickable {
                            store.clearListMarks(panelId, listId = listId, generation = eventGen)
                        }
                        .padding(horizontal = 8.dp, vertical = 2.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "${model.markedCount} marked ×",
                        color = SuperappColors.InkInverse,
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                }
            }
            Text(
                text = "${model.matchedCount}/${model.totalCount}",
                fontFamily = SuperappColors.Mono,
                fontSize = 11.sp,
                color = SuperappColors.InkMuted,
                maxLines = 1,
            )
        }

        // Quick-insert @tag chips ONLY while this panel's filter is actively focused (capped to 8 for parity with Desktop)!
        if (filterActive && model.availableTags.isNotEmpty() && model.autocomplete.isEmpty()) {
            val overflow = (model.availableTags.size - MAX_QUICK_TAGS).coerceAtLeast(0)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (tag in model.availableTags.take(MAX_QUICK_TAGS)) {
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(SuperappColors.TagBg)
                            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(6.dp))
                            .clickable { store.insertListTag(panelId, tag, listId = listId, generation = eventGen) }
                            .padding(horizontal = 9.dp, vertical = 6.dp),
                    ) {
                        Text(
                            text = tag,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            color = SuperappColors.InkSecondary,
                        )
                    }
                }
                if (overflow > 0) {
                    Text(
                        text = "+$overflow via @",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        color = SuperappColors.InkMuted,
                        modifier = Modifier.padding(horizontal = 4.dp),
                    )
                }
            }
        }

        // Live @tag autocomplete dropdown ONLY while this panel's filter is actively focused!
        if (filterActive && model.autocomplete.isNotEmpty()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(SuperappColors.Surface)
                    .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(10.dp))
                    .padding(4.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                model.autocomplete.forEachIndexed { idx, item ->
                    val active = idx == model.autocompleteSelected
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (active) SuperappColors.CursorBg else Color.Transparent)
                            .clickable { store.applyAutocomplete(panelId, idx, listId = listId, generation = eventGen) }
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = item.display,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.Ink,
                        )
                        Text(
                            text = item.detail,
                            fontSize = 11.sp,
                            color = SuperappColors.InkMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }

        // Non-blocking Vermilion filter diagnostics
        for (err in model.filterErrors) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.AlertSoft)
                    .border(1.dp, SuperappColors.Alert.copy(alpha = 0.35f), RoundedCornerShape(8.dp))
                    .padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = err,
                    color = SuperappColors.Alert,
                    fontSize = 11.5.sp,
                    fontFamily = SuperappColors.Mono,
                )
            }
        }

        // Hidden Marks Band (marked rows hidden by active filter stay selected!)
        if (model.hiddenMarked.isNotEmpty()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(8.dp))
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "${model.hiddenMarked.size} marked hidden by filter",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkSecondary,
                    )
                    Text(
                        text = "Clear all",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        color = SuperappColors.Ink,
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .clickable { store.clearListMarks(panelId, listId = listId, generation = eventGen) }
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
                for (hm in model.hiddenMarked.take(MAX_HIDDEN_MARKED_VISIBLE)) {
                    key(hm.key) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { store.toggleListMark(panelId, hm.key, listId = listId, generation = eventGen) }
                                .padding(horizontal = 4.dp, vertical = 5.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = hm.title,
                                fontSize = 12.sp,
                                color = SuperappColors.InkSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Text(
                                text = "unmark",
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                }
                val overflowHidden = (model.hiddenMarked.size - MAX_HIDDEN_MARKED_VISIBLE).coerceAtLeast(0)
                if (overflowHidden > 0) {
                    Text(
                        text = "+$overflowHidden more hidden",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        color = SuperappColors.InkMuted,
                        modifier = Modifier.padding(horizontal = 4.dp, vertical = 2.dp),
                    )
                }
            }
        }

        // Optional multi-column table header (for SQL query results)
        if (model.columns.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                model.columns.forEachIndexed { idx, col ->
                    val weight = (model.columnWeights.getOrNull(idx)?.coerceAtLeast(30) ?: 100) / 100f
                    Text(
                        text = col.uppercase(),
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(weight),
                    )
                }
            }
        }

        // Empty state
        if (model.rows.isEmpty()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 20.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "No matching items",
                    color = SuperappColors.InkMuted,
                    fontSize = 13.sp,
                )
            }
        } else {
            LazyColumn(
                state = effectiveListState,
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                items(items = model.rows, key = { it.key }) { row ->
                    val section = row.sectionHeader
                    if (!section.isNullOrEmpty()) {
                        Text(
                            text = section.uppercase(),
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.InkSecondary,
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 6.dp, end = 6.dp, top = 8.dp, bottom = 3.dp),
                        )
                    }
                    ListRowItem(
                        row = row,
                        columns = model.columns,
                        columnWeights = model.columnWeights,
                        interactive = true,
                        onTap = {
                            if (filterActive || hasLocalFocus) {
                                focusManager.clearFocus()
                                keyboardController?.hide()
                            }
                            if (model.markedCount > 0) {
                                store.toggleListMark(panelId, row.key, listId = listId, generation = eventGen)
                            } else {
                                // On Cover screen (1x4u) or inside Sidebar: tap navigates straight to child.
                                // On Inner screen (2x4u): first tap updates right 4u Preview; tapping cursor row promotes!
                                val openFocused = isCoverMode || inSidebar || row.isCursor
                                store.tapListRow(
                                    panelId,
                                    row.key,
                                    openFocused,
                                    listId = listId,
                                    generation = eventGen,
                                )
                            }
                        },
                        onLongPress = {
                            if (filterActive || hasLocalFocus) {
                                focusManager.clearFocus()
                                keyboardController?.hide()
                                store.focusListFilter(panelId, false, listId = listId, generation = eventGen)
                            }
                            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                            store.toggleListMark(panelId, row.key, listId = listId, generation = eventGen)
                        },
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ListRowItem(
    row: ProjectedRowDto,
    columns: List<String>,
    columnWeights: List<Int>,
    interactive: Boolean,
    onTap: () -> Unit,
    onLongPress: () -> Unit,
) {
    val shape = RoundedCornerShape(9.dp)
    val bg = when {
        row.isCursor -> SuperappColors.CursorBg
        row.isMarked -> SuperappColors.InsetBg
        else -> Color.Transparent
    }
    val rowBorder = if (row.isCursor && row.isMarked) SuperappColors.BorderFocused else Color.Transparent

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(bg)
            // 3dp solid monochrome ink rail painted directly in drawBehind (zero checkboxes, zero IntrinsicSize double-measure!)
            .drawBehind {
                if (row.isMarked) {
                    val railW = 3.dp.toPx()
                    val vPad = 4.dp.toPx()
                    val radius = 2.dp.toPx()
                    drawRoundRect(
                        color = SuperappColors.Ink,
                        topLeft = Offset(0f, vPad),
                        size = Size(railW, (size.height - vPad * 2f).coerceAtLeast(0f)),
                        cornerRadius = CornerRadius(radius, radius),
                    )
                }
            }
            .then(
                if (rowBorder != Color.Transparent) {
                    Modifier.border(1.dp, rowBorder, shape)
                } else {
                    Modifier
                }
            )
            .then(
                if (interactive) {
                    Modifier.combinedClickable(
                        onClick = onTap,
                        onLongClick = onLongPress,
                    )
                } else {
                    Modifier
                }
            )
            .padding(start = 12.dp, end = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (columns.isNotEmpty() && row.cells.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .padding(vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                row.cells.forEachIndexed { idx, cell ->
                    val weight = (columnWeights.getOrNull(idx)?.coerceAtLeast(30) ?: 100) / 100f
                    val isNull = row.cellNulls.getOrNull(idx) ?: (cell == "NULL")
                    Text(
                        text = cell,
                        fontFamily = if (idx == 0 || isNull) SuperappColors.Mono else SuperappColors.Sans,
                        fontSize = if (isNull) 11.sp else 12.sp,
                        color = when {
                            isNull -> SuperappColors.InkMuted
                            idx == 0 -> SuperappColors.Ink
                            else -> SuperappColors.InkSecondary
                        },
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(weight),
                    )
                }
            }
        } else {
            Column(
                modifier = Modifier
                    .weight(1f)
                    .padding(vertical = 9.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (row.unread) {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .clip(CircleShape)
                                .background(SuperappColors.Signal),
                        )
                    }
                    if (row.checked != null) {
                        Text(
                            text = if (row.checked) "✓" else "○",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 13.sp,
                            color = if (row.checked) SuperappColors.InkMuted else SuperappColors.Ink,
                        )
                    }
                    Text(
                        text = row.title,
                        color = if (row.checked == true || row.isRetained) {
                            SuperappColors.InkMuted
                        } else {
                            SuperappColors.Ink
                        },
                        fontSize = 14.sp,
                        fontWeight = if (row.unread || row.isCursor) FontWeight.SemiBold else FontWeight.Medium,
                        textDecoration = if (row.checked == true) TextDecoration.LineThrough else null,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (row.meta.isNotEmpty()) {
                        Text(
                            text = row.meta,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            color = SuperappColors.InkMuted,
                            maxLines = 1,
                        )
                    }
                }
                if (row.subtitle.isNotEmpty() || row.badgeLabel != null) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = row.subtitle,
                            color = SuperappColors.InkSecondary,
                            fontSize = 12.5.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        if (row.badgeLabel != null) {
                            val isAlert = row.badgeTone == "alert"
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(5.dp))
                                    .background(if (isAlert) SuperappColors.AlertSoft else SuperappColors.TagBg)
                                    .padding(horizontal = 6.dp, vertical = 2.dp),
                            ) {
                                Text(
                                    text = row.badgeLabel,
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    color = if (isAlert) SuperappColors.Alert else SuperappColors.InkSecondary,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
